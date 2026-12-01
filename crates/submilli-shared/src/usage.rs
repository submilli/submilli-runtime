//! The anonymous daily usage count: at most one `runtime_active` event per
//! install and UTC day, so the maintainers can tell whether Submilli runs
//! outside the team. The event carries the version, OS, architecture, binary,
//! CLI subcommand name or the server's clients by short name, and a random
//! install id, nothing else.
//!
//! Events go to Submilli's dedicated "Runtime usage" PostHog project, whose
//! settings discard client IP addresses. Nothing is sent unless the build
//! carries that project's key (`SUBMILLI_USAGE_KEY` at compile time), and
//! nothing in CI, under `cargo test`, or after an opt-out: `submilli usage
//! off`, a server's `usage: false`, `SUBMILLI_USAGE=0`, or `DO_NOT_TRACK=1`.
//! This is separate from `SUBMILLI_TELEMETRY`, the opt-in crash and metrics
//! reporting.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The reference page on what the count sends and every way to turn it off.
pub const DOCS_URL: &str = "https://submilli.ai/docs/reference/usage-data";

const ENDPOINT: &str = "https://us.i.posthog.com/i/v0/e/";
const COMPILED_KEY: Option<&str> = option_env!("SUBMILLI_USAGE_KEY");
const TIMEOUT: Duration = Duration::from_secs(2);
const STATE_FILE: &str = "usage.json";
const SECONDS_PER_DAY: u64 = 86_400;
/// How often a running server saves the clients it has seen and checks
/// whether a new day is due. Bounds the clients a stopped server loses.
const SERVER_CHECK_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Printed once, when an install starts. Each names exactly what its binary
/// sends and how to turn it off there.
const CLI_NOTICE: &str = "Submilli sends an anonymous daily usage count (version, OS, CPU architecture, command name). Turn it off with `submilli usage off`, SUBMILLI_USAGE=0 or DO_NOT_TRACK=1. Details: https://submilli.ai/docs/reference/usage-data";
const SERVER_NOTICE: &str = "Submilli sends an anonymous daily usage count (version, OS, CPU architecture, client names). Turn it off with `usage: false` in the server config, SUBMILLI_USAGE=0 or DO_NOT_TRACK=1. Details: https://submilli.ai/docs/reference/usage-data";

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

/// An install's own choice, apart from the environment: `submilli usage on`
/// or `off` for the CLI, the `usage` setting for a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    On,
    Off,
}

/// A reason the count is off. Several can hold at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptOut {
    /// The install's own [`Setting`] is off.
    Setting,
    /// `SUBMILLI_USAGE` is `0`, `false`, `no`, or `off`.
    SubmilliUsage,
    /// `DO_NOT_TRACK` is set to anything other than `0`, `false`, `no`, or
    /// `off`.
    DoNotTrack,
    /// A CI run, marked by the variable named.
    Ci(&'static str),
    /// The build carries no usage key, as in a build from source.
    NoKey,
}

/// The CLI install's count, as `submilli usage status` reports it.
#[derive(Debug)]
pub struct CliStatus {
    /// Why the count is off. Empty when it is on.
    pub off: Vec<OptOut>,
    /// The random id the count is sent under. `None` before the first count
    /// and after `submilli usage off`.
    pub install_id: Option<String>,
    /// The file that keeps the install id, or the off setting.
    pub state_file: PathBuf,
}

/// Whether the CLI install in `state_dir` counts, and why not.
pub fn cli_status(state_dir: &Path) -> CliStatus {
    let state_file = state_dir.join(STATE_FILE);
    let saved = Saved::read(&state_file);
    CliStatus {
        off: opt_outs(build_key(), setting_of(saved.as_ref()), process_env),
        install_id: match saved {
            Some(Saved::On(state)) => Some(state.install_id),
            Some(Saved::Off) | None => None,
        },
        state_file,
    }
}

/// Saves the CLI install's own setting and returns the file that keeps it.
/// Off replaces the install's state, forgetting its id, so turning the count
/// on again starts a new install. On removes a saved off and leaves a
/// counting install as it is.
pub fn set_cli_setting(state_dir: &Path, setting: Setting) -> std::io::Result<PathBuf> {
    let path = state_dir.join(STATE_FILE);
    match setting {
        Setting::Off => Saved::Off.save(&path)?,
        Setting::On => {
            if Saved::read(&path) == Some(Saved::Off) {
                fs::remove_file(&path)?;
            }
        }
    }
    Ok(path)
}

/// The event the CLI sends for `command` when the day's count is due, as
/// pretty-printed JSON, built from the install's state by the code that builds
/// the event it sends. Writes and sends nothing, whether the count is on or
/// off. Before the install has an id, the event carries a new one that is not
/// kept. A build without a key shows an empty `api_key`.
pub fn cli_event_json(state_dir: &Path, command: &'static str) -> serde_json::Result<String> {
    preview(
        build_key(),
        Saved::read(&state_dir.join(STATE_FILE)),
        Invocation::Cli { command },
    )
}

/// Count this `submilli` command, by its top-level subcommand name, unless the
/// install in `state_dir` was already counted today (UTC). Prints a one-line
/// notice the first time. Never blocks, never fails, and prints nothing else:
/// the request runs on a detached thread with a short timeout, and a command
/// that exits first simply loses it.
pub fn report_cli(command: &'static str, state_dir: &Path) {
    let Some(today) = utc_day(SystemTime::now()) else {
        return;
    };
    let path = state_dir.join(STATE_FILE);
    let Some(due) = cli_check(build_key(), process_env, &path, today, command) else {
        return;
    };
    if due.started {
        eprintln!("{CLI_NOTICE}");
    }
    let _ = std::thread::Builder::new()
        .name("submilli-usage".into())
        .spawn(move || {
            // Recorded only once the event was accepted, so a run that exits
            // before the request finishes leaves the day for a later run.
            if send(&due.event) {
                record_counted(due.state, today, &path);
            }
        });
}

/// Count this server now and on each later UTC day it runs, for the install in
/// `state_dir`, with the clients it served (see [`record_client`]) since the
/// last count. With `setting` off it does nothing at all. Returns at once: the
/// checks run on a detached thread.
pub fn report_server(state_dir: &Path, setting: Setting) {
    let Some(key) = permitted_key(build_key(), setting, process_env) else {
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

/// The key this build carries. None under `cargo test`, so no unit test sends.
fn build_key() -> Option<&'static str> {
    if cfg!(test) { None } else { COMPILED_KEY }
}

fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn setting_of(saved: Option<&Saved>) -> Setting {
    match saved {
        Some(Saved::Off) => Setting::Off,
        Some(Saved::On(_)) | None => Setting::On,
    }
}

/// Why the count is off, given the build's key, the install's own setting and
/// the environment. Empty when it is on.
fn opt_outs(
    compiled: Option<&str>,
    setting: Setting,
    env: impl Fn(&str) -> Option<String>,
) -> Vec<OptOut> {
    let value = |name: &str| {
        env(name)
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty())
    };
    let is_false = |value: &str| matches!(value, "0" | "false" | "no" | "off");
    let ci = if value("CI").is_some_and(|value| !is_false(&value)) {
        Some("CI")
    } else {
        CI_VARIABLES.into_iter().find(|name| value(name).is_some())
    };
    [
        (setting == Setting::Off).then_some(OptOut::Setting),
        value("SUBMILLI_USAGE")
            .is_some_and(|value| is_false(&value))
            .then_some(OptOut::SubmilliUsage),
        value("DO_NOT_TRACK")
            .is_some_and(|value| !is_false(&value))
            .then_some(OptOut::DoNotTrack),
        ci.map(OptOut::Ci),
        compiled
            .map(str::trim)
            .is_none_or(str::is_empty)
            .then_some(OptOut::NoKey),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The key to send with, when nothing turns the count off.
fn permitted_key(
    compiled: Option<&'static str>,
    setting: Setting,
    env: impl Fn(&str) -> Option<String>,
) -> Option<&'static str> {
    if !opt_outs(compiled, setting, env).is_empty() {
        return None;
    }
    compiled.map(str::trim)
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

/// One check of a CLI command. The install's own setting is read before
/// anything is written, printed, or sent, so an install turned off does none
/// of these.
fn cli_check(
    compiled: Option<&'static str>,
    env: impl Fn(&str) -> Option<String>,
    path: &Path,
    today: u64,
    command: &'static str,
) -> Option<Due> {
    let saved = Saved::read(path);
    let key = permitted_key(compiled, setting_of(saved.as_ref()), env)?;
    due_event(
        key,
        path,
        saved,
        today,
        Invocation::Cli { command },
        BTreeSet::new(),
    )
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
    let saved = Saved::read(path);
    let Some(due) = due_event(key, path, saved, today, Invocation::Server, clients) else {
        return;
    };
    if due.started {
        eprintln!("{SERVER_NOTICE}");
    }
    if send(&due.event) {
        record_counted(due.state, today, path);
    }
}

/// Saves the day of an accepted event, unless the install was turned off
/// while the event was on its way: the off setting stays as it was saved.
fn record_counted(state: State, today: u64, path: &Path) {
    if Saved::read(path) != Some(Saved::Off) {
        let _ = state.counted_on(today).save(path);
    }
}

/// An event a check found due.
struct Due {
    /// The install's state, to save as counted once the event is accepted.
    state: State,
    event: Event,
    /// Whether this check started the install, so its notice is printed.
    started: bool,
}

/// Saves `clients` into the install's state, starting the install when there
/// is none, and returns the event when today has not been counted yet. `None`
/// for an install turned off, which is left as it is, and when the state
/// cannot be saved: an install id that is not kept would count every run as a
/// new install.
fn due_event(
    key: &'static str,
    path: &Path,
    saved: Option<Saved>,
    today: u64,
    invocation: Invocation,
    clients: BTreeSet<&'static str>,
) -> Option<Due> {
    let (mut state, started) = match saved {
        Some(Saved::Off) => return None,
        Some(Saved::On(state)) => (state, false),
        None => (State::new(), true),
    };
    let known = state.clients.len();
    state.clients.extend(clients.into_iter().map(str::to_owned));
    if started || state.clients.len() > known {
        state.save(path).ok()?;
    }
    if !state.due(today) {
        return None;
    }
    let event = Event::new(key, &state, invocation);
    Some(Due {
        state,
        event,
        started,
    })
}

/// The event an install would send, from its saved state or a new install's.
fn preview(
    compiled: Option<&'static str>,
    saved: Option<Saved>,
    invocation: Invocation,
) -> serde_json::Result<String> {
    let state = match saved {
        Some(Saved::On(state)) => state,
        Some(Saved::Off) | None => State::new(),
    };
    let key = compiled.map(str::trim).unwrap_or_default();
    serde_json::to_string_pretty(&Event::new(key, &state, invocation))
}

/// Whether PostHog accepted the event.
fn send(event: &Event) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .build()
        .into();
    agent.post(ENDPOINT).send_json(event).is_ok()
}

/// What `usage.json` holds. A missing or unreadable file means the count is on
/// and the install has not started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "usage", rename_all = "lowercase")]
enum Saved {
    On(State),
    /// Turned off with `submilli usage off`. Keeps no install id.
    Off,
}

impl Saved {
    fn read(path: &Path) -> Option<Self> {
        let bytes = fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, serde_json::to_vec(self)?)
    }
}

/// What a counting install keeps between runs.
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
        Saved::On(self.clone()).save(path)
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

    fn off_because(vars: &[(&str, &str)]) -> Vec<OptOut> {
        opt_outs(KEY, Setting::On, env(vars))
    }

    #[test]
    fn sends_with_a_key_and_no_opt_out() {
        assert_eq!(opt_outs(KEY, Setting::On, env(&[])), Vec::new());
        assert_eq!(permitted_key(KEY, Setting::On, env(&[])), Some("phc_test"));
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
            assert_eq!(off_because(&[allowed]), Vec::new(), "{allowed:?}");
            assert_eq!(
                permitted_key(KEY, Setting::On, env(&[allowed])),
                Some("phc_test"),
                "{allowed:?}"
            );
        }
    }

    #[test]
    fn sends_nothing_without_a_key() {
        for compiled in [None, Some(""), Some("  ")] {
            assert_eq!(
                opt_outs(compiled, Setting::On, env(&[])),
                [OptOut::NoKey],
                "{compiled:?}"
            );
            assert_eq!(permitted_key(compiled, Setting::On, env(&[])), None);
        }
    }

    #[test]
    fn do_not_track_turns_it_off() {
        for value in ["1", "true", "yes", "on", " TRUE ", "anything"] {
            assert_eq!(
                off_because(&[("DO_NOT_TRACK", value)]),
                [OptOut::DoNotTrack],
                "{value:?}"
            );
            assert_eq!(
                permitted_key(KEY, Setting::On, env(&[("DO_NOT_TRACK", value)])),
                None
            );
        }
    }

    #[test]
    fn submilli_usage_turns_it_off() {
        for value in ["0", "false", "no", "off", " Off "] {
            assert_eq!(
                off_because(&[("SUBMILLI_USAGE", value)]),
                [OptOut::SubmilliUsage],
                "{value:?}"
            );
        }
        // An explicit opt-in does not override `DO_NOT_TRACK`.
        assert_eq!(
            off_because(&[("SUBMILLI_USAGE", "1"), ("DO_NOT_TRACK", "1")]),
            [OptOut::DoNotTrack]
        );
    }

    #[test]
    fn ci_turns_it_off() {
        assert_eq!(off_because(&[("CI", "true")]), [OptOut::Ci("CI")]);
        assert_eq!(off_because(&[("CI", "1")]), [OptOut::Ci("CI")]);
        for name in CI_VARIABLES {
            assert_eq!(off_because(&[(name, "true")]), [OptOut::Ci(name)]);
        }
        // CI wins over an explicit opt-in.
        assert_eq!(
            off_because(&[("CI", "true"), ("SUBMILLI_USAGE", "1")]),
            [OptOut::Ci("CI")]
        );
    }

    #[test]
    fn the_installs_setting_turns_it_off_and_every_reason_is_named() {
        assert_eq!(opt_outs(KEY, Setting::Off, env(&[])), [OptOut::Setting]);
        // A server whose `usage` setting is off sends nothing, whatever the
        // environment says.
        assert_eq!(
            permitted_key(KEY, Setting::Off, env(&[("SUBMILLI_USAGE", "1")])),
            None
        );
        assert_eq!(
            opt_outs(
                None,
                Setting::Off,
                env(&[
                    ("SUBMILLI_USAGE", "no"),
                    ("DO_NOT_TRACK", "1"),
                    ("GITLAB_CI", "true"),
                ])
            ),
            [
                OptOut::Setting,
                OptOut::SubmilliUsage,
                OptOut::DoNotTrack,
                OptOut::Ci("GITLAB_CI"),
                OptOut::NoKey,
            ]
        );
    }

    #[test]
    fn usage_off_and_on_persist_in_the_state_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);

        // Off before any count: saved, with no install id.
        assert_eq!(set_cli_setting(dir.path(), Setting::Off).unwrap(), path);
        assert_eq!(Saved::read(&path), Some(Saved::Off));
        assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"usage":"off"}"#);
        let status = cli_status(dir.path());
        assert!(status.off.contains(&OptOut::Setting), "{status:?}");
        assert_eq!(status.install_id, None);
        assert_eq!(status.state_file, path);

        // On removes the off setting, and starts no install by itself.
        set_cli_setting(dir.path(), Setting::On).unwrap();
        assert!(!path.exists());
        assert!(!cli_status(dir.path()).off.contains(&OptOut::Setting));

        // Off after counting forgets the install id. On again keeps it gone,
        // and the next count starts a new install.
        let first = cli_check(KEY, env(&[]), &path, 5, "run").unwrap();
        let first_id = first.state.install_id.clone();
        assert_eq!(cli_status(dir.path()).install_id, Some(first_id.clone()));
        set_cli_setting(dir.path(), Setting::Off).unwrap();
        assert_eq!(cli_status(dir.path()).install_id, None);
        set_cli_setting(dir.path(), Setting::On).unwrap();
        let next = cli_check(KEY, env(&[]), &path, 5, "run").unwrap();
        assert!(next.started);
        assert_ne!(next.state.install_id, first_id);

        // On leaves a counting install as it is.
        let before = fs::read(&path).unwrap();
        set_cli_setting(dir.path(), Setting::On).unwrap();
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn off_writes_prints_and_sends_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        set_cli_setting(dir.path(), Setting::Off).unwrap();
        let before = fs::read(&path).unwrap();

        // No due event: `report_cli` prints no notice and sends nothing.
        assert!(cli_check(KEY, env(&[]), &path, 5, "run").is_none());
        assert_eq!(fs::read(&path).unwrap(), before);

        // The server's checks leave an install turned off as it is too.
        check_server("phc_test", &path, 5, ["submilli"].into(), |_| {
            panic!("an install turned off sent its count")
        });
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn turning_it_off_while_an_event_is_sent_keeps_it_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let due = cli_check(KEY, env(&[]), &path, 5, "run").unwrap();
        set_cli_setting(dir.path(), Setting::Off).unwrap();
        record_counted(due.state, 5, &path);
        assert_eq!(Saved::read(&path), Some(Saved::Off));
    }

    #[test]
    fn a_new_install_prints_the_notice_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let first = cli_check(KEY, env(&[]), &path, 5, "run").unwrap();
        assert!(first.started);
        let again = cli_check(KEY, env(&[]), &path, 5, "run").unwrap();
        assert!(!again.started);
    }

    #[test]
    fn an_opt_out_in_the_environment_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        for vars in [
            [("DO_NOT_TRACK", "1")],
            [("SUBMILLI_USAGE", "0")],
            [("CI", "true")],
        ] {
            assert!(cli_check(KEY, env(&vars), &path, 5, "run").is_none());
        }
        assert!(cli_check(None, env(&[]), &path, 5, "run").is_none());
        assert!(!path.exists());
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

        let due = cli_check(KEY, env(&[]), &path, 5, "run").unwrap();
        assert!(due.event.properties.first_run);
        // Not yet accepted: the same day is still due.
        assert!(cli_check(KEY, env(&[]), &path, 5, "run").is_some());

        due.state.counted_on(5).save(&path).unwrap();
        assert!(cli_check(KEY, env(&[]), &path, 5, "run").is_none());
        let due = cli_check(KEY, env(&[]), &path, 6, "run").unwrap();
        assert!(!due.event.properties.first_run);
    }

    #[test]
    fn show_prints_the_event_the_cli_sends_and_sends_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let cli = Invocation::Cli { command: "run" };
        let shown = |compiled| -> serde_json::Value {
            let json = preview(compiled, Saved::read(&path), cli).unwrap();
            serde_json::from_str(&json).unwrap()
        };

        // Before the install starts: a new install's event, and no file.
        let fresh = shown(KEY);
        assert_eq!(fresh["properties"]["first_run"], true);
        assert_eq!(fresh["properties"]["command"], "run");
        assert!(!path.exists());

        // Once it has started: the event the count sends, field for field.
        let due = cli_check(KEY, env(&[]), &path, 5, "run").unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(shown(KEY), serde_json::to_value(&due.event).unwrap());
        assert_eq!(fs::read(&path).unwrap(), before);

        // Without a key the event is still shown, with an empty key.
        assert_eq!(shown(None)["api_key"], "");

        // Turned off: shown all the same, and the file stays off.
        set_cli_setting(dir.path(), Setting::Off).unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(shown(KEY)["event"], "runtime_active");
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn notices_name_what_is_sent_the_off_switches_and_the_page() {
        for (notice, setting) in [
            (CLI_NOTICE, "`submilli usage off`"),
            (SERVER_NOTICE, "`usage: false`"),
        ] {
            assert!(!notice.contains('\n'), "{notice}");
            for fragment in [setting, "SUBMILLI_USAGE=0", "DO_NOT_TRACK=1", "version, OS"] {
                assert!(notice.contains(fragment), "{notice}");
            }
            assert!(notice.ends_with(DOCS_URL), "{notice}");
        }
        assert!(CLI_NOTICE.contains("command name"));
        assert!(SERVER_NOTICE.contains("client names"));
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
        let saved_state = || match Saved::read(&path) {
            Some(Saved::On(state)) => state,
            other => panic!("expected a counting install, found {other:?}"),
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
        assert_eq!(
            saved_state().clients,
            ["@submilli/sdk".to_owned(), "other".to_owned()].into()
        );

        // The next day: sent sorted, then cleared.
        check_server("phc_test", &path, 11, BTreeSet::new(), accept);
        assert_eq!(
            sent.borrow().last().unwrap(),
            &["@submilli/sdk".to_owned(), "other".to_owned()]
        );
        let state = saved_state();
        assert_eq!(state.last_counted_day, Some(11));
        assert!(state.clients.is_empty());

        // A failed send keeps the day due and its clients saved.
        check_server("phc_test", &path, 12, clients(&["submilli-cli"]), |_| false);
        let state = saved_state();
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
        assert_eq!(Saved::read(&path), None);

        let mut state = State::new().counted_on(7);
        state.clients.insert("submilli".to_owned());
        state.save(&path).unwrap();
        assert_eq!(Saved::read(&path), Some(Saved::On(state)));

        fs::write(&path, b"{not json").unwrap();
        assert_eq!(Saved::read(&path), None);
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
