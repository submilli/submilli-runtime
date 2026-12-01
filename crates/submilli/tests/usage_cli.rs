//! `submilli usage …`: the setting it keeps, the reasons it reports, and the
//! event it shows. None of these commands sends anything, and the binary under
//! test carries no usage key unless its build was given one.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn usage(home: &Path, args: &[&str], vars: &[(&str, &str)]) -> Output {
    Command::new(PathBuf::from(env!("CARGO_BIN_EXE_submilli")))
        .arg("usage")
        .args(args)
        // Nothing inherited: no `CI`, no `DO_NOT_TRACK`.
        .env_clear()
        .env("SUBMILLI_HOME", home)
        .env("HOME", home)
        .env("SUBMILLI_TELEMETRY", "0")
        .envs(vars.iter().copied())
        .output()
        .expect("invoke submilli usage")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn off_and_on_are_kept_in_the_state_file() {
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("usage.json");

    let off = usage(home.path(), &["off"], &[]);
    assert!(off.status.success(), "{off:?}");
    assert!(stdout(&off).contains("turned the usage count off"));
    assert_eq!(
        std::fs::read_to_string(&state).unwrap(),
        r#"{"usage":"off"}"#
    );

    let status = stdout(&usage(home.path(), &[], &[]));
    assert!(status.starts_with("usage count: off\n"), "{status}");
    assert!(
        status.contains("turned off with `submilli usage off`"),
        "{status}"
    );
    assert!(status.contains("install id: none\n"), "{status}");
    assert!(
        status.contains(&format!("state file: {}", state.display())),
        "{status}"
    );

    let on = usage(home.path(), &["on"], &[]);
    assert!(on.status.success(), "{on:?}");
    assert!(stdout(&on).contains("turned the usage count on"));
    assert!(!state.exists());
    let status = stdout(&usage(home.path(), &["status"], &[]));
    assert!(!status.contains("submilli usage off"), "{status}");
}

#[test]
fn status_names_each_opt_out_in_the_environment() {
    let home = tempfile::tempdir().unwrap();
    for (vars, reason) in [
        (
            &[("SUBMILLI_USAGE", "0")][..],
            "SUBMILLI_USAGE turns it off",
        ),
        (&[("DO_NOT_TRACK", "1")][..], "DO_NOT_TRACK is set"),
        (&[("CI", "true")][..], "CI is set, so this is a CI run"),
        (
            &[("GITHUB_ACTIONS", "true")][..],
            "GITHUB_ACTIONS is set, so this is a CI run",
        ),
    ] {
        let output = usage(home.path(), &["status"], vars);
        assert!(output.status.success(), "{output:?}");
        let status = stdout(&output);
        assert!(status.starts_with("usage count: off\n"), "{status}");
        assert!(status.contains(reason), "{vars:?}: {status}");
    }
    // Empty and false values set nothing.
    for vars in [
        &[("CI", ""), ("DO_NOT_TRACK", "")][..],
        &[("GITHUB_ACTIONS", "false"), ("DO_NOT_TRACK", "0")][..],
    ] {
        let status = stdout(&usage(home.path(), &["status"], vars));
        assert!(!status.contains("CI run"), "{vars:?}: {status}");
        assert!(!status.contains("DO_NOT_TRACK"), "{vars:?}: {status}");
    }
    // `on` says what still keeps it off.
    let on = stdout(&usage(home.path(), &["on"], &[("DO_NOT_TRACK", "1")]));
    assert!(on.contains("but it stays off: DO_NOT_TRACK is set"), "{on}");
    // Asking writes nothing.
    assert!(!home.path().join("usage.json").exists());
}

#[test]
fn a_state_file_that_cannot_be_read_is_reported_and_kept_until_replaced() {
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("usage.json");
    let unreadable = "\u{feff}{\"usage\":\"off\"}";
    std::fs::write(&state, unreadable).unwrap();

    let status = stdout(&usage(home.path(), &["status"], &[]));
    assert!(status.starts_with("usage count: off\n"), "{status}");
    assert!(status.contains("the state file cannot be read"), "{status}");
    assert!(status.contains("install id: none\n"), "{status}");
    assert_eq!(std::fs::read_to_string(&state).unwrap(), unreadable);

    assert!(usage(home.path(), &["off"], &[]).status.success());
    assert_eq!(
        std::fs::read_to_string(&state).unwrap(),
        r#"{"usage":"off"}"#
    );
}

#[test]
fn show_prints_the_event_and_writes_nothing() {
    let home = tempfile::tempdir().unwrap();
    for setting in [None, Some("off")] {
        if let Some(setting) = setting {
            assert!(usage(home.path(), &[setting], &[]).status.success());
        }
        let before = std::fs::read(home.path().join("usage.json")).ok();
        let output = usage(home.path(), &["show"], &[]);
        assert!(output.status.success(), "{output:?}");
        let event: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(event["event"], "runtime_active");
        assert_eq!(event["properties"]["binary"], "cli");
        assert_eq!(event["properties"]["command"], "run");
        assert_eq!(event["properties"]["$geoip_disable"], true);
        assert_eq!(event["properties"]["$process_person_profile"], false);
        let notes = String::from_utf8_lossy(&output.stderr);
        assert!(notes.contains("Nothing was sent."), "{notes}");
        assert_eq!(std::fs::read(home.path().join("usage.json")).ok(), before);
    }
}
