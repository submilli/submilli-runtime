//! The anonymous daily usage count: one stored `runtime_active` event per
//! install and UTC day, so the maintainers can tell whether Submilli runs
//! outside the team. [`Event`] holds every field it sends: the event's id and
//! time, the version, OS, architecture and binary, the CLI's top-level command
//! or the server's clients by short name, whether it is the install's first
//! event, the schema version, a random install id, and two flags that keep
//! PostHog from making a person profile or a location out of it.
//!
//! Events go to Submilli's dedicated "Runtime usage" PostHog project, whose
//! settings discard client IP addresses. Nothing is sent unless the build
//! carries that project's key (`SUBMILLI_USAGE_KEY` at compile time), and
//! nothing in CI or after an opt-out: `submilli usage off`, a server's
//! `usage: false`, `SUBMILLI_USAGE=0`, or `DO_NOT_TRACK=1`. This is separate
//! from `SUBMILLI_TELEMETRY`, the opt-in crash and metrics reporting.
//!
//! A day is claimed in the state file, under a lock only one process holds,
//! before its event is first sent. The claim saves the event: a random `uuid`,
//! the claim's time as its `timestamp`, and its properties. A 2xx answer marks
//! it confirmed. Until then, a later check the same day, by a binary of any
//! version, sends the saved event again, at most once a minute. PostHog stores
//! one event for a `uuid`, event name, `distinct_id` and UTC date, so a day
//! keeps one event however often it is sent. An earlier day's event is never
//! sent again.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

/// The reference page on what the count sends and every way to turn it off.
pub const DOCS_URL: &str = "https://submilli.ai/docs/reference/usage-data";

const ENDPOINT: &str = "https://us.i.posthog.com/i/v0/e/";
const COMPILED_KEY: Option<&str> = option_env!("SUBMILLI_USAGE_KEY");
const EVENT_NAME: &str = "runtime_active";
const SCHEMA_VERSION: u32 = 1;
/// The longest one send may take.
const TIMEOUT: Duration = Duration::from_secs(2);
/// The longest a command waits at exit for the send it started, of a new
/// day's event or of an unconfirmed one again. A short command would otherwise
/// end before a send of 100 to 400 ms is over. An unconfirmed event is sent
/// again at most once a minute, so the wait delays the first command of a day
/// and, until the event is confirmed, at most one command a minute after it.
/// What the wait doesn't cover, a later resend does.
const EXIT_WAIT: Duration = Duration::from_millis(300);
/// The least time between two resends of an unconfirmed event.
const RESEND_INTERVAL: Duration = Duration::from_secs(60);
const STATE_FILE: &str = "usage.json";
/// Beside the state file, which each save replaces and so cannot hold a lock.
const LOCK_FILE: &str = "usage.lock";
const SECONDS_PER_DAY: i64 = 86_400;
/// How often a running server saves the clients it has seen and checks
/// whether a count is due. Bounds the clients a stopped server loses.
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
    /// It is left as it is until `submilli usage off` or `on` replaces it,
    /// which they can only when the state can be saved.
    UnreadableState(String),
    /// No day can be saved in the state directory, with the error: it is not
    /// a directory, or the lock or a new state file cannot be written there.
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
    /// The latest day counted (UTC), when it is more than a day after today:
    /// a clock that was set far ahead claimed it, and has since been set
    /// right. The next count replaces it with today.
    pub day_ahead: Option<Date>,
}

/// What `submilli usage show` prints: the event, and what to know about it.
#[derive(Debug)]
pub struct Shown {
    /// The event, as pretty-printed JSON.
    pub event: String,
    /// The install has no id yet, so the event's `distinct_id` is made for it
    /// and not kept.
    pub new_install: bool,
    /// Why the count is off, as far as reading tells: the opt-outs, and a
    /// state file that can't be read. Whether a day can be saved takes a
    /// write to find out, which [`cli_status`] makes and [`show`] doesn't.
    pub off: Vec<OffReason>,
}

/// A send under way, which the command that started it waits for at exit
/// with [`Sending::wait`].
#[must_use = "a command waits for its send at exit"]
pub struct Sending(mpsc::Receiver<()>);

impl Sending {
    /// Returns once the send is over, or after [`EXIT_WAIT`] (300 ms),
    /// whichever comes first. A send still under way then ends with the
    /// process, and a later command sends the same event again.
    pub fn wait(self) {
        let _ = self.0.recv_timeout(EXIT_WAIT);
    }
}

/// The directory that keeps the CLI's usage state: `$SUBMILLI_HOME`, or
/// `.submilli` in the user's home directory (`HOME`, or `USERPROFILE` on
/// Windows). Unlike the CLI's other state, it never falls back to a temporary
/// directory, whose cleanup would forget `submilli usage off`: without either
/// variable there is none, and nothing is counted.
pub fn cli_state_dir() -> io::Result<PathBuf> {
    std::env::var_os("SUBMILLI_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| submilli_build::user_home().map(|home| home.join(".submilli")))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "no directory for the usage state: set SUBMILLI_HOME or {}",
                    submilli_build::HOME_VARIABLE
                ),
            )
        })
}

/// Whether the CLI install in `state_dir` counts, and why not. Tries what a
/// save needs with [`check_writable`], which leaves nothing behind.
pub fn cli_status(state_dir: &Path) -> CliStatus {
    let state_file = state_dir.join(STATE_FILE);
    let saved = Saved::read(&state_file);
    let mut off = readable_off_reasons(&saved);
    if let Err(error) = check_writable(state_dir) {
        off.push(OffReason::UnwritableState(error.to_string()));
    }
    let state = match saved {
        Ok(Some(Saved::On(state))) => Some(*state),
        Ok(Some(Saved::Off) | None) | Err(_) => None,
    };
    let now = read_clock(&SystemTime::now);
    CliStatus {
        off,
        day_ahead: state
            .as_ref()
            .zip(now)
            .and_then(|(state, now)| state.day_ahead(now)),
        install_id: state.map(|state| state.install_id),
        state_file,
    }
}

/// Turns the CLI install's count off and returns the file that keeps the
/// setting. Replaces the install's state, forgetting its id, so turning the
/// count on again starts a new install.
pub fn turn_off(state_dir: &Path) -> io::Result<PathBuf> {
    let path = state_dir.join(STATE_FILE);
    let _lock = lock_state(state_dir)?;
    Saved::Off.save(&path)?;
    Ok(path)
}

/// Turns the CLI install's count back on: removes a saved off, or a state file
/// that cannot be read, and leaves a counting install as it is. Starts no
/// install by itself.
pub fn turn_on(state_dir: &Path) -> io::Result<()> {
    let path = state_dir.join(STATE_FILE);
    if matches!(Saved::read(&path), Ok(None | Some(Saved::On(_)))) {
        return Ok(());
    }
    let _lock = lock_state(state_dir)?;
    match Saved::read(&path) {
        Ok(None | Some(Saved::On(_))) => Ok(()),
        Ok(Some(Saved::Off)) | Err(_) => fs::remove_file(&path),
    }
}

/// The event the CLI sends for `command` when a new day's count is due, from
/// the install's state. Writes and sends nothing, whether the count is on or
/// off: its `uuid` and `timestamp` are made now and not kept, and so is the
/// install id before the install has one. A build without a key shows an
/// empty `api_key`.
pub fn show(state_dir: &Path, command: &'static str) -> io::Result<Shown> {
    let saved = Saved::read(&state_dir.join(STATE_FILE));
    let off = readable_off_reasons(&saved);
    let (state, new_install) = match saved {
        Ok(Some(Saved::On(state))) => (*state, false),
        Ok(Some(Saved::Off) | None) | Err(_) => (State::new()?, true),
    };
    let now = Timestamp::try_from(SystemTime::now()).map_err(io::Error::other)?;
    let properties = Properties::new(
        state.last_event.is_none(),
        Invocation::Cli {
            command: command.to_owned(),
        },
    );
    let day = DayEvent::new(now, properties)?;
    let key = build_key().map(str::trim).unwrap_or_default();
    let event = Event::new(key, &state.install_id, &day);
    Ok(Shown {
        event: serde_json::to_string_pretty(&event)?,
        new_install,
        off,
    })
}

/// Counts this `submilli` command, by its top-level subcommand name, when the
/// CLI install has a count due today (UTC): a new day's event, or today's
/// event again while PostHog hasn't confirmed it. Prints a one-line notice
/// when the install starts. Never fails: the claim is saved first, then the
/// event is sent from a detached thread with a short timeout. Returns the
/// send, which the command waits for at exit, up to [`EXIT_WAIT`].
pub fn report_cli(command: &'static str) -> Option<Sending> {
    let state_dir = cli_state_dir().ok()?;
    let claim = claim_cli_count(
        &state_dir,
        command,
        SystemTime::now,
        build_key(),
        process_env,
    )?;
    if claim.attempt == Attempt::Install {
        notify(CLI_NOTICE);
    }
    start_send(state_dir, claim.event, send)
}

/// Counts this server: a check now and every 5 minutes counts each UTC day,
/// with the clients it served (see [`record_client`]) since its previous
/// event, and sends an unconfirmed event again. Call it once the server is
/// serving, and only when its `usage` setting is on. Returns at once: the
/// checks run on a detached thread. When the count is on but the server's
/// state can't be read or saved, logs one warning at its first check, since
/// nothing is sent until that is fixed.
pub fn report_server() {
    let Some(key) = permitted_key(build_key(), Setting::On, process_env) else {
        return;
    };
    let state_dir = match cli_state_dir() {
        Ok(dir) => dir.join("server"),
        Err(error) => {
            tracing::warn!(%error, "usage count sends nothing: it has no state directory");
            return;
        }
    };
    let _ = std::thread::Builder::new()
        .name("submilli-usage".into())
        .spawn(move || {
            warn_if_unusable(&state_dir);
            loop {
                let claim = claim_server_count(&state_dir, take_clients(), SystemTime::now, key);
                if let Some(claim) = claim {
                    if claim.attempt == Attempt::Install {
                        notify(SERVER_NOTICE);
                    }
                    send_and_confirm(&state_dir, &claim.event, send);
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

/// The CLI install's own choice, apart from the environment: `submilli usage
/// on` or `off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Setting {
    On,
    Off,
}

/// What a check finds due, and so which send of a day's event a claim is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attempt {
    /// The first event of a new install, which prints the notice.
    Install,
    /// The first send of a new day's event.
    Day,
    /// The day's event again, while PostHog hasn't confirmed it.
    Resend,
}

/// What a count claimed: the event to send, and which send of it this is.
struct Claim {
    event: Event,
    attempt: Attempt,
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

/// Why the count is off, from the environment and the state file as `saved`
/// read: every reason but a state directory where no day can be saved, which
/// takes a write to find out. A state directory that is not a directory is
/// left to that check, so it is reported once.
fn readable_off_reasons(saved: &io::Result<Option<Saved>>) -> Vec<OffReason> {
    let setting = setting_of(saved.as_ref().ok().and_then(Option::as_ref));
    let mut off = opt_outs(build_key(), setting, process_env);
    if let Some(error) = unreadable(saved) {
        off.push(OffReason::UnreadableState(error.to_string()));
    }
    off
}

/// The error of a state file that exists but cannot be read or parsed. `None`
/// for a state directory that is not a directory, which [`check_writable`]
/// reports.
fn unreadable(saved: &io::Result<Option<Saved>>) -> Option<&io::Error> {
    saved
        .as_ref()
        .err()
        .filter(|error| error.kind() != io::ErrorKind::NotADirectory)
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

/// The clock's time. `None` for a clock outside the years -9999 to 9999.
fn read_clock(clock: &impl Fn() -> SystemTime) -> Option<Timestamp> {
    Timestamp::try_from(clock()).ok()
}

/// Days since the Unix epoch, in UTC.
fn utc_day(time: Timestamp) -> i64 {
    time.as_second().div_euclid(SECONDS_PER_DAY)
}

/// Whether at least `wait` passed from `since` to `now`. A clock that went
/// back has waited nothing.
fn waited(since: Timestamp, now: Timestamp, wait: Duration) -> bool {
    Duration::try_from(now.duration_since(since)).is_ok_and(|elapsed| elapsed >= wait)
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

/// Logs why a server's count can't use its state in `state_dir`, if it can't.
/// Each check then claims nothing, and says nothing.
fn warn_if_unusable(state_dir: &Path) {
    let path = state_dir.join(STATE_FILE);
    let saved = Saved::read(&path);
    if let Some(error) = unreadable(&saved) {
        tracing::warn!(
            path = %path.display(),
            %error,
            "usage count sends nothing: its state file can't be read; removing it starts a new install"
        );
    } else if let Err(error) = check_writable(state_dir) {
        tracing::warn!(%error, "usage count sends nothing: it can't save its state");
    }
}

/// Claims what the CLI install in `state_dir` sends for `command`: a new
/// day's event, or the day's unconfirmed event again. Saves the claim and
/// returns the event to send. `None` when the count is off, nothing is due,
/// another process holds the state lock, or the claim cannot be saved. The
/// install's own setting is read before anything is written, so an install
/// turned off writes nothing.
fn claim_cli_count(
    state_dir: &Path,
    command: &'static str,
    clock: impl Fn() -> SystemTime,
    compiled: Option<&'static str>,
    env: impl Fn(&str) -> Option<String>,
) -> Option<Claim> {
    let path = state_dir.join(STATE_FILE);
    let saved = Saved::read(&path).ok()?;
    let key = permitted_key(compiled, setting_of(saved.as_ref()), env)?;
    if !may_be_due(saved.as_ref(), read_clock(&clock)?) {
        return None;
    }
    let _lock = try_lock_state(state_dir)?;
    let state = read_counting(&path)?;
    // Read again under the lock: a time read before it can be a day another
    // process has since claimed past, and must not move the saved day back.
    let now = read_clock(&clock)?;
    let attempt = state.due(now)?;
    let invocation = Invocation::Cli {
        command: command.to_owned(),
    };
    state.claim(&path, now, attempt, key, invocation)
}

/// One check of a running server: keeps the clients it served in its state
/// file and claims what is due, as [`claim_cli_count`] does. A new day's event
/// takes the clients kept since the previous one. Clients that cannot be saved
/// are dropped.
fn claim_server_count(
    state_dir: &Path,
    clients: BTreeSet<&'static str>,
    clock: impl Fn() -> SystemTime,
    key: &'static str,
) -> Option<Claim> {
    let path = state_dir.join(STATE_FILE);
    let saved = Saved::read(&path).ok()?;
    if clients.is_empty() && !may_be_due(saved.as_ref(), read_clock(&clock)?) {
        return None;
    }
    let _lock = try_lock_state(state_dir)?;
    let mut state = read_counting(&path)?;
    let kept = state.clients.len();
    state.clients.extend(clients.into_iter().map(str::to_owned));
    let now = read_clock(&clock)?;
    let Some(attempt) = state.due(now) else {
        if state.clients.len() > kept {
            let _ = state.save(&path);
        }
        return None;
    };
    let invocation = Invocation::Server {
        clients: state.clients.iter().cloned().collect(),
    };
    state.claim(&path, now, attempt, key, invocation)
}

/// The counting install in `path`, read under the state lock, or a new one
/// when there is no state file. `None` for an install turned off, a state file
/// that cannot be read, and a new install without a random id.
fn read_counting(path: &Path) -> Option<State> {
    match Saved::read(path).ok()? {
        Some(Saved::On(state)) => Some(*state),
        Some(Saved::Off) => None,
        None => State::new().ok(),
    }
}

/// Whether a count may be due for what the state file held, read without the
/// lock. A claim reads the file and the clock again under the lock before it
/// decides.
fn may_be_due(saved: Option<&Saved>, now: Timestamp) -> bool {
    match saved {
        Some(Saved::On(state)) => state.due(now).is_some(),
        Some(Saved::Off) => false,
        None => true,
    }
}

/// Starts sending a claimed event on a detached thread. Returns the send,
/// which the command waits for at exit.
fn start_send(
    state_dir: PathBuf,
    event: Event,
    send: impl FnOnce(&Event) -> bool + Send + 'static,
) -> Option<Sending> {
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("submilli-usage".into())
        .spawn(move || {
            send_and_confirm(&state_dir, &event, send);
            let _ = done.send(());
        })
        .ok()?;
    Some(Sending(finished))
}

/// Sends the event, and once PostHog accepts it, marks it confirmed so it is
/// never sent again.
fn send_and_confirm(state_dir: &Path, event: &Event, send: impl FnOnce(&Event) -> bool) {
    if send(event) {
        confirm(state_dir, &event.uuid);
    }
}

/// Sends the event. `true` when PostHog accepted it with a 2xx answer.
fn send(event: &Event) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .build()
        .into();
    agent
        .post(ENDPOINT)
        .send_json(event)
        .is_ok_and(|response| response.status().is_success())
}

/// Marks the day's event with `uuid` confirmed. Waits for the state lock, so
/// it never overwrites what another process saved meanwhile: it changes
/// nothing when the install has since claimed another day or turned off. An
/// event left unconfirmed, such as by a command that exits first, is sent
/// again with the same `uuid`, and PostHog stores it once.
fn confirm(state_dir: &Path, uuid: &str) {
    let path = state_dir.join(STATE_FILE);
    let Ok(_lock) = lock_state(state_dir) else {
        return;
    };
    let Ok(Some(Saved::On(mut state))) = Saved::read(&path) else {
        return;
    };
    let Some(last) = state
        .last_event
        .as_mut()
        .filter(|last| last.uuid == uuid && !last.confirmed)
    else {
        return;
    };
    last.confirmed = true;
    let _ = state.save(&path);
}

/// Waits for the state lock, for the `usage` commands a person runs and for a
/// confirm, which runs off the command's path. The wait is short: nothing
/// holds the lock across a send. Held until the returned file is dropped.
fn lock_state(state_dir: &Path) -> io::Result<File> {
    let file = open_lock(state_dir)?;
    file.lock()?;
    Ok(file)
}

/// The state lock, held until the returned file is dropped. `None` when
/// another process holds it or it cannot be taken: a claim, which runs before
/// the command, never waits.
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

/// Why a count could not save a day in `state_dir`, for `usage status` and a
/// server's first check, which would otherwise say nothing of an install that
/// never counts. A claim needs no check of its own: it saves before it sends,
/// and a failed save sends nothing. This one tries what a save needs and
/// leaves nothing behind, so `usage show`, which writes nothing, skips it: the
/// lock, opened as a count opens it, and a temporary file, made and removed
/// where the state file goes (or in the nearest directory that exists, where
/// a count would create the rest). A save then renames its temporary file
/// over the state file. Unix allows that over a read-only file in a writable
/// directory, but Windows doesn't, so there the file must not be read-only.
fn check_writable(state_dir: &Path) -> io::Result<()> {
    let with_path = |path: &Path, error: io::Error| {
        io::Error::new(error.kind(), format!("{}: {error}", path.display()))
    };
    let Some(existing) = state_dir.ancestors().find(|dir| dir.exists()) else {
        return Ok(());
    };
    if !existing.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("{} is not a directory", existing.display()),
        ));
    }
    let lock = state_dir.join(LOCK_FILE);
    match OpenOptions::new().read(true).write(true).open(&lock) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(with_path(&lock, error));
        }
        Ok(_) | Err(_) => {}
    }
    tempfile::NamedTempFile::new_in(existing).map_err(|error| with_path(existing, error))?;
    let state_file = state_dir.join(STATE_FILE);
    if cfg!(windows) && fs::metadata(&state_file).is_ok_and(|file| file.permissions().readonly()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is read-only", state_file.display()),
        ));
    }
    Ok(())
}

/// What `usage.json` holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "usage", rename_all = "lowercase")]
enum Saved {
    On(Box<State>),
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

/// What a counting install keeps between runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    /// Random, generated once: nothing about the machine, user or network.
    install_id: String,
    /// The event of the latest day claimed. `None` before the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_event: Option<DayEvent>,
    /// Short names of the clients a server served since its previous event.
    /// Always empty for the CLI.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    clients: BTreeSet<String>,
}

impl State {
    /// A new install under a random version 4 UUID. Fails when the system
    /// has no randomness to give.
    fn new() -> io::Result<Self> {
        Ok(Self {
            install_id: random_uuid()?,
            last_event: None,
            clients: BTreeSet::new(),
        })
    }

    /// What is due at `now`: the first event of a new install, a new day's
    /// once the last event's day is over, or the last event again while
    /// [`DayEvent::resend_due`]. Nothing for a time before the last event's
    /// day, from a clock that went back, unless [`DayEvent::far_ahead_of`]
    /// `now`. A day one ahead is another process's claim just past midnight,
    /// whose clock ran a little ahead of this one, and keeps its claim.
    fn due(&self, now: Timestamp) -> Option<Attempt> {
        let Some(last) = &self.last_event else {
            return Some(Attempt::Install);
        };
        match last.day().cmp(&utc_day(now)) {
            Ordering::Less => Some(Attempt::Day),
            Ordering::Equal => last.resend_due(now).then_some(Attempt::Resend),
            Ordering::Greater if last.far_ahead_of(now) => Some(Attempt::Day),
            Ordering::Greater => None,
        }
    }

    /// The latest day counted, when it is [`DayEvent::far_ahead_of`] `now`.
    fn day_ahead(&self, now: Timestamp) -> Option<Date> {
        self.last_event
            .as_ref()
            .filter(|last| last.far_ahead_of(now))
            .map(|last| last.claimed_at.to_zoned(TimeZone::UTC).date())
    }

    /// Claims what is due at `now`, `attempt`, and saves it: a new day, whose
    /// event `invocation` describes, or the day's event again, as it was
    /// saved. Returns the event to send. `None` when the claim cannot be
    /// saved, or a new event gets no random id.
    fn claim(
        mut self,
        path: &Path,
        now: Timestamp,
        attempt: Attempt,
        key: &'static str,
        invocation: Invocation,
    ) -> Option<Claim> {
        match attempt {
            Attempt::Install | Attempt::Day => self.claim_day(now, invocation).ok()?,
            Attempt::Resend => self.last_event.as_mut()?.resent_at = Some(now),
        }
        self.save(path).ok()?;
        let event = Event::new(key, &self.install_id, self.last_event.as_ref()?);
        Some(Claim { event, attempt })
    }

    /// Claims a new day at `now`. The clients kept so far go with its event,
    /// which `invocation` says. Replaces the previous day's event, which is
    /// never sent again.
    fn claim_day(&mut self, now: Timestamp, invocation: Invocation) -> io::Result<()> {
        let properties = Properties::new(self.last_event.is_none(), invocation);
        self.last_event = Some(DayEvent::new(now, properties)?);
        self.clients.clear();
        Ok(())
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        Saved::On(Box::new(self.clone())).save(path)
    }
}

/// The event that counts one day, saved when the day is claimed and before it
/// is first sent. Each send carries it as it was saved, whichever binary
/// sends it: PostHog stores one event for a `uuid`, event name, `distinct_id`
/// and UTC date.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DayEvent {
    /// A random version 4 UUID, the event's `uuid`.
    uuid: String,
    /// When the day was claimed: the event's `timestamp`, and its UTC day.
    claimed_at: Timestamp,
    /// The event's properties, as the binary that claimed the day made them.
    properties: Properties,
    /// When it was last sent again. `None` before its first resend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resent_at: Option<Timestamp>,
    /// PostHog accepted a send of it with a 2xx answer.
    #[serde(default)]
    confirmed: bool,
}

impl DayEvent {
    /// A new day's event, claimed at `now`. Fails when the system has no
    /// randomness for its id.
    fn new(now: Timestamp, properties: Properties) -> io::Result<Self> {
        Ok(Self {
            uuid: random_uuid()?,
            claimed_at: now,
            properties,
            resent_at: None,
            confirmed: false,
        })
    }

    /// The UTC day it counts.
    fn day(&self) -> i64 {
        utc_day(self.claimed_at)
    }

    /// Whether its day is more than a day after `now`'s: a clock that was set
    /// far ahead claimed it, and has since been set right. Its event is
    /// replaced, or the count would stop until that day.
    fn far_ahead_of(&self, now: Timestamp) -> bool {
        self.day() > utc_day(now).saturating_add(1)
    }

    /// Whether to send it again at `now`, its day: PostHog hasn't confirmed
    /// it, its first send had its [`TIMEOUT`] to finish, and a minute has
    /// passed since its last resend.
    fn resend_due(&self, now: Timestamp) -> bool {
        !self.confirmed
            && waited(self.claimed_at, now, TIMEOUT)
            && self
                .resent_at
                .is_none_or(|resent| waited(resent, now, RESEND_INTERVAL))
    }
}

/// What a new day's event counts.
#[derive(Debug)]
enum Invocation {
    /// A CLI command, by its top-level name.
    Cli { command: String },
    /// A server, with the short names of the clients it served since its
    /// previous event, sorted.
    Server { clients: Vec<String> },
}

/// A random version 4 UUID. Fails when the system has no randomness to give.
fn random_uuid() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .to_string())
}

/// A PostHog capture request. These fields are everything the count sends.
/// All but the key come from the state file: the install id, and the day's
/// event as it was saved.
#[derive(Debug, Serialize)]
struct Event {
    /// The key of the binary that sends it.
    api_key: &'static str,
    event: &'static str,
    distinct_id: String,
    /// The same for every send of a day's event, so PostHog stores it once.
    uuid: String,
    /// When the day was claimed, in RFC 3339 to the millisecond. Sent without
    /// `sent_at`, so PostHog stores it as it is and a resend keeps its date.
    timestamp: String,
    properties: Properties,
}

impl Event {
    fn new(api_key: &'static str, install_id: &str, day: &DayEvent) -> Self {
        Self {
            api_key,
            event: EVENT_NAME,
            distinct_id: install_id.to_owned(),
            uuid: day.uuid.clone(),
            timestamp: format!("{:.3}", day.claimed_at),
            properties: day.properties.clone(),
        }
    }
}

/// An event's properties, made by the binary that claims its day and kept in
/// the state file with it, so every send carries the same ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Properties {
    version: String,
    os: String,
    arch: String,
    /// `cli` or `server`.
    binary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    /// The server's clients since its previous event, sorted short names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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

impl Properties {
    /// A new day's properties, from this binary.
    fn new(first_run: bool, invocation: Invocation) -> Self {
        let (binary, command, clients) = match invocation {
            Invocation::Cli { command } => ("cli", Some(command), None),
            Invocation::Server { clients } => ("server", None, Some(clients)),
        };
        Self {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            binary: binary.to_owned(),
            command,
            clients,
            first_run,
            schema_version: SCHEMA_VERSION,
            process_person_profile: false,
            geoip_disable: true,
        }
    }
}

#[cfg(test)]
mod tests;
