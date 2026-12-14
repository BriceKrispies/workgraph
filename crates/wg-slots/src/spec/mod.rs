//! The pure parts of the slot queue: the queue rules and their stored form ([`queue`]), the
//! documents and text the commands print ([`view`]) and the options of each command. Nothing here
//! touches the file system, a process or the clock; [`crate::service`] does.

pub mod queue;
pub mod view;

use clap::ArgMatches;
use wg_iface::cli::args::{many, option_text};
use wg_iface::cli::tree::snapshot_command;
use wg_types::WgError;

use queue::{DEFAULT_GRACE_MS, DEFAULT_KIND, Join, Priority, check_kind};

/// The `slot` group, from the snapshot so help and parameters match `contracts/cli.json`.
#[must_use]
pub fn command() -> clap::Command {
    snapshot_command("slot")
}

/// Seconds a waiting ticket may go untouched; the waiting command touches it every few seconds.
pub const WAIT_TTL_SECS: i64 = 30;

/// Seconds a lease taken by `acquire` lasts without a heartbeat or a release.
pub const ACQUIRE_TTL_SECS: i64 = 3600;

/// Seconds a lease held by `run` lasts without a heartbeat; `run` heartbeats several times in it.
pub const RUN_TTL_SECS: i64 = 60;

/// Seconds a ticket that joins through the MCP tool may wait between polls.
pub const TOOL_WAIT_TTL_SECS: i64 = 300;

/// The longest label kept, in characters.
pub const LABEL_MAX_CHARS: usize = 200;

/// The kind, the task and the label every joining command shares.
#[derive(Clone, Debug, PartialEq)]
pub struct Who {
    pub kind: String,
    pub task: Option<String>,
    pub label: String,
    pub priority: Priority,
}

/// The kind, task, label and priority a command was given, checked. A priority that is not given
/// is `normal`.
pub fn who(
    kind: Option<String>,
    task: Option<String>,
    label: Option<String>,
    priority: Option<String>,
) -> Result<Who, WgError> {
    let priority = priority
        .as_deref()
        .map_or(Ok(Priority::Normal), |text| Priority::parse(text.trim()))?;
    let kind = check_kind(kind.as_deref().unwrap_or(DEFAULT_KIND))?;
    let label: String = label
        .unwrap_or_default()
        .trim()
        .chars()
        .take(LABEL_MAX_CHARS)
        .collect();
    Ok(Who {
        kind,
        task: task
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty()),
        label,
        priority,
    })
}

/// The ticket a joining command asks for.
#[must_use]
pub fn join_request(who: &Who, wait_ttl_secs: i64, hold_ttl_secs: i64) -> Join {
    Join {
        task: who.task.clone(),
        label: who.label.clone(),
        priority: who.priority,
        wait_ttl_ms: wait_ttl_secs.max(1) * 1000,
        hold_ttl_ms: hold_ttl_secs.max(1) * 1000,
        grace_ms: DEFAULT_GRACE_MS,
    }
}

/// A whole number of seconds option, or the default when it is not given. A value that is not a
/// positive whole number is refused.
pub fn seconds(m: &ArgMatches, id: &str, default: Option<i64>) -> Result<Option<i64>, WgError> {
    match option_text(m, id) {
        None => Ok(default),
        Some(text) => match text.trim().parse::<i64>() {
            Ok(value) if value > 0 => Ok(Some(value)),
            _ => Err(WgError::validation(format!(
                "{id} must be a whole number of seconds above zero, not '{text}'"
            ))),
        },
    }
}

/// The words of the command `slot run` starts: everything after `--`.
#[must_use]
pub fn command_words(m: &ArgMatches) -> Vec<String> {
    many(m, "command")
}

/// The label of a `run` that was given none: the command line, cut to the label limit.
#[must_use]
pub fn default_label(words: &[String]) -> String {
    words.join(" ").chars().take(LABEL_MAX_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_group_parses_every_subcommand_the_snapshot_declares() {
        let cmd = command();
        let parse = |args: &[&str]| {
            let mut full = vec!["slot"];
            full.extend_from_slice(args);
            cmd.clone().try_get_matches_from(full)
        };
        assert!(
            parse(&[
                "acquire",
                "--kind",
                "heavy",
                "--task",
                "WG-1",
                "--label",
                "x",
                "--timeout",
                "5",
                "--ttl",
                "9"
            ])
            .is_ok()
        );
        assert!(parse(&["release", "heavy-1"]).is_ok());
        assert!(parse(&["acquire", "--priority", "owner"]).is_ok());
        assert!(parse(&["run", "--priority", "background", "--", "x"]).is_ok());
        assert!(parse(&["acquire", "--owner-pid", "42"]).is_ok());
        assert!(
            parse(&[
                "hold",
                "heavy-1",
                "--ttl",
                "60",
                "--lifetime",
                "3600",
                "--owner-pid",
                "7"
            ])
            .is_ok()
        );
        assert!(parse(&["capacity", "--hold-limit", "600"]).is_ok());
        assert!(parse(&["heartbeat", "heavy-1"]).is_ok());
        assert!(parse(&["status", "--kind", "heavy"]).is_ok());
        assert!(parse(&["capacity", "--kind", "heavy", "2"]).is_ok());
        let run = parse(&["run", "--kind", "heavy", "--", "cargo", "test", "-p", "x"])
            .expect("run parses");
        let (_, sub) = run.subcommand().expect("subcommand");
        assert_eq!(command_words(sub), ["cargo", "test", "-p", "x"]);
        assert!(parse(&["run"]).is_err(), "run needs a command");
    }

    #[test]
    fn the_label_is_cut_and_the_kind_defaults() {
        let who = who(
            None,
            Some(String::from(" WG-4 ")),
            Some("y".repeat(500)),
            None,
        )
        .expect("who");
        assert_eq!(who.kind, "heavy");
        assert_eq!(who.task.as_deref(), Some("WG-4"));
        assert_eq!(who.label.chars().count(), LABEL_MAX_CHARS);
        assert!(super::who(Some(String::from("A/b")), None, None, None).is_err());
        assert_eq!(who.priority, Priority::Normal);
        let owner = super::who(None, None, None, Some(String::from("owner"))).expect("who");
        assert_eq!(owner.priority, Priority::Owner);
        assert!(super::who(None, None, None, Some(String::from("urgent"))).is_err());
    }
}
