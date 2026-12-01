//! `submilli usage …` — the anonymous daily usage count: whether it is on and
//! what turns it off, turning it off or on for this install, and the event it
//! sends. None of these commands sends the count.

use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::Subcommand;
use submilli_shared::usage::{self, OffReason};

/// The command `show` prints the event for. Every command sends its own name.
const SHOWN_COMMAND: &str = "run";

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    cmd: Option<UsageCmd>,
}

#[derive(Subcommand)]
enum UsageCmd {
    /// Show whether the count is on, what turns it off, the install id, and
    /// the file that keeps them (the default).
    Status,
    /// Turn the count off for this install and forget its install id.
    Off,
    /// Turn the count back on. The variables that turn it off still do.
    On,
    /// Print the event a command sends, without sending anything.
    Show,
}

impl Args {
    /// The command path telemetry counts this invocation under.
    pub fn label(&self) -> &'static str {
        match self.cmd {
            None | Some(UsageCmd::Status) => "usage.status",
            Some(UsageCmd::Off) => "usage.off",
            Some(UsageCmd::On) => "usage.on",
            Some(UsageCmd::Show) => "usage.show",
        }
    }
}

pub fn execute(args: Args) -> Result<ExitCode> {
    let result = usage::cli_state_dir()
        .map_err(anyhow::Error::from)
        .and_then(|state_dir| match args.cmd.unwrap_or(UsageCmd::Status) {
            UsageCmd::Status => Ok(status(&state_dir)),
            UsageCmd::Off => turn_off(&state_dir),
            UsageCmd::On => turn_on(&state_dir),
            UsageCmd::Show => show(&state_dir),
        });
    match result {
        Ok(output) => {
            println!("{output}");
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            Ok(ExitCode::from(1))
        }
    }
}

fn status(state_dir: &Path) -> String {
    let status = usage::cli_status(state_dir);
    let mut lines = Vec::new();
    if status.off.is_empty() {
        lines.push("usage count: on".to_owned());
    } else {
        lines.push("usage count: off".to_owned());
        lines.extend(
            reasons(&status.off)
                .iter()
                .map(|reason| format!("  {reason}")),
        );
    }
    let install_id = match (&status.install_id, status.off.is_empty()) {
        (Some(id), _) => id.as_str(),
        (None, true) => "none yet, made by the first command counted",
        (None, false) => "none",
    };
    lines.push(format!("install id: {install_id}"));
    if let Some(day) = status.day_ahead {
        lines.push(format!(
            "latest day counted: {day} (UTC), more than a day ahead of this clock, so the next count replaces it"
        ));
    }
    lines.push(format!("state file: {}", status.state_file.display()));
    lines.push(format!("details: {}", usage::DOCS_URL));
    lines.join("\n")
}

fn turn_off(state_dir: &Path) -> Result<String> {
    let path = usage::turn_off(state_dir)
        .with_context(|| format!("cannot save the setting in {}", state_dir.display()))?;
    Ok(format!(
        "✓ turned the usage count off, saved in {}",
        path.display()
    ))
}

fn turn_on(state_dir: &Path) -> Result<String> {
    usage::turn_on(state_dir)
        .with_context(|| format!("cannot save the setting in {}", state_dir.display()))?;
    let mut message = "✓ turned the usage count on".to_owned();
    let off = usage::cli_status(state_dir).off;
    if !off.is_empty() {
        message.push_str(&format!(", but it stays off: {}", reasons(&off).join("; ")));
    }
    Ok(message)
}

/// The event on standard output, so it can be piped, and what it means on
/// standard error. Writes nothing.
fn show(state_dir: &Path) -> Result<String> {
    let shown = usage::show(state_dir, SHOWN_COMMAND).context("cannot build the usage event")?;
    eprintln!(
        "The event `submilli {SHOWN_COMMAND}` sends when the day's count is due. Other commands send their own name as `command`. Nothing was sent."
    );
    if shown.new_install {
        eprintln!("This install has no id yet, so `distinct_id` is a new one that is not kept.");
    }
    if !shown.off.is_empty() {
        eprintln!("The count is off, so nothing is sent. See `submilli usage status`.");
    }
    Ok(shown.event)
}

/// Each reason the count is off, as a person reads it. The advice to replace a
/// state file that cannot be read is left out when no state can be saved, so
/// `usage off` and `on` would fail too.
fn reasons(off: &[OffReason]) -> Vec<String> {
    let saveable = !off
        .iter()
        .any(|reason| matches!(reason, OffReason::UnwritableState(_)));
    off.iter().map(|reason| why(reason, saveable)).collect()
}

fn why(reason: &OffReason, saveable: bool) -> String {
    match reason {
        OffReason::Setting => "turned off with `submilli usage off`".to_owned(),
        OffReason::SubmilliUsage => "SUBMILLI_USAGE turns it off".to_owned(),
        OffReason::DoNotTrack => "DO_NOT_TRACK is set".to_owned(),
        OffReason::Ci(variable) => format!("{variable} is set, so this is a CI run"),
        OffReason::NoKey => "this build has no usage key (builds from source have none)".to_owned(),
        OffReason::UnreadableState(error) if saveable => format!(
            "the state file cannot be read ({error}); `submilli usage off` or `submilli usage on` replaces it"
        ),
        OffReason::UnreadableState(error) => format!("the state file cannot be read ({error})"),
        OffReason::UnwritableState(error) => {
            format!("no day can be saved in the state directory ({error})")
        }
    }
}
