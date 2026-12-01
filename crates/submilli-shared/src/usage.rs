//! The anonymous daily usage count: at most one `runtime_active` event per
//! install and UTC day, so the maintainers can tell whether Submilli runs
//! outside the team. [`Event`] holds every field it sends: the version, OS,
//! architecture and binary, the CLI's top-level command or the server's
//! clients by short name, whether it is the install's first event, the schema
//! version, a random install id, and two flags that keep PostHog from making a
//! person profile or a location out of it.
//!
//! Events go to Submilli's dedicated "Runtime usage" PostHog project, whose
//! settings discard client IP addresses. Nothing is sent unless the build
//! carries that project's key (`SUBMILLI_USAGE_KEY` at compile time), and
//! nothing in CI or after an opt-out: `submilli usage off`, a server's
//! `usage: false`, `SUBMILLI_USAGE=0`, or `DO_NOT_TRACK=1`. This is separate
//! from `SUBMILLI_TELEMETRY`, the opt-in crash and metrics reporting.
//!
//! A day is claimed in the state file, under a lock only one process holds,
//! before its event is sent. A day is therefore sent at most once, and an
//! event that is lost is not sent again.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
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
/// Beside the state file, which each save replaces and so cannot hold a lock.
const LOCK_FILE: &str = "usage.lock";
const SECONDS_PER_DAY: u64 = 86_400;
/// How often a running server saves the clients it has seen and checks
/// whether a new day is due. Bounds the clients a stopped server loses.
const SERVER_CHECK_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Printed once, when an install starts. Each sums up what its binary sends,
/// names how to turn it off there, and links the page that lists every field.
const CLI_NOTICE: &str = "Submilli sends an anonymous daily usage count (version, OS, CPU architecture, command name). Turn it off with `submilli usage off`, SUBMILLI_USAGE=0 or DO_NOT_TRACK=1. Details: https://submilli.ai/docs/reference/usage-data";
const SERVER_NOTICE: &str = "Submilli sends an anonymous daily usage count (version, OS, CPU architecture, client names). Turn it off with `usage: false` in the server config, SUBMILLI_USAGE=0 or DO_NOT_TRACK=1. Details: https://submilli.ai/docs/reference/usage-data";

/// Variables that mark a CI run, like `DO_NOT_TRACK` marks an opt-out: when
/// set to anything but an empty value or one of [`FALSE_VALUES`].
const CI_VARIABLES: [&str; 12] = [
    "CI",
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
/// The values, in any case and with surrounding spaces ignored, that turn the
/// count off through `SUBMILLI_USAGE`, and leave `DO_NOT_TRACK` and the CI
/// variables unset.
const FALSE_VALUES: [&str; 4] = ["0", "false", "no", "off"];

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

/// The CLI install's own choice, apart from the environment: `submilli usage
/// on` or `off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    On,
    Off,
}

/// A reason the count is off. Several can hold at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OffReason {
    /// Turned off with `submilli usage off`.
    Setting,
    /// `SUBMILLI_USAGE` is `0`, `false`, `no`, or `off`.
    SubmilliUsage,
    /// `DO_NOT_TRACK` is set to anything but an empty value, `0`, `false`,
    /// `no`, or `off`.
    DoNotTrack,
    /// A CI run, marked by the variable named.
    Ci(&'static str),
    /// The build carries no usage key, as in a build from source.
    NoKey,
    /// The state file exists but cannot be read or parsed, with the error.
    /// It is left as it is until `submilli usage off` or `on` replaces it.
    UnreadableState(String),
    /// The state file cannot be written, with the error, so no day can be
    /// claimed.
    UnwritableState(String),
}

/// The CLI install's count, as `submilli usage status` reports it.
#[derive(Debug)]
pub struct CliStatus {
    /// Why the count is off. Empty when it is on.
    pub off: Vec<OffReason>,
    /// The random id the count is sent under. `None` before the first count,
    /// after `submilli usage off`, and when the state file cannot be read.
    pub install_id: Option<String>,
    /// The file that keeps the install id, or the off setting.
    pub state_file: PathBuf,
}

/// The directory that keeps the CLI's usage state: `$SUBMILLI_HOME`, or
/// `.submilli` in the user's home directory. `None` without either: unlike
/// other data, the state never falls back to a temporary directory, whose
/// cleanup would forget `submilli usage off`.
pub fn cli_state_dir() -> Option<PathBuf> {
    std::env::var_os("SUBMILLI_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| submilli_build::user_home().map(|home| home.join(".submilli")))
}

/// The directory that keeps a server's usage state: `server` in
/// [`cli_state_dir`].
pub fn server_state_dir() -> Option<PathBuf> {
    cli_state_dir().map(|dir| dir.join("server"))
}

/// Whether the CLI install in `state_dir` counts, and why not.
pub fn cli_status(state_dir: &Path) -> CliStatus {
    let state_file = state_dir.join(STATE_FILE);
    let (saved, unusable) = match Saved::read(&state_file) {
        Ok(saved) => (
            saved,
            check_writable(&state_file)
                .err()
                .map(|error| OffReason::UnwritableState(error.to_string())),
        ),
        Err(error) => (None, Some(OffReason::UnreadableState(error.to_string()))),
    };
    let mut off = opt_outs(build_key(), setting_of(saved.as_ref()), process_env);
    off.extend(unusable);
    CliStatus {
        off,
        install_id: match saved {
            Some(Saved::On(state)) => Some(state.install_id),
            Some(Saved::Off) | None => None,
        },
        state_file,
    }
}

/// Saves the CLI install's own setting and returns the file that keeps it.
/// Off replaces the install's state, forgetting its id, so turning the count
/// on again starts a new install. On removes a saved off, or a state file that
/// cannot be read, and leaves a counting install as it is.
pub fn set_cli_setting(state_dir: &Path, setting: Setting) -> io::Result<PathBuf> {
    let path = state_dir.join(STATE_FILE);
    if setting == Setting::On && matches!(Saved::read(&path), Ok(None | Some(Saved::On(_)))) {
        return Ok(path);
    }
    let _lock = lock_state(state_dir)?;
    match setting {
        Setting::Off => Saved::Off.save(&path)?,
        Setting::On => match Saved::read(&path) {
            Ok(None | Some(Saved::On(_))) => {}
            Ok(Some(Saved::Off)) | Err(_) => fs::remove_file(&path)?,
        },
    }
    Ok(path)
}

/// The event the CLI sends for `command` when the day's count is due, from the
/// install's state, as pretty-printed JSON. Writes and sends nothing, whether
/// the count is on or off. Before the install has an id, the event carries a
/// new one that is not kept. A build without a key shows an empty `api_key`.
pub fn show(state_dir: &Path, command: &'static str) -> io::Result<String> {
    let state = match Saved::read(&state_dir.join(STATE_FILE)) {
        Ok(Some(Saved::On(state))) => state,
        Ok(Some(Saved::Off) | None) | Err(_) => State::new()?,
    };
    let key = build_key().map(str::trim).unwrap_or_default();
    let event = Event::new(key, &state, Invocation::Cli { command });
    Ok(serde_json::to_string_pretty(&event)?)
}

/// Count this `submilli` command, by its top-level subcommand name, unless the
/// install in `state_dir` was already counted today (UTC). Prints a one-line
/// notice when the install starts. Never blocks on the network and never
/// fails: the day is claimed in the state file first, then the event is sent
/// from a detached thread with a short timeout, so a command that exits first
/// loses that day's event.
pub fn report_cli(state_dir: &Path, command: &'static str) {
    let Some(today) = utc_day(SystemTime::now()) else {
        return;
    };
    let Some(claim) = claim_cli_count(state_dir, command, today, build_key(), process_env) else {
        return;
    };
    if claim.started {
        notify(CLI_NOTICE);
    }
    let _ = std::thread::Builder::new()
        .name("submilli-usage".into())
        .spawn(move || send(&claim.event));
}

/// Count this server, the install in `state_dir`: a check now and every 5
/// minutes counts each UTC day once, with the clients it served (see
/// [`record_client`]) since the last count. Call it once the server is
/// serving, and only when its `usage` setting is on. Returns at once: the
/// checks run on a detached thread.
pub fn report_server(state_dir: &Path) {
    let Some(key) = permitted_key(build_key(), Setting::On, process_env) else {
        return;
    };
    let state_dir = state_dir.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("submilli-usage".into())
        .spawn(move || {
            loop {
                if let Some(today) = utc_day(SystemTime::now()) {
                    count_server(&state_dir, take_clients(), today, key, send);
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

/// The short names [`record_client`] noted since they were last taken. A
/// server's check takes them to keep in its state file.
pub fn take_clients() -> BTreeSet<&'static str> {
    UNSAVED_CLIENTS
        .lock()
        .map(|mut clients| std::mem::take(&mut *clients))
        .unwrap_or_default()
}

/// What is being counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Invocation {
    Cli { command: &'static str },
    Server,
}

/// The key this build carries. `None` in this crate's unit tests, so none of
/// them can send. The binaries integration tests run carry a key only when
/// their build was given one: the tests that clear the environment then set
/// `SUBMILLI_USAGE=0`, and the others inherit CI's variables.
fn build_key() -> Option<&'static str> {
    if cfg!(test) { None } else { COMPILED_KEY }
}

/// A variable's value. One that is not UTF-8 is read lossily, so it still
/// counts as set.
fn process_env(name: &str) -> Option<String> {
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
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
) -> Vec<OffReason> {
    let value = |name: &str| env(name).map(|value| value.trim().to_ascii_lowercase());
    let is_false = |value: &str| FALSE_VALUES.contains(&value);
    let is_set =
        |name: &str| value(name).is_some_and(|value| !value.is_empty() && !is_false(&value));
    [
        (setting == Setting::Off).then_some(OffReason::Setting),
        value("SUBMILLI_USAGE")
            .is_some_and(|value| is_false(&value))
            .then_some(OffReason::SubmilliUsage),
        is_set("DO_NOT_TRACK").then_some(OffReason::DoNotTrack),
        CI_VARIABLES
            .into_iter()
            .find(|name| is_set(name))
            .map(OffReason::Ci),
        compiled
            .map(str::trim)
            .is_none_or(str::is_empty)
            .then_some(OffReason::NoKey),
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

/// Prints a notice on standard error. A failed write costs only the notice.
fn notify(notice: &str) {
    let _ = writeln!(io::stderr().lock(), "{notice}");
}

/// The event a CLI command claimed.
struct Claim {
    event: Event,
    /// Whether the claim started the install, so its notice is printed.
    started: bool,
}

/// Claims today's count for `command` in the CLI install in `state_dir`:
/// saves the day as counted and returns the event to send. `None` when the
/// count is off, today is already claimed, another process holds the state
/// lock, or the day cannot be saved. The install's own setting is read before
/// anything is written, so an install turned off writes nothing.
fn claim_cli_count(
    state_dir: &Path,
    command: &'static str,
    today: u64,
    compiled: Option<&'static str>,
    env: impl Fn(&str) -> Option<String>,
) -> Option<Claim> {
    let path = state_dir.join(STATE_FILE);
    let saved = Saved::read(&path).ok()?;
    let key = permitted_key(compiled, setting_of(saved.as_ref()), env)?;
    if !due(saved.as_ref(), today) {
        return None;
    }
    let _lock = try_lock_state(state_dir)?;
    let install = Install::read(&path)?;
    if !install.state.due(today) {
        return None;
    }
    let event = Event::new(key, &install.state, Invocation::Cli { command });
    install.state.counted_on(today).save(&path).ok()?;
    Some(Claim {
        event,
        started: install.new,
    })
}

/// One check of a running server: keeps the clients it served in its state
/// file, and when the day's count is due, claims the day, then sends the event
/// with the clients kept since the last count. Clients that cannot be saved
/// are dropped.
fn count_server(
    state_dir: &Path,
    clients: BTreeSet<&'static str>,
    today: u64,
    key: &'static str,
    send: impl FnOnce(&Event),
) {
    let path = state_dir.join(STATE_FILE);
    let Ok(saved) = Saved::read(&path) else {
        return;
    };
    if clients.is_empty() && !due(saved.as_ref(), today) {
        return;
    }
    let Some(lock) = try_lock_state(state_dir) else {
        return;
    };
    let Some(mut install) = Install::read(&path) else {
        return;
    };
    let kept = install.state.clients.len();
    install
        .state
        .clients
        .extend(clients.into_iter().map(str::to_owned));
    if !install.state.due(today) {
        if install.state.clients.len() > kept {
            let _ = install.state.save(&path);
        }
        return;
    }
    let event = Event::new(key, &install.state, Invocation::Server);
    if install.state.counted_on(today).save(&path).is_err() {
        return;
    }
    drop(lock);
    if install.new {
        notify(SERVER_NOTICE);
    }
    send(&event);
}

/// Whether a count is due for what the state file held, read without the
/// lock: a claim reads it again under the lock before deciding.
fn due(saved: Option<&Saved>, today: u64) -> bool {
    match saved {
        Some(Saved::On(state)) => state.due(today),
        Some(Saved::Off) => false,
        None => true,
    }
}

/// Sends the event. Whether PostHog accepted it changes nothing: the day was
/// claimed before.
fn send(event: &Event) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .build()
        .into();
    let _ = agent.post(ENDPOINT).send_json(event);
}

/// Waits for the state lock, for the `usage` commands a person runs. Held
/// until the returned file is dropped.
fn lock_state(state_dir: &Path) -> io::Result<File> {
    let file = open_lock(state_dir)?;
    file.lock()?;
    Ok(file)
}

/// The state lock, held until the returned file is dropped. `None` when
/// another process holds it or it cannot be taken: a count never waits.
fn try_lock_state(state_dir: &Path) -> Option<File> {
    let file = open_lock(state_dir).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

fn open_lock(state_dir: &Path) -> io::Result<File> {
    fs::create_dir_all(state_dir)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state_dir.join(LOCK_FILE))
}

/// Whether the state file, when there is one, can be replaced. Opening it for
/// writing checks its permissions and a read-only file system, and changes
/// nothing.
fn check_writable(path: &Path) -> io::Result<()> {
    match OpenOptions::new().write(true).open(path) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// What `usage.json` holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "usage", rename_all = "lowercase")]
enum Saved {
    On(State),
    /// Turned off with `submilli usage off`. Keeps no install id.
    Off,
}

impl Saved {
    /// `Ok(None)` when there is no state file. A file that exists but cannot
    /// be read or parsed is an error, never a new install.
    fn read(path: &Path) -> io::Result<Option<Self>> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    /// Replaces the state file through a synced temporary file renamed over
    /// it, so no reader sees it partly written.
    fn save(&self, path: &Path) -> io::Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("the state file has no directory"))?;
        fs::create_dir_all(dir)?;
        let mut staged = tempfile::NamedTempFile::new_in(dir)?;
        staged.write_all(&serde_json::to_vec(self)?)?;
        staged.as_file().sync_all()?;
        staged.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}

/// A counting install, read under the state lock.
struct Install {
    state: State,
    /// Whether there was no state file, so this install starts now.
    new: bool,
}

impl Install {
    /// The install in `path`, or a new one when there is no state file.
    /// `None` for an install turned off, a state file that cannot be read or
    /// written, and a new install without a random id.
    fn read(path: &Path) -> Option<Self> {
        let saved = Saved::read(path).ok()?;
        check_writable(path).ok()?;
        match saved {
            Some(Saved::On(state)) => Some(Self { state, new: false }),
            Some(Saved::Off) => None,
            None => State::new().ok().map(|state| Self { state, new: true }),
        }
    }
}

/// What a counting install keeps between runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    /// Random, generated once: nothing about the machine, user or network.
    install_id: String,
    /// The UTC day (days since the Unix epoch) of the last count claimed,
    /// whether or not its event arrived.
    last_counted_day: Option<u64>,
    /// Short names of the clients a server served since its last count.
    /// Always empty for the CLI.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    clients: BTreeSet<String>,
}

impl State {
    /// A new install under a random version 4 UUID. Fails when the system
    /// has no randomness to give.
    fn new() -> io::Result<Self> {
        let mut bytes = [0; 16];
        getrandom::getrandom(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
        Ok(Self {
            install_id: uuid::Builder::from_random_bytes(bytes)
                .into_uuid()
                .to_string(),
            last_counted_day: None,
            clients: BTreeSet::new(),
        })
    }

    fn due(&self, today: u64) -> bool {
        self.last_counted_day != Some(today)
    }

    fn first_run(&self) -> bool {
        self.last_counted_day.is_none()
    }

    /// The day is claimed, and its clients go with its event.
    fn counted_on(self, day: u64) -> Self {
        Self {
            last_counted_day: Some(day),
            clients: BTreeSet::new(),
            ..self
        }
    }

    fn save(&self, path: &Path) -> io::Result<()> {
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
    const TODAY: u64 = 5;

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

    fn off_because(vars: &[(&str, &str)]) -> Vec<OffReason> {
        opt_outs(KEY, Setting::On, env(vars))
    }

    fn claim(dir: &Path, today: u64) -> Option<Claim> {
        claim_cli_count(dir, "run", today, KEY, env(&[]))
    }

    fn saved_state(dir: &Path) -> State {
        match Saved::read(&dir.join(STATE_FILE)) {
            Ok(Some(Saved::On(state))) => state,
            other => panic!("expected a counting install, found {other:?}"),
        }
    }

    fn clients(names: &[&'static str]) -> BTreeSet<&'static str> {
        names.iter().copied().collect()
    }

    #[test]
    fn sends_with_a_key_and_no_opt_out() {
        assert_eq!(opt_outs(KEY, Setting::On, env(&[])), Vec::new());
        assert_eq!(permitted_key(KEY, Setting::On, env(&[])), Some("phc_test"));
        for allowed in [
            ("SUBMILLI_USAGE", "1"),
            ("SUBMILLI_USAGE", "on"),
            ("SUBMILLI_USAGE", ""),
            ("SUBMILLI_USAGE", "disabled"),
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
                [OffReason::NoKey],
                "{compiled:?}"
            );
            assert_eq!(permitted_key(compiled, Setting::On, env(&[])), None);
        }
    }

    /// `DO_NOT_TRACK` and every CI variable read alike: any value but an empty
    /// one or a false word, in any case, turns the count off. A value that
    /// is not UTF-8 reads lossily, as U+FFFD, so it turns it off too.
    #[test]
    fn do_not_track_and_ci_variables_are_set_by_any_but_a_false_value() {
        let set = ["1", "true", "yes", "on", " TRUE ", "anything", "\u{FFFD}"];
        let unset = ["", "  ", "0", "false", "no", "off", " Off ", "FALSE"];
        for value in set {
            assert_eq!(
                off_because(&[("DO_NOT_TRACK", value)]),
                [OffReason::DoNotTrack],
                "{value:?}"
            );
            for name in CI_VARIABLES {
                assert_eq!(
                    off_because(&[(name, value)]),
                    [OffReason::Ci(name)],
                    "{name}={value:?}"
                );
            }
        }
        for value in unset {
            assert_eq!(
                off_because(&[("DO_NOT_TRACK", value)]),
                Vec::new(),
                "{value:?}"
            );
            for name in CI_VARIABLES {
                assert_eq!(
                    off_because(&[(name, value)]),
                    Vec::new(),
                    "{name}={value:?}"
                );
            }
        }
        // An explicit opt-in overrides neither.
        assert_eq!(
            off_because(&[("SUBMILLI_USAGE", "1"), ("DO_NOT_TRACK", "1")]),
            [OffReason::DoNotTrack]
        );
        assert_eq!(
            off_because(&[("CI", "true"), ("SUBMILLI_USAGE", "1")]),
            [OffReason::Ci("CI")]
        );
    }

    #[test]
    fn submilli_usage_turns_it_off_only_with_a_false_value() {
        for value in ["0", "false", "no", "off", " Off "] {
            assert_eq!(
                off_because(&[("SUBMILLI_USAGE", value)]),
                [OffReason::SubmilliUsage],
                "{value:?}"
            );
        }
    }

    #[test]
    fn the_installs_setting_turns_it_off_and_every_reason_is_named() {
        assert_eq!(opt_outs(KEY, Setting::Off, env(&[])), [OffReason::Setting]);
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
                OffReason::Setting,
                OffReason::SubmilliUsage,
                OffReason::DoNotTrack,
                OffReason::Ci("GITLAB_CI"),
                OffReason::NoKey,
            ]
        );
    }

    #[test]
    fn usage_off_and_on_persist_in_the_state_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);

        // Off before any count: saved, with no install id.
        assert_eq!(set_cli_setting(dir.path(), Setting::Off).unwrap(), path);
        assert_eq!(Saved::read(&path).unwrap(), Some(Saved::Off));
        assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"usage":"off"}"#);
        let status = cli_status(dir.path());
        assert!(status.off.contains(&OffReason::Setting), "{status:?}");
        assert_eq!(status.install_id, None);
        assert_eq!(status.state_file, path);

        // On removes the off setting, and starts no install by itself.
        set_cli_setting(dir.path(), Setting::On).unwrap();
        assert!(!path.exists());
        assert!(!cli_status(dir.path()).off.contains(&OffReason::Setting));

        // Off after counting forgets the install id. On again keeps it gone,
        // and the next count starts a new install.
        claim(dir.path(), TODAY).unwrap();
        let first_id = saved_state(dir.path()).install_id;
        assert_eq!(cli_status(dir.path()).install_id, Some(first_id.clone()));
        set_cli_setting(dir.path(), Setting::Off).unwrap();
        assert_eq!(cli_status(dir.path()).install_id, None);
        set_cli_setting(dir.path(), Setting::On).unwrap();
        let next = claim(dir.path(), TODAY).unwrap();
        assert!(next.started);
        assert_ne!(next.event.distinct_id, first_id);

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

        // No claim: `report_cli` prints no notice and sends nothing.
        assert!(claim(dir.path(), TODAY).is_none());
        assert_eq!(fs::read(&path).unwrap(), before);

        // The server's checks leave an install turned off as it is too.
        count_server(
            dir.path(),
            clients(&["submilli"]),
            TODAY,
            "phc_test",
            |_| panic!("an install turned off sent its count"),
        );
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn an_opt_out_in_the_environment_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("home");
        for vars in [
            [("DO_NOT_TRACK", "1")],
            [("SUBMILLI_USAGE", "0")],
            [("CI", "true")],
        ] {
            assert!(claim_cli_count(&state_dir, "run", TODAY, KEY, env(&vars)).is_none());
        }
        assert!(claim_cli_count(&state_dir, "run", TODAY, None, env(&[])).is_none());
        assert!(!state_dir.exists());
    }

    #[test]
    fn a_new_install_prints_the_notice_once() {
        let dir = tempfile::tempdir().unwrap();
        assert!(claim(dir.path(), TODAY).unwrap().started);
        assert!(!claim(dir.path(), TODAY + 1).unwrap().started);
    }

    #[test]
    fn days_are_utc_days_since_the_epoch() {
        let day = |seconds: u64| utc_day(UNIX_EPOCH + Duration::from_secs(seconds)).unwrap();
        assert_eq!(day(0), 0);
        assert_eq!(day(SECONDS_PER_DAY - 1), 0);
        assert_eq!(day(SECONDS_PER_DAY), 1);
        assert_eq!(utc_day(UNIX_EPOCH - Duration::from_secs(1)), None);
    }

    /// The day is saved before the event leaves, so a command that exits
    /// while it is sent, a lost response, or a refused key never sends the
    /// same day again.
    #[test]
    fn the_cli_claims_the_day_before_it_sends() {
        let dir = tempfile::tempdir().unwrap();

        let first = claim(dir.path(), TODAY).unwrap();
        assert!(first.event.properties.first_run);
        assert_eq!(saved_state(dir.path()).last_counted_day, Some(TODAY));
        // The event was never sent, or its send failed: the day stays claimed.
        assert!(claim(dir.path(), TODAY).is_none());

        let next = claim(dir.path(), TODAY + 1).unwrap();
        assert!(!next.event.properties.first_run);
        assert_eq!(next.event.distinct_id, first.event.distinct_id);
    }

    /// Two commands starting at once: the state lock lets one claim the day.
    /// Threads stand in for processes, since each opens the lock file itself.
    #[test]
    fn two_claims_at_once_send_once() {
        for _ in 0..20 {
            let dir = tempfile::tempdir().unwrap();
            let start = std::sync::Barrier::new(2);
            let claimed = std::thread::scope(|scope| {
                let racers: Vec<_> = (0..2)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            claim(dir.path(), TODAY).is_some()
                        })
                    })
                    .collect();
                racers
                    .into_iter()
                    .map(|racer| racer.join().unwrap())
                    .filter(|claimed| *claimed)
                    .count()
            });
            assert_eq!(claimed, 1);
            assert_eq!(saved_state(dir.path()).last_counted_day, Some(TODAY));
        }
    }

    /// Only a missing file starts an install. One that exists but cannot be
    /// parsed is left as it is, and nothing is sent until `usage off` or `on`
    /// replaces it.
    #[test]
    fn an_unreadable_state_file_sends_and_writes_nothing() {
        let unreadable: [&[u8]; 6] = [
            b"",
            b"\xEF\xBB\xBF{\"usage\":\"off\"}",
            b"{\0\"\0u\0s\0a\0g\0e\0\"\0:\0\"\0o\0f\0f\0\"\0}\0",
            br#"{"usage":"Off"}"#,
            br#"{"usage":"on","install_id":"cf8d054f"#,
            b"not json",
        ];
        for contents in unreadable {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(STATE_FILE);
            fs::write(&path, contents).unwrap();

            assert!(claim(dir.path(), TODAY).is_none());
            count_server(
                dir.path(),
                clients(&["submilli"]),
                TODAY,
                "phc_test",
                |_| panic!("an unreadable install sent its count"),
            );
            assert_eq!(fs::read(&path).unwrap(), contents);
            let status = cli_status(dir.path());
            assert!(
                matches!(status.off.last(), Some(OffReason::UnreadableState(_))),
                "{status:?}"
            );
            assert_eq!(status.install_id, None);
            // `show` still prints an event, and writes nothing either.
            show(dir.path(), "run").unwrap();
            assert_eq!(fs::read(&path).unwrap(), contents);

            // `usage on` replaces it: the next command starts a new install.
            set_cli_setting(dir.path(), Setting::On).unwrap();
            assert!(!path.exists());
            assert!(claim(dir.path(), TODAY).unwrap().started);

            // And so does `usage off`.
            fs::write(&path, contents).unwrap();
            set_cli_setting(dir.path(), Setting::Off).unwrap();
            assert_eq!(Saved::read(&path).unwrap(), Some(Saved::Off));
        }
    }

    /// A state file that cannot be written, after `sudo` or on a read-only
    /// `SUBMILLI_HOME`, never sends: no day could be claimed, so every run
    /// would send again.
    #[test]
    fn a_state_file_that_cannot_be_written_sends_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let state = State::new().unwrap().counted_on(TODAY - 1);
        state.save(&path).unwrap();
        let before = fs::read(&path).unwrap();

        // The lock cannot be taken: a directory stands where its file goes.
        fs::create_dir(dir.path().join(LOCK_FILE)).unwrap();
        assert!(claim(dir.path(), TODAY).is_none());
        count_server(
            dir.path(),
            clients(&["submilli"]),
            TODAY,
            "phc_test",
            |_| panic!("an install whose lock cannot be taken sent its count"),
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_dir(dir.path().join(LOCK_FILE)).unwrap();

        // The file itself is read-only, which root ignores.
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        if OpenOptions::new().write(true).open(&path).is_ok() {
            return;
        }
        assert!(claim(dir.path(), TODAY).is_none());
        count_server(
            dir.path(),
            clients(&["submilli"]),
            TODAY,
            "phc_test",
            |_| panic!("a read-only install sent its count"),
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        let status = cli_status(dir.path());
        assert!(
            matches!(status.off.last(), Some(OffReason::UnwritableState(_))),
            "{status:?}"
        );
    }

    #[test]
    fn show_prints_the_event_the_cli_sends_and_sends_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let shown = || -> serde_json::Value {
            serde_json::from_str(&show(dir.path(), "run").unwrap()).unwrap()
        };

        // Before the install starts: a new install's event, and no file.
        let fresh = shown();
        assert_eq!(fresh["properties"]["first_run"], true);
        assert_eq!(fresh["properties"]["command"], "run");
        assert!(!path.exists());

        // Once it has started: the event the count sends, field for field,
        // with the empty key of a build without one.
        claim(dir.path(), TODAY).unwrap();
        let due = serde_json::to_value(Event::new(
            "",
            &saved_state(dir.path()),
            Invocation::Cli { command: "run" },
        ))
        .unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(shown(), due);
        assert_eq!(fs::read(&path).unwrap(), before);

        // Turned off: shown all the same, and the file stays off.
        set_cli_setting(dir.path(), Setting::Off).unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(shown()["event"], "runtime_active");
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
        let sent = std::cell::RefCell::new(Vec::new());
        let accept = |event: &Event| {
            sent.borrow_mut()
                .push(event.properties.clients.clone().unwrap());
        };

        // Starting: counted at once, with the clients seen so far.
        count_server(dir.path(), clients(&["submilli"]), 10, "phc_test", accept);
        // Later that day: kept for the next count, not sent.
        count_server(
            dir.path(),
            clients(&["@submilli/sdk", "other"]),
            10,
            "phc_test",
            accept,
        );
        count_server(dir.path(), clients(&["other"]), 10, "phc_test", accept);
        assert_eq!(*sent.borrow(), [vec!["submilli".to_owned()]]);
        assert_eq!(
            saved_state(dir.path()).clients,
            ["@submilli/sdk".to_owned(), "other".to_owned()].into()
        );

        // The next day: sent sorted, then cleared.
        count_server(dir.path(), BTreeSet::new(), 11, "phc_test", accept);
        assert_eq!(
            sent.borrow().last().unwrap(),
            &["@submilli/sdk".to_owned(), "other".to_owned()]
        );
        let state = saved_state(dir.path());
        assert_eq!(state.last_counted_day, Some(11));
        assert!(state.clients.is_empty());
    }

    /// The day and its clients are saved before the event leaves, so a send
    /// that fails is not repeated that day.
    #[test]
    fn the_server_claims_the_day_before_it_sends() {
        let dir = tempfile::tempdir().unwrap();
        let mut sends = 0;
        count_server(
            dir.path(),
            clients(&["submilli-cli"]),
            12,
            "phc_test",
            |event| {
                sends += 1;
                assert_eq!(
                    event.properties.clients,
                    Some(vec!["submilli-cli".to_owned()])
                );
                let state = saved_state(dir.path());
                assert_eq!(state.last_counted_day, Some(12));
                assert!(state.clients.is_empty());
            },
        );
        count_server(dir.path(), BTreeSet::new(), 12, "phc_test", |_| sends += 1);
        assert_eq!(sends, 1);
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
        let recorded = take_clients();
        assert!(recorded.contains(OTHER_CLIENT));
        let allowed: BTreeSet<&str> = KNOWN_CLIENTS
            .iter()
            .map(|(_, name)| *name)
            .chain([OTHER_CLIENT])
            .collect();
        assert!(recorded.is_subset(&allowed), "{recorded:?}");

        let dir = tempfile::tempdir().unwrap();
        let mut body = String::new();
        count_server(dir.path(), recorded, 1, "phc_test", |event| {
            body = serde_json::to_string(event).unwrap();
        });
        assert!(body.contains(r#""clients":["other"]"#), "{body}");
        for fragment in ["acme", "build-42", "jdoe"] {
            assert!(!body.contains(fragment), "{body}");
        }
    }

    #[test]
    fn state_survives_a_round_trip_and_only_a_missing_file_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(STATE_FILE);
        assert_eq!(Saved::read(&path).unwrap(), None);

        let mut state = State::new().unwrap().counted_on(7);
        state.clients.insert("submilli".to_owned());
        state.save(&path).unwrap();
        assert_eq!(Saved::read(&path).unwrap(), Some(Saved::On(state)));

        fs::write(&path, b"{not json").unwrap();
        assert!(Saved::read(&path).is_err());
    }

    #[test]
    fn install_ids_are_random_v4_uuids() {
        let first = State::new().unwrap();
        let second = State::new().unwrap();
        assert_ne!(first.install_id, second.install_id);
        let id = uuid::Uuid::parse_str(&first.install_id).unwrap();
        assert_eq!(id.get_version(), Some(uuid::Version::Random));
    }

    #[test]
    fn the_cli_event_carries_only_the_listed_properties() {
        let state = State::new().unwrap();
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
        let mut state = State::new().unwrap().counted_on(3);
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
