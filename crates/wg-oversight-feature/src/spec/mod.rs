//! The pure parts of `oversight` (`workgraph ps`): process rows and the agent selection, the
//! stdin-reader rule, CPU tracking, the GPU-lock queue, the problem flags, and the report. Nothing
//! here touches the file system, a process or the clock; [`crate::service`] does.

pub mod gpu;
pub mod machine;
pub mod problems;
pub mod process;
pub mod track;
pub mod view;

use clap::ArgMatches;
use wg_iface::cli::args::{flag, many, one};
use wg_iface::cli::tree::snapshot_command;

pub use problems::Thresholds;

/// The `ps` command, from the snapshot so help and parameters match `contracts/cli.json`.
#[must_use]
pub fn command() -> clap::Command {
    snapshot_command("ps")
}

/// The roots agent processes are recognised by when `--root` is not given.
pub const DEFAULT_ROOT: &str = "C:\\dev";

/// The GPU-lock queue directory when `--gpu-queue` is not given.
pub const DEFAULT_GPU_QUEUE: &str = "C:\\dev\\gpu-lock\\queue";

/// The threshold defaults, as the snapshot states them.
pub const DEFAULT_IDLE_MIN: u64 = 15;
pub const DEFAULT_QUEUE_MIN: u64 = 30;
pub const DEFAULT_LOG_IDLE_MIN: u64 = 15;
pub const DEFAULT_TREE_IDLE_MIN: u64 = 15;
pub const DEFAULT_MIN_FREE_GB: f64 = 10.0;
pub const DEFAULT_SAT_PCT: f64 = 95.0;
pub const DEFAULT_SAT_MIN: u64 = 5;
pub const DEFAULT_HOG_MIN: u64 = 3;

/// The options of one `ps` invocation, read from its matches.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub roots: Vec<String>,
    pub gpu_queue: String,
    pub thresholds: Thresholds,
    pub watch: bool,
    pub interval_secs: u64,
    /// Show console hosts and system helpers too (`--all`).
    pub show_all: bool,
}

/// Reads the options of `ps`. A value that does not parse falls back to its default.
#[must_use]
pub fn options(m: &ArgMatches) -> Options {
    let mut roots = many(m, "--root");
    if roots.is_empty() {
        roots.push(String::from(DEFAULT_ROOT));
    }
    Options {
        roots,
        gpu_queue: one(m, "--gpu-queue").unwrap_or_else(|| String::from(DEFAULT_GPU_QUEUE)),
        thresholds: Thresholds {
            idle_min: parsed(m, "--idle-min", DEFAULT_IDLE_MIN),
            queue_min: parsed(m, "--queue-min", DEFAULT_QUEUE_MIN),
            log_idle_min: parsed(m, "--log-idle-min", DEFAULT_LOG_IDLE_MIN),
            tree_idle_min: parsed(m, "--tree-idle-min", DEFAULT_TREE_IDLE_MIN),
            sat_pct: parsed(m, "--sat-pct", DEFAULT_SAT_PCT),
            sat_min: parsed(m, "--sat-min", DEFAULT_SAT_MIN),
            hog_min: parsed(m, "--hog-min", DEFAULT_HOG_MIN),
            min_free_gb: one(m, "--min-free-gb")
                .and_then(|text| text.parse().ok())
                .unwrap_or(DEFAULT_MIN_FREE_GB),
        },
        watch: flag(m, "--watch"),
        interval_secs: parsed(m, "--interval", 30).max(1),
        show_all: flag(m, "--all"),
    }
}

fn parsed<T: std::str::FromStr>(m: &ArgMatches, id: &str, default: T) -> T {
    one(m, id)
        .and_then(|text| text.parse().ok())
        .unwrap_or(default)
}

/// The options of an MCP call or an HTTP request, read from its JSON arguments. Missing values take
/// the same defaults as the command.
#[must_use]
pub fn options_from_json(arguments: &serde_json::Value) -> Options {
    let number = |key: &str, default: u64| {
        arguments
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(default)
    };
    let mut roots: Vec<String> = arguments
        .get("roots")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if roots.is_empty() {
        roots.push(String::from(DEFAULT_ROOT));
    }
    Options {
        roots,
        gpu_queue: arguments
            .get("gpu_queue")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(DEFAULT_GPU_QUEUE)
            .to_owned(),
        thresholds: Thresholds {
            idle_min: number("idle_min", DEFAULT_IDLE_MIN),
            queue_min: number("queue_min", DEFAULT_QUEUE_MIN),
            log_idle_min: number("log_idle_min", DEFAULT_LOG_IDLE_MIN),
            tree_idle_min: DEFAULT_TREE_IDLE_MIN,
            sat_pct: DEFAULT_SAT_PCT,
            sat_min: DEFAULT_SAT_MIN,
            hog_min: DEFAULT_HOG_MIN,
            min_free_gb: arguments
                .get("min_free_gb")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(DEFAULT_MIN_FREE_GB),
        },
        watch: false,
        interval_secs: 30,
        show_all: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The command's arguments come from `contracts/cli.json`, so a threshold flag missing from the
    /// contract is refused by the parser. Parsing each one and reading it back catches that.
    #[test]
    fn every_threshold_flag_is_in_the_contract_and_read_back() {
        let m = command()
            .try_get_matches_from([
                "ps",
                "--idle-min",
                "3",
                "--queue-min",
                "4",
                "--log-idle-min",
                "5",
                "--tree-idle-min",
                "6",
                "--min-free-gb",
                "7.5",
                "--sat-pct",
                "90",
                "--sat-min",
                "2",
                "--hog-min",
                "9",
            ])
            .expect("every threshold flag is in contracts/cli.json");
        let options = options(&m);
        assert_eq!(options.thresholds.idle_min, 3);
        assert_eq!(options.thresholds.queue_min, 4);
        assert_eq!(options.thresholds.log_idle_min, 5);
        assert_eq!(options.thresholds.tree_idle_min, 6);
        assert!((options.thresholds.min_free_gb - 7.5).abs() < f64::EPSILON);
        assert!((options.thresholds.sat_pct - 90.0).abs() < f64::EPSILON);
        assert_eq!(options.thresholds.sat_min, 2);
        assert_eq!(options.thresholds.hog_min, 9);
    }
}
