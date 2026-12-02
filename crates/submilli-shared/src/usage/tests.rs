//! The usage count's decisions, claims, sends and state file, with a fake
//! clock and fake sends. Nothing here reaches the network: this crate's tests
//! carry no key (`build_key`), and every send is a closure.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::{Instant, UNIX_EPOCH};

use super::*;

const KEY: Option<&str> = Some("phc_test");
/// A UTC day, in days since the Unix epoch.
const DAY: u64 = 20_000;
/// The day the binary under test was built: a year before [`DAY`], so the
/// tests' clocks are ahead of it unless a test says otherwise.
const BUILT: i64 = 19_635;

/// `seconds` into UTC day `day`.
fn at(day: u64, seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(day * 86_400 + seconds)
}

fn timestamp(time: SystemTime) -> Timestamp {
    Timestamp::try_from(time).unwrap()
}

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

/// What `submilli run` claims at `time`.
fn claim(dir: &Path, time: SystemTime) -> Option<Claim> {
    claim_cli_count(dir, "run", || time, BUILT, KEY, env(&[]))
}

/// What a server's check claims at `time`, having served `clients`.
fn server_claim(dir: &Path, clients: &[&'static str], time: SystemTime) -> Option<Claim> {
    claim_server_count(
        dir,
        clients.iter().copied().collect(),
        || time,
        BUILT,
        "phc_test",
    )
}

fn saved_state(dir: &Path) -> State {
    match Saved::read(&dir.join(STATE_FILE)) {
        Ok(Some(Saved::On(state))) => *state,
        other => panic!("expected a counting install, found {other:?}"),
    }
}

fn last_event(dir: &Path) -> DayEvent {
    match saved_state(dir).last_event {
        Some(LastEvent::Usable(event)) => *event,
        other => panic!("expected a usable event, found {other:?}"),
    }
}

fn json(event: &Event) -> serde_json::Value {
    serde_json::to_value(event).unwrap()
}

fn has_unwritable(status: &CliStatus) -> bool {
    status
        .off
        .iter()
        .any(|reason| matches!(reason, OffReason::UnwritableState(_)))
}

/// The state file as JSON, to change it as another version would.
fn saved_json(dir: &Path) -> serde_json::Value {
    serde_json::from_slice(&fs::read(dir.join(STATE_FILE)).unwrap()).unwrap()
}

fn save_json(dir: &Path, saved: &serde_json::Value) {
    fs::write(dir.join(STATE_FILE), saved.to_string()).unwrap();
}

/// What `run` logs on this thread at the warning level, as text.
fn warnings(run: impl FnOnce()) -> String {
    let log = Arc::new(Mutex::new(Vec::new()));
    let writer = Arc::clone(&log);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || LogWriter(Arc::clone(&writer)))
        .finish();
    tracing::subscriber::with_default(subscriber, run);
    let bytes = log.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

/// Appends what a log writes to a shared buffer.
struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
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
/// one or a false word, in any case, turns the count off. A value that is not
/// UTF-8 is checked through the binary, in `usage_cli`.
#[test]
fn do_not_track_and_ci_variables_are_set_by_any_but_a_false_value() {
    let set = ["1", "true", "yes", "on", " TRUE ", "anything"];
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
    assert_eq!(turn_off(dir.path()).unwrap(), path);
    assert_eq!(Saved::read(&path).unwrap(), Some(Saved::Off));
    assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"usage":"off"}"#);
    let status = cli_status(dir.path());
    assert!(status.off.contains(&OffReason::Setting), "{status:?}");
    assert_eq!(status.install_id, None);
    assert_eq!(status.state_file, path);

    // On removes the off setting, and starts no install by itself.
    turn_on(dir.path()).unwrap();
    assert!(!path.exists());
    assert!(!cli_status(dir.path()).off.contains(&OffReason::Setting));

    // Off after counting forgets the install id. On again keeps it gone,
    // and the next count starts a new install.
    let first = claim(dir.path(), at(DAY, 0)).unwrap();
    assert_eq!(
        cli_status(dir.path()).install_id.as_deref(),
        Some(first.event.distinct_id.as_str())
    );
    turn_off(dir.path()).unwrap();
    assert_eq!(cli_status(dir.path()).install_id, None);
    turn_on(dir.path()).unwrap();
    let next = claim(dir.path(), at(DAY, 10)).unwrap();
    assert_eq!(next.attempt, Attempt::Install);
    assert_ne!(next.event.distinct_id, first.event.distinct_id);

    // On leaves a counting install as it is.
    let before = fs::read(&path).unwrap();
    turn_on(dir.path()).unwrap();
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn off_writes_prints_and_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(STATE_FILE);
    turn_off(dir.path()).unwrap();
    let before = fs::read(&path).unwrap();

    // No claim: `report_cli` prints no notice and sends nothing.
    assert!(claim(dir.path(), at(DAY, 0)).is_none());
    // The server's checks leave an install turned off as it is too.
    assert!(server_claim(dir.path(), &["submilli"], at(DAY, 0)).is_none());
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn an_opt_out_in_the_environment_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("home");
    let now = || at(DAY, 0);
    for vars in [
        [("DO_NOT_TRACK", "1")],
        [("SUBMILLI_USAGE", "0")],
        [("CI", "true")],
    ] {
        assert!(claim_cli_count(&state_dir, "run", now, BUILT, KEY, env(&vars)).is_none());
    }
    assert!(claim_cli_count(&state_dir, "run", now, BUILT, None, env(&[])).is_none());
    assert!(!state_dir.exists());
}

#[test]
fn a_new_install_prints_the_notice_once() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        claim(dir.path(), at(DAY, 0)).unwrap().attempt,
        Attempt::Install
    );
    assert_eq!(
        claim(dir.path(), at(DAY + 1, 0)).unwrap().attempt,
        Attempt::Day
    );
}

#[test]
fn days_are_utc_days_since_the_epoch() {
    let day = |seconds: i64| utc_day(Timestamp::from_second(seconds).unwrap());
    assert_eq!(day(0), 0);
    assert_eq!(day(SECONDS_PER_DAY - 1), 0);
    assert_eq!(day(SECONDS_PER_DAY), 1);
    assert_eq!(day(-1), -1);
}

/// The day and its event are saved before the event leaves, so whatever
/// happens to the send, the next command finds the day claimed and its event
/// ready to send again.
#[test]
fn the_cli_claims_the_day_before_it_sends() {
    let dir = tempfile::tempdir().unwrap();

    let first = claim(dir.path(), at(DAY, 0)).unwrap();
    assert!(first.event.properties.saved.first_run);
    let saved = last_event(dir.path());
    assert_eq!(saved.uuid, first.event.uuid);
    assert_eq!(saved.claimed_at, timestamp(at(DAY, 0)));
    assert!(!saved.confirmed);

    let next = claim(dir.path(), at(DAY + 1, 0)).unwrap();
    assert!(!next.event.properties.saved.first_run);
    assert_eq!(next.event.distinct_id, first.event.distinct_id);
    assert_ne!(next.event.uuid, first.event.uuid);
}

/// Two commands at once, in the two orders that matter. Each reads the clock
/// once before it takes the lock and once under it, and the racer runs inside
/// one of those reads.
#[test]
fn two_claims_at_once_send_once() {
    // The racer runs while the first holds the lock and before it saves: the
    // lock is busy, so the racer claims nothing, and doesn't wait.
    let dir = tempfile::tempdir().unwrap();
    let reads = Cell::new(0);
    let racer = Cell::new(None);
    let first = claim_cli_count(
        dir.path(),
        "run",
        || {
            reads.set(reads.get() + 1);
            if reads.get() == 2 {
                racer.set(Some(claim(dir.path(), at(DAY, 0)).is_some()));
            }
            at(DAY, 0)
        },
        BUILT,
        KEY,
        env(&[]),
    );
    assert!(first.is_some());
    assert_eq!(racer.get(), Some(false));

    // The racer read the state before the first claimed, and takes the lock
    // after it: it reads the state again under the lock, and claims nothing.
    let dir = tempfile::tempdir().unwrap();
    let reads = Cell::new(0);
    let first = RefCell::new(None);
    let racer = claim_cli_count(
        dir.path(),
        "run",
        || {
            reads.set(reads.get() + 1);
            if reads.get() == 1 {
                *first.borrow_mut() = claim(dir.path(), at(DAY, 0));
            }
            at(DAY, 0)
        },
        BUILT,
        KEY,
        env(&[]),
    );
    assert!(racer.is_none());
    let first = first.into_inner().unwrap();
    assert_eq!(last_event(dir.path()).uuid, first.event.uuid);
}

/// A command reads the clock just before midnight while another claims the
/// new day. The time is read again under the lock, so the saved day never
/// moves back, and a clock that went back claims nothing either.
#[test]
fn a_day_read_before_the_lock_never_moves_the_saved_day_back() {
    let dir = tempfile::tempdir().unwrap();
    let before_midnight = at(DAY, 86_399);
    let after_midnight = at(DAY + 1, 1);
    let reads = Cell::new(0);
    let stale = claim_cli_count(
        dir.path(),
        "run",
        || {
            reads.set(reads.get() + 1);
            if reads.get() == 1 {
                assert!(claim(dir.path(), after_midnight).is_some());
                return before_midnight;
            }
            // The second read happens under the lock.
            assert!(try_lock_state(dir.path()).is_none());
            after_midnight
        },
        BUILT,
        KEY,
        env(&[]),
    );
    assert!(stale.is_none());
    assert_eq!(reads.get(), 2);
    assert_eq!(last_event(dir.path()).claimed_at, timestamp(after_midnight));

    assert!(claim(dir.path(), before_midnight).is_none());
    assert!(server_claim(dir.path(), &[], before_midnight).is_none());
    assert_eq!(last_event(dir.path()).claimed_at, timestamp(after_midnight));
}

/// A short command exits while its send is under way. It waited at most
/// [`EXIT_WAIT`], the event stays unconfirmed, and a later command sends the
/// same event again: the same `uuid`, `timestamp`, command and first run.
#[test]
fn a_command_that_exits_before_its_send_ends_leaves_the_event_to_a_resend() {
    let dir = tempfile::tempdir().unwrap();
    let claimed = claim(dir.path(), at(DAY, 100)).unwrap();
    assert_eq!(claimed.attempt, Attempt::Install);
    let sent_first = json(&claimed.event);

    let (finish, finished) = mpsc::channel::<bool>();
    let started = Instant::now();
    let sending = start_send(dir.path().to_path_buf(), claimed.event, move |_| {
        finished.recv().unwrap_or(false)
    });
    sending.unwrap().wait();
    let waited = started.elapsed();
    assert!(waited >= EXIT_WAIT, "{waited:?}");
    assert!(waited < EXIT_WAIT + Duration::from_secs(2), "{waited:?}");
    assert!(!last_event(dir.path()).confirmed);

    // Within the first send's timeout, nothing is sent again.
    assert!(claim(dir.path(), at(DAY, 101)).is_none());
    // After it, the next command, `check` here, sends the same event.
    let resent =
        claim_cli_count(dir.path(), "check", || at(DAY, 103), BUILT, KEY, env(&[])).unwrap();
    assert_eq!(resent.attempt, Attempt::Resend);
    assert_eq!(json(&resent.event), sent_first);
    assert_eq!(resent.event.timestamp, "2024-10-04T00:01:40.000Z");
    // The abandoned send fails, and confirms nothing.
    drop(finish);
}

/// A command waits at exit for the send it started, a resend as much as a new
/// day's first send, and only until the send ends.
#[test]
fn a_command_waits_for_its_send_only_until_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    claim(dir.path(), at(DAY, 0)).unwrap();
    let resent = claim(dir.path(), at(DAY, 3)).unwrap();
    assert_eq!(resent.attempt, Attempt::Resend);
    let started = Instant::now();
    let sending = start_send(dir.path().to_path_buf(), resent.event, |_| false);
    sending.unwrap().wait();
    let elapsed = started.elapsed();
    assert!(elapsed < EXIT_WAIT, "{elapsed:?}");
}

/// The docs promise that a command waits at most 300 ms at exit.
#[test]
fn the_exit_wait_is_300_ms_as_documented() {
    assert_eq!(EXIT_WAIT, Duration::from_millis(300));
}

/// A resend sends the event as the claim saved it, whichever binary sends it:
/// after an upgrade, its properties are still those of the binary that
/// claimed the day. Only the key and PostHog's two flags are the sender's.
#[test]
fn a_resend_sends_the_event_as_the_claim_saved_it() {
    let dir = tempfile::tempdir().unwrap();
    claim(dir.path(), at(DAY, 0)).unwrap();
    // The day as an older binary on another system claimed it.
    let mut state = saved_state(dir.path());
    let last = state.day_event_mut().unwrap();
    last.properties.version = "0.5.0".to_owned();
    last.properties.os = "windows".to_owned();
    last.properties.arch = "aarch64".to_owned();
    state.save(&dir.path().join(STATE_FILE)).unwrap();
    let first = Event::new("phc_old", &state.install_id, state.day_event().unwrap());

    let resent = claim_cli_count(dir.path(), "check", || at(DAY, 3), BUILT, KEY, env(&[])).unwrap();
    assert_eq!(resent.attempt, Attempt::Resend);
    let mut expected = json(&first);
    expected["api_key"] = "phc_test".into();
    assert_eq!(json(&resent.event), expected);
    assert_eq!(expected["properties"]["version"], "0.5.0");
    assert_eq!(expected["properties"]["command"], "run");
}

/// PostHog's two flags come from the binary that sends, never from the state
/// file, and the file keeps no other property whose name starts with `$`,
/// which PostHog would read as a setting.
#[test]
fn posthog_settings_never_come_from_the_state_file() {
    let dir = tempfile::tempdir().unwrap();
    claim(dir.path(), at(DAY, 0)).unwrap();
    let mut saved = saved_json(dir.path());
    assert!(!saved.to_string().contains('$'), "{saved}");
    let properties = &mut saved["last_event"]["properties"];
    properties["$process_person_profile"] = true.into();
    properties["$geoip_disable"] = false.into();
    properties["$set"] = serde_json::json!({ "email": "dana@example.com" });
    properties["$ip"] = "203.0.113.7".into();
    save_json(dir.path(), &saved);

    let resent = claim(dir.path(), at(DAY, 3)).unwrap();
    assert_eq!(resent.attempt, Attempt::Resend);
    let body = serde_json::to_string(&resent.event).unwrap();
    assert_eq!(body.matches("\"$process_person_profile\":false").count(), 1);
    assert_eq!(body.matches("\"$geoip_disable\":true").count(), 1);
    assert_eq!(body.matches('$').count(), 2, "{body}");
    // The resend's save keeps none of them.
    let kept = fs::read_to_string(dir.path().join(STATE_FILE)).unwrap();
    assert!(!kept.contains('$'), "{kept}");
}

/// A property a later version added is kept in the state file and sent with
/// the others, as that version saved it.
#[test]
fn a_property_from_a_later_version_is_kept_and_sent_again() {
    let dir = tempfile::tempdir().unwrap();
    claim(dir.path(), at(DAY, 0)).unwrap();
    let mut saved = saved_json(dir.path());
    saved["last_event"]["properties"]["shell"] = "zsh".into();
    saved["last_event"]["properties"]["features"] = serde_json::json!({ "mcp": true });
    save_json(dir.path(), &saved);

    let resent = claim(dir.path(), at(DAY, 3)).unwrap();
    assert_eq!(resent.attempt, Attempt::Resend);
    let sent = json(&resent.event);
    assert_eq!(sent["properties"]["shell"], "zsh");
    assert_eq!(
        sent["properties"]["features"],
        serde_json::json!({ "mcp": true })
    );
    assert_eq!(sent["properties"]["command"], "run");
    let kept = saved_json(dir.path());
    assert_eq!(
        kept["last_event"]["properties"],
        saved["last_event"]["properties"]
    );
}

/// A property missing from a saved event, as a later version may drop one,
/// reads as its default. The file stays readable and the event is sent again.
#[test]
fn a_missing_property_reads_as_its_default() {
    let dir = tempfile::tempdir().unwrap();
    claim(dir.path(), at(DAY, 0)).unwrap();
    let mut saved = saved_json(dir.path());
    let properties = saved["last_event"]["properties"].as_object_mut().unwrap();
    properties.remove("first_run");
    properties.remove("os");
    save_json(dir.path(), &saved);

    assert!(
        !cli_status(dir.path())
            .off
            .iter()
            .any(|reason| matches!(reason, OffReason::UnreadableState(_)))
    );
    let resent = claim(dir.path(), at(DAY, 3)).unwrap();
    assert_eq!(resent.attempt, Attempt::Resend);
    let sent = json(&resent.event);
    assert_eq!(sent["properties"]["first_run"], false);
    assert_eq!(sent["properties"]["os"], "");
    assert_eq!(sent["properties"]["version"], env!("CARGO_PKG_VERSION"));
}

/// An event this binary can't use, such as one with a property of another
/// type, leaves the file readable and the install id kept. The event is kept
/// as it was saved and never sent from here: its day stays claimed, and the
/// next day claims a new event. Without a readable `claimed_at`, its day
/// counts as over.
#[test]
fn an_event_that_cannot_be_used_blocks_no_later_day() {
    let dir = tempfile::tempdir().unwrap();
    let first = claim(dir.path(), at(DAY, 0)).unwrap();
    let mut saved = saved_json(dir.path());
    saved["last_event"]["properties"]["first_run"] = "yes".into();
    save_json(dir.path(), &saved);

    let status = cli_status(dir.path());
    assert!(
        !status
            .off
            .iter()
            .any(|reason| matches!(reason, OffReason::UnreadableState(_))),
        "{status:?}"
    );
    assert_eq!(
        status.install_id.as_deref(),
        Some(first.event.distinct_id.as_str())
    );
    for seconds in [3, 120, 86_399] {
        assert!(claim(dir.path(), at(DAY, seconds)).is_none(), "{seconds}");
    }
    // A server's check saves its clients beside the event, as it was saved.
    assert!(server_claim(dir.path(), &["submilli"], at(DAY, 300)).is_none());
    assert_eq!(saved_json(dir.path())["last_event"], saved["last_event"]);

    let next = claim(dir.path(), at(DAY + 1, 0)).unwrap();
    assert_eq!(next.attempt, Attempt::Day);
    assert_eq!(next.event.distinct_id, first.event.distinct_id);
    assert_ne!(next.event.uuid, first.event.uuid);
    assert!(!next.event.properties.saved.first_run);

    let mut saved = saved_json(dir.path());
    saved["last_event"]["claimed_at"] = 5.into();
    save_json(dir.path(), &saved);
    assert_eq!(
        claim(dir.path(), at(DAY + 1, 10)).unwrap().attempt,
        Attempt::Day
    );
}

/// A 2xx answer confirms the day's event: nothing is sent again that day.
/// Any other outcome leaves it to a resend.
#[test]
fn a_confirmed_event_is_never_sent_again() {
    let dir = tempfile::tempdir().unwrap();
    let claimed = claim(dir.path(), at(DAY, 0)).unwrap();
    send_and_confirm(dir.path(), &claimed.event, |_| false);
    assert!(!last_event(dir.path()).confirmed);

    let resent = claim(dir.path(), at(DAY, 5)).unwrap();
    assert_eq!(resent.event.uuid, claimed.event.uuid);
    send_and_confirm(dir.path(), &resent.event, |_| true);
    assert!(last_event(dir.path()).confirmed);
    for seconds in [70, 3_600, 86_399] {
        assert!(claim(dir.path(), at(DAY, seconds)).is_none(), "{seconds}");
    }

    // The next day is a new event.
    let next = claim(dir.path(), at(DAY + 1, 0)).unwrap();
    assert_eq!(next.attempt, Attempt::Day);
    assert_ne!(next.event.uuid, claimed.event.uuid);
}

/// An unconfirmed event is sent again on its own day only. The next day
/// claims a new event, and a late confirmation of the old one changes nothing.
#[test]
fn an_earlier_days_event_is_never_sent_again() {
    let dir = tempfile::tempdir().unwrap();
    let old = claim(dir.path(), at(DAY, 86_000)).unwrap();

    let next = claim(dir.path(), at(DAY + 1, 10)).unwrap();
    assert_eq!(next.attempt, Attempt::Day);
    assert_ne!(next.event.uuid, old.event.uuid);
    assert!(!next.event.properties.saved.first_run);

    confirm(dir.path(), &old.event.uuid);
    assert!(!last_event(dir.path()).confirmed);
    let resent = claim(dir.path(), at(DAY + 1, 100)).unwrap();
    assert_eq!(resent.event.uuid, next.event.uuid);
}

/// A clock that went back sends nothing again: neither a time before the
/// day's claim nor one before its last resend has waited.
#[test]
fn a_clock_that_went_back_resends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    claim(dir.path(), at(DAY, 100)).unwrap();
    assert!(claim(dir.path(), at(DAY, 50)).is_none());

    let mut state = saved_state(dir.path());
    if let Some(last) = state.day_event_mut() {
        last.resent_at = Some(timestamp(at(DAY, 500)));
    }
    state.save(&dir.path().join(STATE_FILE)).unwrap();
    assert!(claim(dir.path(), at(DAY, 400)).is_none());
    assert_eq!(
        claim(dir.path(), at(DAY, 560)).unwrap().attempt,
        Attempt::Resend
    );
}

/// A confirm waits for the state lock, so it never overwrites what another
/// process saves meanwhile, such as `usage off`. Once the lock is free, it
/// confirms an event that is still the day's.
#[test]
fn a_confirm_waits_for_the_lock_and_never_overwrites_usage_off() {
    for turned_off in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let claimed = claim(dir.path(), at(DAY, 0)).unwrap();
        let held = lock_state(dir.path()).unwrap();
        let confirming = {
            let state_dir = dir.path().to_path_buf();
            let uuid = claimed.event.uuid.clone();
            std::thread::spawn(move || confirm(&state_dir, &uuid))
        };
        std::thread::sleep(Duration::from_millis(200));
        assert!(!confirming.is_finished(), "a confirm gave up on the lock");
        assert!(!last_event(dir.path()).confirmed);
        if turned_off {
            // What `usage off` saves while it holds the lock.
            Saved::Off.save(&path).unwrap();
        }
        drop(held);
        confirming.join().unwrap();
        if turned_off {
            assert_eq!(Saved::read(&path).unwrap(), Some(Saved::Off));
        } else {
            assert!(last_event(dir.path()).confirmed);
        }
    }
}

/// A save writes `usage.json.tmp` and renames it over `usage.json`. One a
/// process left when it ended mid-save, such as a confirm cut off at exit, is
/// replaced by the next save, so the directory keeps no temporary file.
#[test]
fn a_save_cut_off_at_exit_leaves_no_temporary_file_after_the_next_save() {
    let dir = tempfile::tempdir().unwrap();
    let files = || {
        let mut names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let claimed = claim(dir.path(), at(DAY, 0)).unwrap();
    assert_eq!(files(), [STATE_FILE, LOCK_FILE]);

    fs::write(dir.path().join(STAGED_FILE), r#"{"usage":"on","inst"#).unwrap();
    send_and_confirm(dir.path(), &claimed.event, |_| true);
    assert!(last_event(dir.path()).confirmed);
    assert_eq!(files(), [STATE_FILE, LOCK_FILE]);

    // One its owner can't write, as another user leaves it, goes all the
    // same: removing it takes only the directory.
    if cfg!(unix) {
        let staged = dir.path().join(STAGED_FILE);
        fs::write(&staged, "").unwrap();
        let mut permissions = fs::metadata(&staged).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&staged, permissions).unwrap();
        claim(dir.path(), at(DAY + 1, 0)).unwrap();
        assert_eq!(files(), [STATE_FILE, LOCK_FILE]);
    }
}

/// A day saved more than a day ahead, by a clock that was set far ahead and
/// has since been set right, is replaced by today's, so the count goes on. A
/// day one ahead is kept, and so is today's once claimed.
#[test]
fn a_day_far_ahead_is_replaced_by_today() {
    let dir = tempfile::tempdir().unwrap();
    let ahead = claim(dir.path(), at(DAY + 30, 0)).unwrap();
    assert!(claim(dir.path(), at(DAY + 29, 0)).is_none());

    let today = claim(dir.path(), at(DAY, 100)).unwrap();
    assert_eq!(today.attempt, Attempt::Day);
    assert_ne!(today.event.uuid, ahead.event.uuid);
    assert!(!today.event.properties.saved.first_run);
    assert_eq!(last_event(dir.path()).claimed_at, timestamp(at(DAY, 100)));
    assert!(claim(dir.path(), at(DAY - 1, 0)).is_none());
    assert!(server_claim(dir.path(), &[], at(DAY - 1, 0)).is_none());
    assert_eq!(last_event(dir.path()).claimed_at, timestamp(at(DAY, 100)));
}

/// A saved day one ahead of today's is another process's claim just past
/// midnight, and is kept. Two ahead is far, and today replaces it.
#[test]
fn a_day_two_ahead_is_replaced_and_one_ahead_is_kept() {
    for (ahead, replaced) in [(1, false), (2, true)] {
        let dir = tempfile::tempdir().unwrap();
        let saved = claim(dir.path(), at(DAY + ahead, 0)).unwrap();
        let today = claim(dir.path(), at(DAY, 100));
        assert_eq!(today.is_some(), replaced, "{ahead} days ahead");
        if !replaced {
            assert_eq!(last_event(dir.path()).uuid, saved.event.uuid);
        }
    }
}

/// A clock behind the day the binary was built reads a day in the past, as
/// at boot after it lost its time, or under `faketime -3d`. It counts nothing:
/// a new install writes nothing, and a day already claimed is neither replaced
/// nor sent again, so the real day isn't claimed twice once the clock is
/// right. On the build's day, the count goes on.
#[test]
fn a_clock_behind_the_build_counts_nothing() {
    let built = i64::try_from(DAY).unwrap();
    let count =
        |dir: &Path, time: SystemTime| claim_cli_count(dir, "run", || time, built, KEY, env(&[]));
    let check = |dir: &Path, time: SystemTime| {
        claim_server_count(
            dir,
            BTreeSet::from(["submilli"]),
            || time,
            built,
            "phc_test",
        )
    };
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("home");

    assert!(count(&state_dir, at(DAY - 1, 86_399)).is_none());
    assert!(check(&state_dir, at(DAY - 1, 86_399)).is_none());
    assert!(!state_dir.exists());

    let today = count(&state_dir, at(DAY, 0)).unwrap();
    assert_eq!(today.attempt, Attempt::Install);
    let saved = fs::read(state_dir.join(STATE_FILE)).unwrap();
    for behind in [1, 3] {
        assert!(count(&state_dir, at(DAY - behind, 0)).is_none(), "{behind}");
        assert!(check(&state_dir, at(DAY - behind, 0)).is_none(), "{behind}");
    }
    assert_eq!(fs::read(state_dir.join(STATE_FILE)).unwrap(), saved);
}

/// A day saved far ahead, by a clock that was set ahead, is replaced by
/// today's only when the clock isn't behind the build. A clock behind it is
/// the one that is wrong, so the saved day stays.
#[test]
fn a_day_far_ahead_is_replaced_only_by_a_clock_not_behind_the_build() {
    let built = i64::try_from(DAY).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let count =
        |time: SystemTime| claim_cli_count(dir.path(), "run", || time, built, KEY, env(&[]));
    let ahead = count(at(DAY + 30, 0)).unwrap();

    assert!(count(at(DAY - 1, 0)).is_none());
    assert_eq!(last_event(dir.path()).uuid, ahead.event.uuid);

    let today = count(at(DAY, 0)).unwrap();
    assert_eq!(today.attempt, Attempt::Day);
    assert_eq!(last_event(dir.path()).claimed_at, timestamp(at(DAY, 0)));
}

/// Resends come at most once a minute, however many commands run.
#[test]
fn resends_come_at_most_once_a_minute() {
    let dir = tempfile::tempdir().unwrap();
    claim(dir.path(), at(DAY, 0)).unwrap();
    assert!(claim(dir.path(), at(DAY, 1)).is_none());
    assert_eq!(
        claim(dir.path(), at(DAY, 3)).unwrap().attempt,
        Attempt::Resend
    );
    for seconds in [4, 30, 62] {
        assert!(claim(dir.path(), at(DAY, seconds)).is_none(), "{seconds}");
    }
    assert_eq!(
        claim(dir.path(), at(DAY, 63)).unwrap().attempt,
        Attempt::Resend
    );
    assert!(claim(dir.path(), at(DAY, 64)).is_none());
    assert_eq!(
        last_event(dir.path()).resent_at,
        Some(timestamp(at(DAY, 63)))
    );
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

        assert!(claim(dir.path(), at(DAY, 0)).is_none());
        assert!(server_claim(dir.path(), &["submilli"], at(DAY, 0)).is_none());
        assert_eq!(fs::read(&path).unwrap(), contents);
        let status = cli_status(dir.path());
        assert!(
            matches!(status.off.last(), Some(OffReason::UnreadableState(_))),
            "{status:?}"
        );
        assert_eq!(status.install_id, None);
        // `show` still prints an event, says it is off, and writes nothing.
        let shown = show(dir.path(), "run").unwrap();
        assert!(shown.new_install);
        assert!(
            matches!(shown.off.last(), Some(OffReason::UnreadableState(_))),
            "{shown:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), contents);

        // `usage on` replaces it: the next command starts a new install.
        turn_on(dir.path()).unwrap();
        assert!(!path.exists());
        assert_eq!(
            claim(dir.path(), at(DAY, 0)).unwrap().attempt,
            Attempt::Install
        );

        // And so does `usage off`.
        fs::write(&path, contents).unwrap();
        turn_off(dir.path()).unwrap();
        assert_eq!(Saved::read(&path).unwrap(), Some(Saved::Off));
    }
}

/// A state that cannot be saved never sends, since no day could be claimed,
/// and `usage status` says so. Root, which permission bits don't stop, sees
/// these cases too. [`a_directory_without_write_permission_sends_nothing`]
/// covers the ones it doesn't.
#[test]
fn a_state_that_cannot_be_saved_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(STATE_FILE);
    let mut state = State::new().unwrap();
    state
        .claim_day(
            timestamp(at(DAY - 1, 0)),
            Invocation::Cli {
                command: "run".to_owned(),
            },
        )
        .unwrap();
    state.save(&path).unwrap();
    let before = fs::read(&path).unwrap();

    // The lock cannot be taken: a directory stands where its file goes.
    fs::create_dir(dir.path().join(LOCK_FILE)).unwrap();
    assert!(claim(dir.path(), at(DAY, 0)).is_none());
    assert!(server_claim(dir.path(), &["submilli"], at(DAY, 0)).is_none());
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(has_unwritable(&cli_status(dir.path())));
    fs::remove_dir(dir.path().join(LOCK_FILE)).unwrap();
    assert!(!has_unwritable(&cli_status(dir.path())));

    // The state directory is a regular file, such as a `~/.submilli` that
    // isn't a directory. It is reported once, and `usage off` fails.
    let file = dir.path().join("home");
    fs::write(&file, "").unwrap();
    assert!(claim(&file, at(DAY, 0)).is_none());
    assert!(server_claim(&file, &["submilli"], at(DAY, 0)).is_none());
    let status = cli_status(&file);
    let unusable: Vec<_> = status
        .off
        .iter()
        .filter(|reason| {
            matches!(
                reason,
                OffReason::UnreadableState(_) | OffReason::UnwritableState(_)
            )
        })
        .collect();
    assert!(
        matches!(unusable[..], [OffReason::UnwritableState(error)] if error.contains("is not a directory")),
        "{status:?}"
    );
    assert!(turn_off(&file).is_err());
    // `show` checks no write, and reports it as a state file it can't read.
    // Windows can read the path through a file as missing.
    if cfg!(unix) {
        let shown = show(&file, "run").unwrap();
        assert!(
            matches!(shown.off.last(), Some(OffReason::UnreadableState(_))),
            "{shown:?}"
        );
    }
    assert!(cli_status(&file.join("below")).off.iter().any(
        |reason| matches!(reason, OffReason::UnwritableState(error) if error.contains("is not a directory"))
    ));

    // A read-only state file. A save renames a new file over it, which Unix
    // allows in a writable directory, so the count goes on there. Windows
    // doesn't, so there the count stops and `status` says why.
    let mut permissions = fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions).unwrap();
    let claimed = claim(dir.path(), at(DAY, 0));
    let status = cli_status(dir.path());
    if cfg!(windows) {
        assert!(claimed.is_none());
        assert!(has_unwritable(&status), "{status:?}");
    } else {
        assert!(claimed.is_some());
        assert!(!has_unwritable(&status), "{status:?}");
    }
}

/// A state directory without write permission, or a lock another user made
/// (as `sudo` does), stops the count, and `usage status` says so. Root
/// ignores permission bits, so when the tests run as root this one finds
/// nothing to show and stops.
#[cfg(unix)]
#[test]
fn a_directory_without_write_permission_sends_nothing() {
    use std::os::unix::fs::PermissionsExt;

    let set_mode = |path: &Path, mode: u32| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("home");
    fs::create_dir(&state_dir).unwrap();
    claim(&state_dir, at(DAY - 1, 0)).unwrap();
    let before = fs::read(state_dir.join(STATE_FILE)).unwrap();

    set_mode(&state_dir, 0o555);
    if tempfile::NamedTempFile::new_in(&state_dir).is_ok() {
        set_mode(&state_dir, 0o755);
        return;
    }
    assert!(claim(&state_dir, at(DAY, 0)).is_none());
    assert!(server_claim(&state_dir, &["submilli"], at(DAY, 0)).is_none());
    assert_eq!(fs::read(state_dir.join(STATE_FILE)).unwrap(), before);
    assert!(has_unwritable(&cli_status(&state_dir)));
    set_mode(&state_dir, 0o755);

    set_mode(&state_dir.join(LOCK_FILE), 0o444);
    assert!(claim(&state_dir, at(DAY, 0)).is_none());
    assert_eq!(fs::read(state_dir.join(STATE_FILE)).unwrap(), before);
    let status = cli_status(&state_dir);
    assert!(
        status.off.iter().any(
            |reason| matches!(reason, OffReason::UnwritableState(error) if error.contains(LOCK_FILE))
        ),
        "{status:?}"
    );
}

#[test]
fn show_prints_the_event_the_cli_sends_and_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(STATE_FILE);
    let shown = || -> serde_json::Value {
        serde_json::from_str(&show(dir.path(), "run").unwrap().event).unwrap()
    };
    // The fields made for each new event.
    let without_event_id = |mut event: serde_json::Value| {
        let fields = event.as_object_mut().unwrap();
        assert!(fields.remove("uuid").unwrap().is_string());
        assert!(fields.remove("timestamp").unwrap().is_string());
        event
    };

    // Before the install starts: a new install's event, and no file.
    let fresh = shown();
    assert_eq!(fresh["properties"]["first_run"], true);
    assert_eq!(fresh["properties"]["command"], "run");
    assert!(show(dir.path(), "run").unwrap().new_install);
    assert!(!path.exists());

    // Once it has started: the event a new day sends, field for field, with
    // the empty key of a build without one.
    claim(dir.path(), at(DAY, 0)).unwrap();
    let mut state = saved_state(dir.path());
    state
        .claim_day(
            timestamp(at(DAY + 1, 0)),
            Invocation::Cli {
                command: "run".to_owned(),
            },
        )
        .unwrap();
    let due = Event::new("", &state.install_id, state.day_event().unwrap());
    let before = fs::read(&path).unwrap();
    assert_eq!(without_event_id(shown()), without_event_id(json(&due)));
    assert!(!show(dir.path(), "run").unwrap().new_install);
    assert_eq!(fs::read(&path).unwrap(), before);

    // Turned off: shown all the same, and the file stays off.
    turn_off(dir.path()).unwrap();
    let before = fs::read(&path).unwrap();
    assert_eq!(shown()["event"], "runtime_active");
    assert!(
        show(dir.path(), "run")
            .unwrap()
            .off
            .contains(&OffReason::Setting)
    );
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
    let clients_sent =
        |claim: Option<Claim>| claim.unwrap().event.properties.saved.clients.unwrap();

    // Starting: counted at once, with the clients seen so far.
    let first = server_claim(dir.path(), &["submilli"], at(DAY, 0));
    assert_eq!(clients_sent(first), ["submilli"]);
    send_and_confirm(dir.path(), &last_event_of(dir.path()), |_| true);
    // Later that day: kept for the next day's event, not sent.
    assert!(server_claim(dir.path(), &["@submilli/sdk", "other"], at(DAY, 300)).is_none());
    assert!(server_claim(dir.path(), &["other"], at(DAY, 600)).is_none());
    assert_eq!(
        saved_state(dir.path()).clients,
        ["@submilli/sdk".to_owned(), "other".to_owned()].into()
    );

    // The next day: sent sorted, then cleared.
    let next = server_claim(dir.path(), &[], at(DAY + 1, 0));
    assert_eq!(clients_sent(next), ["@submilli/sdk", "other"]);
    let state = saved_state(dir.path());
    assert_eq!(
        state.day_event().unwrap().claimed_at,
        timestamp(at(DAY + 1, 0))
    );
    assert!(state.clients.is_empty());
}

/// The event a server's state holds, as its send would carry it.
fn last_event_of(dir: &Path) -> Event {
    let state = saved_state(dir);
    Event::new("phc_test", &state.install_id, state.day_event().unwrap())
}

/// An unconfirmed server event goes again at a later check, with the clients
/// it carried when it was claimed. Clients seen since wait for the next day.
#[test]
fn the_server_resends_its_days_event_with_its_own_clients() {
    let dir = tempfile::tempdir().unwrap();
    let first = server_claim(dir.path(), &["submilli-cli"], at(DAY, 0)).unwrap();
    assert_eq!(first.attempt, Attempt::Install);
    // Saved before the send, so a send that fails is sent again.
    assert_eq!(json(&last_event_of(dir.path())), json(&first.event));

    let resent = server_claim(dir.path(), &["submilli"], at(DAY, 300)).unwrap();
    assert_eq!(resent.attempt, Attempt::Resend);
    assert_eq!(json(&resent.event), json(&first.event));
    assert_eq!(
        saved_state(dir.path()).clients,
        ["submilli".to_owned()].into()
    );

    send_and_confirm(dir.path(), &resent.event, |_| true);
    assert!(server_claim(dir.path(), &[], at(DAY, 600)).is_none());
    let next = server_claim(dir.path(), &[], at(DAY + 1, 0)).unwrap();
    assert_eq!(
        next.event.properties.saved.clients,
        Some(vec!["submilli".to_owned()])
    );
}

/// A server whose state can't be used logs one warning at its first check,
/// naming the problem, and sends nothing. A state directory that is a file is
/// named as the directory. A server whose state can be used logs nothing.
#[test]
fn a_servers_first_check_warns_once_when_its_state_cannot_be_used() {
    let first_check = |state_dir: &Path| {
        warnings(|| {
            start_server_count(state_dir, BTreeSet::new(), "phc_test", |_| {
                panic!("a server with an unusable state sent its event")
            });
        })
    };
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(STATE_FILE), "not json").unwrap();
    let log = first_check(dir.path());
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("WARN"), "{log}");
    assert!(log.contains("its state file can't be read"), "{log}");

    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(LOCK_FILE)).unwrap();
    let log = first_check(dir.path());
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("it can't save its state"), "{log}");

    let file = dir.path().join("home");
    fs::write(&file, "").unwrap();
    let log = first_check(&file);
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("is not a directory"), "{log}");

    // Today's event, confirmed: the first check has nothing to send.
    let dir = tempfile::tempdir().unwrap();
    let claimed = claim_server_count(
        dir.path(),
        BTreeSet::new(),
        SystemTime::now,
        BUILD_DAY,
        "phc_test",
    )
    .unwrap();
    send_and_confirm(dir.path(), &claimed.event, |_| true);
    let log = warnings(|| start_server_count(dir.path(), BTreeSet::new(), "phc_test", |_| false));
    assert_eq!(log, "");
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
    let claimed =
        claim_server_count(dir.path(), recorded, || at(DAY, 0), BUILT, "phc_test").unwrap();
    let body = serde_json::to_string(&claimed.event).unwrap();
    assert!(body.contains(r#""clients":["other"]"#), "{body}");
    let saved = fs::read_to_string(dir.path().join(STATE_FILE)).unwrap();
    for fragment in ["acme", "build-42", "jdoe"] {
        assert!(!body.contains(fragment), "{body}");
        assert!(!saved.contains(fragment), "{saved}");
    }
}

#[test]
fn state_survives_a_round_trip_and_only_a_missing_file_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join(STATE_FILE);
    assert_eq!(Saved::read(&path).unwrap(), None);

    let mut state = State::new().unwrap();
    state
        .claim_day(
            timestamp(at(DAY, 7)),
            Invocation::Server {
                clients: vec!["submilli".to_owned()],
            },
        )
        .unwrap();
    state.clients.insert("other".to_owned());
    if let Some(last) = state.day_event_mut() {
        last.resent_at = Some(timestamp(at(DAY, 70)));
    }
    state.save(&path).unwrap();
    assert_eq!(
        Saved::read(&path).unwrap(),
        Some(Saved::On(Box::new(state)))
    );

    fs::write(&path, b"{not json").unwrap();
    assert!(Saved::read(&path).is_err());
}

#[test]
fn install_ids_and_event_ids_are_random_v4_uuids() {
    let first = State::new().unwrap();
    let second = State::new().unwrap();
    assert_ne!(first.install_id, second.install_id);
    let ids = [first.install_id, random_uuid().unwrap()];
    for id in ids {
        let id = uuid::Uuid::parse_str(&id).unwrap();
        assert_eq!(id.get_version(), Some(uuid::Version::Random));
    }
}

#[test]
fn the_cli_event_carries_only_the_listed_properties() {
    let state = State::new().unwrap();
    let claimed_at = Timestamp::new(1_764_621_784, 5_000_000).unwrap();
    let properties = Properties::new(
        true,
        Invocation::Cli {
            command: "run".to_owned(),
        },
    );
    let day = DayEvent::new(claimed_at, properties).unwrap();
    let event = Event::new("phc_test", &state.install_id, &day);
    assert_eq!(
        json(&event),
        serde_json::json!({
            "api_key": "phc_test",
            "event": "runtime_active",
            "distinct_id": state.install_id,
            "uuid": day.uuid,
            "timestamp": "2025-12-01T20:43:04.005Z",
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
    let state = State::new().unwrap();
    let properties = Properties::new(
        false,
        Invocation::Server {
            clients: vec!["@submilli/sdk".to_owned(), "submilli".to_owned()],
        },
    );
    let day = DayEvent::new(Timestamp::from_second(1_764_621_784).unwrap(), properties).unwrap();
    let event = Event::new("phc_test", &state.install_id, &day);
    assert_eq!(
        json(&event),
        serde_json::json!({
            "api_key": "phc_test",
            "event": "runtime_active",
            "distinct_id": state.install_id,
            "uuid": day.uuid,
            "timestamp": "2025-12-01T20:43:04.000Z",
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
