//! The anonymous daily usage count: at most one `runtime_active` event per
//! install and UTC day, so the maintainers can tell whether Submilli runs
//! outside the team. The event carries the version, OS, architecture, binary,
//! CLI subcommand name or the server's clients by short name, and a random
//! install id, nothing else.
//!
//! Nothing is sent unless the build carries the PostHog project key
//! (`SUBMILLI_USAGE_KEY` at compile time), and nothing in CI, under `cargo
//! test`, or after an opt-out (`SUBMILLI_USAGE=0`, `DO_NOT_TRACK=1`). This is
//! separate from `SUBMILLI_TELEMETRY`, the opt-in crash and metrics reporting.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const ENDPOINT: &str = "https://us.i.posthog.com/i/v0/e/";
const COMPILED_KEY: Option<&str> = option_env!("SUBMILLI_USAGE_KEY");
const TIMEOUT: Duration = Duration::from_secs(2);
const STATE_FILE: &str = "usage.json";
const SECONDS_PER_DAY: u64 = 86_400;
/// How often a running server saves the clients it has seen and checks
/// whether a new day is due. Bounds the clients a stopped server loses.
const SERVER_CHECK_INTERVAL: Duration = Duration::from_secs(5 * 60);
const NOTICE: &str = "Submilli sends an anonymous daily usage count (version, OS). Turn it off with SUBMILLI_USAGE=0 or DO_NOT_TRACK=1. Details: https://submilli.ai/docs/reference/cli#usage-data";

/// Variables whose presence alone marks a CI run. `CI` itself is read
/// separately, since some setups set it to `false` outside CI.
const CI_VARIABLES: [&str; 11] = [
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "BUILDKITE",
    "CIRCLECI",
    "TRAVIS",
    "JENKINS_URL",
    "TF_BUILD",
    "TEAMCITY_VERSION",
    "BITBUCKET_BUILD_NUMBER",
    "CODEBUILD_BUILD_ID",
    "DRONE",
];

/// The server's known clients: the product a `User-Agent` names
/// (`<product>/<version>`), and the short name the count sends for it. The
/// integrations come first, since one built on an SDK may name both.
const KNOWN_CLIENTS: [(&str, &str); 8] = [
    ("langchain-submilli", "langchain-submilli"),
    ("openai-agents-submilli", "openai-agents-submilli"),
    ("@submilli/ai-sdk", "@submilli/ai-sdk"),
    ("@submilli/mastra", "@submilli/mastra"),
    ("claude-agent-sdk", "claude-agent-sdk"),
    ("submilli-cli", "submilli-cli"),
    ("submilli-python", "submilli"),
    ("submilli-typescript", "@submilli/sdk"),
];
const OTHER_CLIENT: &str = "other";

/// Short names of the clients the server has served since its last check.
static UNSAVED_CLIENTS: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());

/// Count this `submilli` command, by its top-level subcommand name, unless the
/// install in `state_dir` was already counted today (UTC). Prints a one-line
/// notice the first time. Never blocks, never fails, and prints nothing else:
/// the request runs on a detached thread with a short timeout, and a command
/// that exits first simply loses it.
pub fn report_cli(command: &'static str, state_dir: &Path) {
    let Some(key) = configured_key() else {
        return;
    };
    let Some(today) = utc_day(SystemTime::now()) else {
        return;
    };
    let path = state_dir.join(STATE_FILE);
    let Some((state, event)) = due_event(
        key,
        &path,
        today,
        Invocation::Cli { command },
        BTreeSet::new(),
    ) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("submilli-usage".into())
        .spawn(move || {
            // Recorded only once the event was accepted, so a run that exits
            // before the request finishes leaves the day for a later run.
            if send(&event) {
                let _ = state.counted_on(today).save(&path);
            }
        });
}

/// Count this server now and on each later UTC day it runs, for the install in
/// `state_dir`, with the clients it served (see [`record_client`]) since the
/// last count. Returns at once: the checks run on a detached thread.
pub fn report_server(state_dir: &Path) {
    let Some(key) = configured_key() else {
        return;
    };
    let path = state_dir.join(STATE_FILE);
    let _ = std::thread::Builder::new()
        .name("submilli-usage".into())
        .spawn(move || {
            loop {
                if let Some(today) = utc_day(SystemTime::now()) {
                    check_server(key, &path, today, take_unsaved_clients(), send);
                }
                std::thread::sleep(SERVER_CHECK_INTERVAL);
            }
        });
}

/// Note the client behind a request the server served, by its short name only:
/// the `User-Agent` itself is never kept or sent.
pub fn record_client(user_agent: Option<&str>) {
    let name = user_agent.map_or(OTHER_CLIENT, client_name);
    // A poisoned set only costs a client name, never the request.
    if let Ok(mut clients) = UNSAVED_CLIENTS.lock() {
        clients.insert(name);
    }
}

/// What is being counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Invocation {
    Cli { command: &'static str },
    Server,
}

fn configured_key() -> Option<&'static str> {
    if cfg!(test) {
        return None;
    }
    active_key(COMPILED_KEY, |name| std::env::var(name).ok())
}

/// The project key to send with, when this build has one and the environment
/// permits sending.
fn active_key(
    compiled: Option<&'static str>,
    env: impl Fn(&str) -> Option<String>,
) -> Option<&'static str> {
    let key = compiled.map(str::trim).filter(|key| !key.is_empty())?;
    let value = |name: &str| {
        env(name)
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty())
    };
    let is_false = |value: &str| matches!(value, "0" | "false" | "no" | "off");
    let do_not_track = value("DO_NOT_TRACK").is_some_and(|value| !is_false(&value));
    let opted_out = value("SUBMILLI_USAGE").is_some_and(|value| is_false(&value));
    let in_ci = value("CI").is_some_and(|value| !is_false(&value))
        || CI_VARIABLES.iter().any(|name| value(name).is_some());
    (!do_not_track && !opted_out && !in_ci).then_some(key)
}

/// Days since the Unix epoch, in UTC. `None` for a clock set before 1970.
fn utc_day(now: SystemTime) -> Option<u64> {
    let elapsed = now.duration_since(UNIX_EPOCH).ok()?;
    Some(elapsed.as_secs() / SECONDS_PER_DAY)
}

/// The short name of the client a `User-Agent` identifies, or `other`.
fn client_name(user_agent: &str) -> &'static str {
    let names_product = |product: &str| {
        user_agent.split_whitespace().any(|token| {
            token
                .strip_prefix(product)
                .is_some_and(|version| version.is_empty() || version.starts_with('/'))
        })
    };
    KNOWN_CLIENTS
        .iter()
        .find(|(product, _)| names_product(product))
        .map_or(OTHER_CLIENT, |(_, name)| *name)
}

fn take_unsaved_clients() -> BTreeSet<&'static str> {
    UNSAVED_CLIENTS
        .lock()
        .map(|mut clients| std::mem::take(&mut *clients))
        .unwrap_or_default()
}

/// One check of a running server: save the clients it served, and send the
/// day's event once a new day is due.
fn check_server(
    key: &'static str,
    path: &Path,
    today: u64,
    clients: BTreeSet<&'static str>,
    send: impl FnOnce(&Event) -> bool,
) {
    let Some((state, event)) = due_event(key, path, today, Invocation::Server, clients) else {
        return;
    };
    if send(&event) {
        let _ = state.counted_on(today).save(path);
    }
}

/// Reads the install's state, or starts one, and saves `clients` into it.
/// Returns the event to send when today has not been counted yet.
fn due_event(
    key: &'static str,
    path: &Path,
    today: u64,
    invocation: Invocation,
    clients: BTreeSet<&'static str>,
) -> Option<(State, Event)> {
    let mut state = read_or_start(path)?;
    let unsaved: Vec<String> = clients
        .into_iter()
        .filter(|name| !state.clients.contains(*name))
        .map(str::to_owned)
        .collect();
    if !unsaved.is_empty() {
        state.clients.extend(unsaved);
        state.save(path).ok()?;
    }
    if !state.due(today) {
        return None;
    }
    let event = Event::new(key, &state, invocation);
    Some((state, event))
}

/// The install's saved state, or a new install's, saved and announced with the
/// notice. `None` when a new install id cannot be saved: it would count every
/// run as a new install, so nothing is sent without one.
fn read_or_start(path: &Path) -> Option<State> {
    if let Some(state) = State::read(path) {
        return Some(state);
    }
    let state = State::new();
    state.save(path).ok()?;
    eprintln!("{NOTICE}");
    Some(state)
}

/// Whether PostHog accepted the event.
fn send(event: &Event) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .build()
        .into();
    agent.post(ENDPOINT).send_json(event).is_ok()
}

/// What one install keeps between runs, in `usage.json`. A missing or
/// unreadable file starts a new install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    /// Random, generated once: nothing about the machine, user or network.
    install_id: String,
    /// The UTC day (days since the Unix epoch) of the last accepted event.
    last_counted_day: Option<u64>,
    /// Short names of the clients a server served since its last accepted
    /// event. Always empty for the CLI.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    clients: BTreeSet<String>,
}

impl State {
    fn new() -> Self {
        Self {
            install_id: uuid::Uuid::new_v4().to_string(),
            last_counted_day: None,
            clients: BTreeSet::new(),
        }
    }

    fn read(path: &Path) -> Option<Self> {
        let bytes = fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    fn due(&self, today: u64) -> bool {
        self.last_counted_day != Some(today)
    }

    fn first_run(&self) -> bool {
        self.last_counted_day.is_none()
    }

    /// After an accepted event: the day is counted, and its clients sent.
    fn counted_on(self, day: u64) -> Self {
        Self {
            last_counted_day: Some(day),
            clients: BTreeSet::new(),
            ..self
        }
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, serde_json::to_vec(self)?)
    }
}

/// A PostHog capture request. These fields are everything the count sends.
#[derive(Debug, Serialize)]
struct Event {
    api_key: &'static str,
    event: &'static str,
    distinct_id: String,
    properties: Properties,
}

#[derive(Debug, Serialize)]
struct Properties {
    version: &'static str,
    os: &'static str,
    arch: &'static str,
    binary: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<&'static str>,
    /// The server's clients since its last count, sorted short names.
    #[serde(skip_serializing_if = "Option::is_none")]
    clients: Option<Vec<String>>,
    first_run: bool,
    schema_version: u32,
    /// Counts events without creating a person profile for the install.
    #[serde(rename = "$process_person_profile")]
    process_person_profile: bool,
    /// No location is derived from the request's IP address.
    #[serde(rename = "$geoip_disable")]
    geoip_disable: bool,
}

impl Event {
    fn new(api_key: &'static str, state: &State, invocation: Invocation) -> Self {
        let (binary, command, clients) = match invocation {
            Invocation::Cli { command } => ("cli", Some(command), None),
            Invocation::Server => (
                "server",
                None,
                Some(state.clients.iter().cloned().collect()),
            ),
        };
        Self {
            api_key,
            event: "runtime_active",
            distinct_id: state.install_id.clone(),
            properties: Properties {
                version: env!("CARGO_PKG_VERSION"),
                os: std::env::consts::OS,
                arch: std::env::consts::ARCH,
                binary,
                command,
                clients,
                first_run: state.first_run(),
                schema_version: 1,
                process_person_profile: false,
                geoip_disable: true,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: Option<&str> = Some("phc_test");

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        move |name| {
            vars.iter()
                .find(|(candidate, _)| candidate == name)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn sends_with_a_key_and_no_opt_out() {
        assert_eq!(active_key(KEY, env(&[])), Some("phc_test"));
        for allowed in [
            ("DO_NOT_TRACK", "0"),
            ("DO_NOT_TRACK", "false"),
            ("DO_NOT_TRACK", ""),
            ("SUBMILLI_USAGE", "1"),
            ("SUBMILLI_USAGE", "on"),
            ("SUBMILLI_USAGE", ""),
            ("CI", "false"),
            ("CI", "0"),
            ("CI", ""),
            ("GITHUB_ACTIONS", ""),
            ("SUBMILLI_TELEMETRY", "0"),
        ] {
            assert_eq!(
                active_key(KEY, env(&[allowed])),
                Some("phc_test"),
                "{allowed:?}"
            );
        }
    }

    #[test]
    fn sends_nothing_without_a_key() {
        assert_eq!(active_key(None, env(&[])), None);
        assert_eq!(active_key(Some(""), env(&[])), None);
        assert_eq!(active_key(Some("  "), env(&[])), None);
    }

    #[test]
    fn do_not_track_turns_it_off() {
        for value in ["1", "true", "yes", "on", " TRUE ", "anything"] {
            assert_eq!(
                active_key(KEY, env(&[("DO_NOT_TRACK", value)])),
                None,
                "{value:?}"
            );
        }
    }

    #[test]
    fn submilli_usage_turns_it_off() {
        for value in ["0", "false", "no", "off", " Off "] {
            assert_eq!(
                active_key(KEY, env(&[("SUBMILLI_USAGE", value)])),
                None,
                "{value:?}"
            );
        }
        // An explicit opt-in does not override `DO_NOT_TRACK`.
        assert_eq!(
            active_key(KEY, env(&[("SUBMILLI_USAGE", "1"), ("DO_NOT_TRACK", "1")])),
            None
        );
    }

    #[test]
    fn ci_turns_it_off() {
        assert_eq!(active_key(KEY, env(&[("CI", "true")])), None);
        assert_eq!(active_key(KEY, env(&[("CI", "1")])), None);
        for name in CI_VARIABLES {
            assert_eq!(active_key(KEY, env(&[(name, "true")])), None, "{name}");
        }
        // CI wins over an explicit opt-in.
        assert_eq!(
            active_key(KEY, env(&[("CI", "true"), ("SUBMILLI_USAGE", "1")])),
            None
        );
    }

    #[test]
    fn days_are_utc_days_since_the_epoch() {
        let day = |seconds: u64| utc_day(UNIX_EPOCH + Duration::from_secs(seconds)).unwrap();
        assert_eq!(day(0), 0);
        assert_eq!(day(SECONDS_PER_DAY - 1), 0);
        assert_eq!(day(SECONDS_PER_DAY), 1);
        assert_eq!(utc_day(UNIX_EPOCH - Duration::from_secs(1)), None);
    }

    #[test]
    fn the_cli_counts_once_per_utc_day() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let cli = Invocation::Cli { command: "run" };

        let (state, event) = due_event("phc_test", &path, 5, cli, BTreeSet::new()).unwrap();
        assert!(event.properties.first_run);
        // Not yet accepted: the same day is still due.
        assert!(due_event("phc_test", &path, 5, cli, BTreeSet::new()).is_some());

        state.counted_on(5).save(&path).unwrap();
        assert!(due_event("phc_test", &path, 5, cli, BTreeSet::new()).is_none());
        let (_, event) = due_event("phc_test", &path, 6, cli, BTreeSet::new()).unwrap();
        assert!(!event.properties.first_run);
    }

    #[test]
    fn the_server_sends_each_days_clients_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let clients = |names: &[&'static str]| names.iter().copied().collect::<BTreeSet<_>>();
        let sent = std::cell::RefCell::new(Vec::new());
        let accept = |event: &Event| {
            sent.borrow_mut()
                .push(event.properties.clients.clone().unwrap());
            true
        };

        // Starting: counted at once, with the clients seen so far.
        check_server("phc_test", &path, 10, clients(&["submilli"]), accept);
        // Later that day: saved for the next count, not sent.
        check_server(
            "phc_test",
            &path,
            10,
            clients(&["@submilli/sdk", "other"]),
            accept,
        );
        check_server("phc_test", &path, 10, clients(&["other"]), accept);
        assert_eq!(*sent.borrow(), [vec!["submilli".to_owned()]]);
        let state = State::read(&path).unwrap();
        assert_eq!(
            state.clients,
            ["@submilli/sdk".to_owned(), "other".to_owned()].into()
        );

        // The next day: sent sorted, then cleared.
        check_server("phc_test", &path, 11, BTreeSet::new(), accept);
        assert_eq!(
            sent.borrow().last().unwrap(),
            &["@submilli/sdk".to_owned(), "other".to_owned()]
        );
        let state = State::read(&path).unwrap();
        assert_eq!(state.last_counted_day, Some(11));
        assert!(state.clients.is_empty());

        // A failed send keeps the day due and its clients saved.
        check_server("phc_test", &path, 12, clients(&["submilli-cli"]), |_| false);
        let state = State::read(&path).unwrap();
        assert_eq!(state.last_counted_day, Some(11));
        assert_eq!(state.clients, ["submilli-cli".to_owned()].into());
    }

    #[test]
    fn clients_are_named_by_the_user_agents_the_sdks_send() {
        for (user_agent, name) in [
            // Sent today by submilli-python and submilli-typescript.
            ("submilli-python/0.3.1", "submilli"),
            ("submilli-typescript/0.1.1", "@submilli/sdk"),
            // Sent by `submilli server …`.
            ("submilli-cli/0.6.4", "submilli-cli"),
            ("langchain-submilli/0.2.0", "langchain-submilli"),
            ("openai-agents-submilli/0.2.0", "openai-agents-submilli"),
            ("@submilli/ai-sdk/0.1.1", "@submilli/ai-sdk"),
            ("@submilli/mastra/0.1.1", "@submilli/mastra"),
            ("claude-agent-sdk/0.2.0", "claude-agent-sdk"),
            ("submilli-python", "submilli"),
            // An integration wins over the SDK it is built on.
            (
                "submilli-python/0.3.1 langchain-submilli/0.2.0",
                "langchain-submilli",
            ),
            (
                "submilli-typescript/0.1.1 @submilli/mastra/0.1.1",
                "@submilli/mastra",
            ),
            ("", "other"),
            ("python-httpx/0.28.1", "other"),
            ("ureq/3.3.0", "other"),
            ("Mozilla/5.0 (X11; Linux x86_64)", "other"),
            ("submilli-pythonic/1.0", "other"),
            ("my-submilli-python/1.0", "other"),
            ("@submilli/sdk-extra/1.0", "other"),
        ] {
            assert_eq!(client_name(user_agent), name, "{user_agent:?}");
        }
    }

    #[test]
    fn a_raw_user_agent_is_never_recorded_or_sent() {
        let raw = "acme-internal-bot/7.1 (host=build-42.corp.example; user=jdoe)";
        record_client(Some(raw));
        record_client(None);
        let recorded = take_unsaved_clients();
        assert!(recorded.contains(OTHER_CLIENT));
        let allowed: BTreeSet<&str> = KNOWN_CLIENTS
            .iter()
            .map(|(_, name)| *name)
            .chain([OTHER_CLIENT])
            .collect();
        assert!(recorded.is_subset(&allowed), "{recorded:?}");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let mut body = String::new();
        check_server("phc_test", &path, 1, recorded, |event| {
            body = serde_json::to_string(event).unwrap();
            true
        });
        assert!(body.contains(r#""clients":["other"]"#), "{body}");
        for fragment in ["acme", "build-42", "jdoe"] {
            assert!(!body.contains(fragment), "{body}");
        }
    }

    #[test]
    fn state_survives_a_round_trip_and_starts_over_when_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(STATE_FILE);
        assert_eq!(State::read(&path), None);

        let mut state = State::new().counted_on(7);
        state.clients.insert("submilli".to_owned());
        state.save(&path).unwrap();
        assert_eq!(State::read(&path), Some(state));

        fs::write(&path, b"{not json").unwrap();
        assert_eq!(State::read(&path), None);
    }

    #[test]
    fn install_ids_are_random_v4_uuids() {
        let first = State::new();
        let second = State::new();
        assert_ne!(first.install_id, second.install_id);
        let id = uuid::Uuid::parse_str(&first.install_id).unwrap();
        assert_eq!(id.get_version(), Some(uuid::Version::Random));
    }

    #[test]
    fn the_cli_event_carries_only_the_listed_properties() {
        let state = State::new();
        let event = Event::new("phc_test", &state, Invocation::Cli { command: "run" });
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "api_key": "phc_test",
                "event": "runtime_active",
                "distinct_id": state.install_id,
                "properties": {
                    "version": env!("CARGO_PKG_VERSION"),
                    "os": std::env::consts::OS,
                    "arch": std::env::consts::ARCH,
                    "binary": "cli",
                    "command": "run",
                    "first_run": true,
                    "schema_version": 1,
                    "$process_person_profile": false,
                    "$geoip_disable": true,
                }
            })
        );
    }

    #[test]
    fn the_server_event_carries_only_the_listed_properties() {
        let mut state = State::new().counted_on(3);
        state.clients.insert("submilli".to_owned());
        state.clients.insert("@submilli/sdk".to_owned());
        let event = Event::new("phc_test", &state, Invocation::Server);
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "api_key": "phc_test",
                "event": "runtime_active",
                "distinct_id": state.install_id,
                "properties": {
                    "version": env!("CARGO_PKG_VERSION"),
                    "os": std::env::consts::OS,
                    "arch": std::env::consts::ARCH,
                    "binary": "server",
                    "clients": ["@submilli/sdk", "submilli"],
                    "first_run": false,
                    "schema_version": 1,
                    "$process_person_profile": false,
                    "$geoip_disable": true,
                }
            })
        );
    }
}
