//! The problem flags: which observations need a look, the thresholds they are judged by, and the
//! de-duplication `--watch` uses so a problem is reported once. Pure.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::gpu::GpuEntry;
use super::track::Observed;

/// The pids of `pid` and every observed process under it, at any depth.
#[must_use]
pub fn tree_members(observed: &[Observed], pid: u32) -> BTreeSet<u32> {
    let mut members = BTreeSet::from([pid]);
    loop {
        let before = members.len();
        for item in observed {
            if members.contains(&item.row.parent) {
                members.insert(item.row.pid);
            }
        }
        if members.len() == before {
            break;
        }
    }
    members
}

/// Seconds since the holder's process tree last used CPU: the smallest idle time among the holder
/// and the processes under it. `None` when the holder is not among the observed processes.
#[must_use]
pub fn tree_idle_secs(observed: &[Observed], pid: u32) -> Option<i64> {
    if !observed.iter().any(|item| item.row.pid == pid) {
        return None;
    }
    let members = tree_members(observed, pid);
    observed
        .iter()
        .filter(|item| members.contains(&item.row.pid))
        .map(|item| item.idle_secs)
        .min()
}

/// The thresholds the flags are judged by. Each is a command-line flag.
#[derive(Clone, Debug, PartialEq)]
pub struct Thresholds {
    /// Minutes without CPU use before an agent process is idle.
    pub idle_min: u64,
    /// Minutes a GPU-lock waiter may queue before it is flagged.
    pub queue_min: u64,
    /// Minutes a GPU-lock holder's log may stay unchanged before it is flagged.
    pub log_idle_min: u64,
    /// Minutes the holder's whole process tree may use no CPU before a quiet log is flagged.
    pub tree_idle_min: u64,
    /// Free gigabytes below which a drive is flagged.
    pub min_free_gb: f64,
    /// Percent of the whole machine's CPU at or above which it counts as saturated.
    pub sat_pct: f64,
    /// Minutes the machine may stay saturated before it is flagged.
    pub sat_min: u64,
    /// Minutes a process must stay busy at a core or more before it is flagged as a hog.
    pub hog_min: u64,
}

/// One fixed drive: its letter and its space.
#[derive(Clone, Debug, PartialEq)]
pub struct Disk {
    pub drive: String,
    pub total_gb: f64,
    pub free_gb: f64,
}

/// A flagged observation. `key` identifies it across samples.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub key: String,
    pub kind: &'static str,
    pub pid: Option<u32>,
    pub message: String,
}

impl Problem {
    /// The problem as a JSON object.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "key": self.key,
            "kind": self.kind,
            "pid": self.pid,
            "message": self.message,
        })
    }
}

/// A command line cut to a readable length for a problem message.
pub(super) fn brief(command: &str) -> String {
    const LIMIT: usize = 120;
    let command = super::view::escape_controls(command);
    if command.chars().count() <= LIMIT {
        return command;
    }
    let head: String = command.chars().take(LIMIT).collect();
    format!("{head}...")
}

/// The flags raised by agent processes: a process tree idle for `idle_min` minutes, and a command
/// that reads standard input with none. A process is judged by its whole tree, so a wrapper shell
/// waiting on a busy child is not idle. A tree whose process is a live GPU-lock waiter (`waiters`,
/// the pids of queue entries in state `waiting`) is not idle either: queueing for the lock is
/// expected, and the queue-wait rule reports it once it has waited too long. A stuck tree is
/// reported once, at its topmost process, not once per process in it. `shown` is the processes to
/// report on; `observed` is every agent process, system helpers included, since they belong to the
/// tree.
#[must_use]
pub fn process_problems(
    shown: &[Observed],
    observed: &[Observed],
    waiters: &BTreeSet<u32>,
    thresholds: &Thresholds,
) -> Vec<Problem> {
    let mut out = Vec::new();
    let threshold = i64::try_from(thresholds.idle_min * 60).unwrap_or(i64::MAX);
    for item in shown {
        let pid = item.row.pid;
        let tree_idle = tree_idle_secs(observed, pid).unwrap_or(item.idle_secs);
        // A parent whose tree is idle too is the top of this tree and reports it.
        let parent_tree_idle = observed
            .iter()
            .any(|other| other.row.pid == item.row.parent)
            .then(|| tree_idle_secs(observed, item.row.parent))
            .flatten();
        let under_idle_parent = parent_tree_idle.is_some_and(|idle| idle >= threshold);
        let waiting_for_gpu = tree_members(observed, pid)
            .iter()
            .any(|member| waiters.contains(member));
        if tree_idle >= threshold && !under_idle_parent && !waiting_for_gpu {
            out.push(Problem {
                key: format!("idle:{pid}"),
                kind: "idle",
                pid: Some(pid),
                message: format!(
                    "no CPU use in its process tree for {} min ({})",
                    tree_idle / 60,
                    brief(&item.row.command)
                ),
            });
        }
        if super::process::reads_stdin_without_input(&item.row.command) {
            out.push(Problem {
                key: format!("stdin:{pid}"),
                kind: "stdin-reader",
                pid: Some(pid),
                message: format!(
                    "reads stdin with no input given ({})",
                    brief(&item.row.command)
                ),
            });
        }
    }
    out
}

/// The flags raised by the GPU-lock queue. Only entries whose process is `alive` are judged; a
/// queue file left behind by a dead process is stale, not a problem. `now` is on the same clock
/// as the entries' `since_unix`. A holder's log being quiet is raised only when its process tree
/// has also used no CPU for `tree_idle_min` minutes: a renderer that is busy but writes its output
/// elsewhere is not stalled. A holder whose tree cannot be read is not raised. `observed` is every
/// agent process, system helpers included, since they belong to the tree.
#[must_use]
pub fn gpu_problems(
    entries: &[GpuEntry],
    alive: &dyn Fn(u32) -> bool,
    observed: &[Observed],
    now: i64,
    thresholds: &Thresholds,
) -> Vec<Problem> {
    let mut out = Vec::new();
    for entry in entries.iter().filter(|entry| alive(entry.pid)) {
        match entry.state.as_str() {
            "running" => {
                let Some(modified) = entry.log_mtime_unix else {
                    continue;
                };
                let quiet_secs = now - modified;
                let tree_idle = tree_idle_secs(observed, entry.pid);
                let tree_quiet = tree_idle.is_some_and(|idle| {
                    idle >= i64::try_from(thresholds.tree_idle_min * 60).unwrap_or(i64::MAX)
                });
                if tree_quiet
                    && quiet_secs >= i64::try_from(thresholds.log_idle_min * 60).unwrap_or(i64::MAX)
                {
                    out.push(Problem {
                        key: format!("gpu-log:{}", entry.pid),
                        kind: "gpu-log-stale",
                        pid: Some(entry.pid),
                        message: format!(
                            "holds the GPU lock; its log has not grown for {} min ({})",
                            quiet_secs / 60,
                            brief(&entry.run)
                        ),
                    });
                }
            }
            "waiting" => {
                let Some(since) = entry.since_unix else {
                    continue;
                };
                let queued_secs = now - since;
                if queued_secs >= i64::try_from(thresholds.queue_min * 60).unwrap_or(i64::MAX) {
                    out.push(Problem {
                        key: format!("gpu-wait:{}", entry.pid),
                        kind: "gpu-waiting",
                        pid: Some(entry.pid),
                        message: format!(
                            "queued for the GPU lock for {} min ({})",
                            queued_secs / 60,
                            brief(&entry.run)
                        ),
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// The drives under `min_free_gb`.
#[must_use]
pub fn disk_problems(disks: &[Disk], thresholds: &Thresholds) -> Vec<Problem> {
    disks
        .iter()
        .filter(|disk| disk.free_gb < thresholds.min_free_gb)
        .map(|disk| Problem {
            key: format!("disk:{}", disk.drive),
            kind: "low-disk",
            pid: None,
            message: format!(
                "{} has {:.1} GB free, below {:.1} GB",
                disk.drive, disk.free_gb, thresholds.min_free_gb
            ),
        })
        .collect()
}

/// The problems not yet in `seen`, which they are added to. A watch keeps one `seen` set for its
/// whole run, so a problem is reported once.
pub fn new_problems(seen: &mut BTreeSet<String>, problems: Vec<Problem>) -> Vec<Problem> {
    problems
        .into_iter()
        .filter(|problem| seen.insert(problem.key.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::process::ProcessRow;

    fn thresholds() -> Thresholds {
        Thresholds {
            idle_min: 15,
            queue_min: 30,
            log_idle_min: 15,
            tree_idle_min: 15,
            min_free_gb: 10.0,
            sat_pct: 95.0,
            sat_min: 5,
            hog_min: 3,
        }
    }

    fn observed(pid: u32, idle_secs: i64, command: &str) -> Observed {
        Observed {
            row: ProcessRow {
                pid,
                parent: 1,
                name: String::from("x"),
                command: command.to_owned(),
                age_secs: 0,
                cpu_secs: 0.0,
            },
            worktree: None,
            task: None,
            cpu_delta_secs: 0.0,
            idle_secs,
        }
    }

    #[test]
    fn idle_and_stdin_readers_are_flagged_at_the_threshold() {
        let items = [
            observed(1, 14 * 60, "cargo test"),
            observed(2, 15 * 60, "cargo test"),
            observed(3, 0, "cat > /dev/null"),
        ];
        let kinds: Vec<(&str, Option<u32>)> =
            process_problems(&items, &items, &BTreeSet::new(), &thresholds())
                .iter()
                .map(|p| (p.kind, p.pid))
                .collect();
        assert_eq!(kinds, vec![("idle", Some(2)), ("stdin-reader", Some(3))]);
    }

    fn observed_with_idle(pid: u32, parent: u32, idle_secs: i64) -> Observed {
        Observed {
            row: ProcessRow {
                pid,
                parent,
                name: String::from("x"),
                command: String::from("x"),
                age_secs: 0,
                cpu_secs: 0.0,
            },
            worktree: None,
            task: None,
            cpu_delta_secs: 0.0,
            idle_secs,
        }
    }

    fn named_observed(pid: u32, parent: u32, name: &str, idle_secs: i64) -> Observed {
        let mut item = observed_with_idle(pid, parent, idle_secs);
        item.row.name = name.to_owned();
        item
    }

    #[test]
    fn wrapper_shell_over_a_busy_tree_is_not_flagged() {
        // A bash wrapper and its pwsh child: the wrapper uses no CPU while the child works.
        let observed = [
            named_observed(10, 1, "bash.exe", 3_000),
            named_observed(11, 10, "pwsh.exe", 3_000),
            named_observed(12, 11, "nemora_render.exe", 60),
        ];
        let problems = process_problems(&observed, &observed, &BTreeSet::new(), &thresholds());
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn stuck_tree_is_reported_once_at_its_topmost_process() {
        let observed = [
            named_observed(10, 1, "bash.exe", 3_000),
            named_observed(11, 10, "cmd.exe", 2_000),
            named_observed(12, 11, "timeout.exe", 2_500),
        ];
        let problems = process_problems(&observed, &observed, &BTreeSet::new(), &thresholds());
        let pids: Vec<Option<u32>> = problems.iter().map(|p| p.pid).collect();
        assert_eq!(pids, vec![Some(10)]);
        assert_eq!(problems[0].kind, "idle");
    }

    #[test]
    fn shell_waiting_on_a_gpu_lock_waiter_is_not_idle() {
        // The shell's only child is the GPU-lock waiter, which has blocked for hours on the mutex.
        let observed = [
            named_observed(10, 1, "bash.exe", 3_000),
            named_observed(11, 10, "gpu-run.ps1", 3_000),
        ];
        let waiters = BTreeSet::from([11]);
        let problems = process_problems(&observed, &observed, &waiters, &thresholds());
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn gpu_lock_waiter_is_still_reported_by_the_queue_wait_rule() {
        let now = 100_000;
        let entries = vec![GpuEntry {
            file: String::from("11.txt"),
            pid: 11,
            state: String::from("waiting"),
            since_unix: Some(now - 31 * 60),
            timeout_min: Some(20),
            cwd: String::new(),
            log: String::new(),
            run: String::from("gpu-run.ps1"),
            log_mtime_unix: None,
        }];
        let alive = |_: u32| true;
        let observed = [
            named_observed(10, 1, "bash.exe", 3_000),
            named_observed(11, 10, "gpu-run.ps1", 3_000),
        ];
        let problems = gpu_problems(&entries, &alive, &observed, now, &thresholds());
        let kinds: Vec<&str> = problems.iter().map(|p| p.kind).collect();
        assert_eq!(kinds, vec!["gpu-waiting"]);
    }

    fn holder_entries(now: i64) -> Vec<GpuEntry> {
        vec![GpuEntry {
            file: String::from("10.txt"),
            pid: 10,
            state: String::from("running"),
            since_unix: Some(now - 3_600),
            timeout_min: Some(20),
            cwd: String::new(),
            log: String::new(),
            run: String::from("nemora_render"),
            log_mtime_unix: Some(now - 1_200),
        }]
    }

    #[test]
    fn quiet_log_with_a_busy_tree_is_not_flagged() {
        let now = 100_000;
        // The holder is idle, but its child rendered a moment ago.
        let observed = [
            observed_with_idle(10, 1, 3_000),
            observed_with_idle(11, 10, 60),
        ];
        let alive = |_: u32| true;
        let problems = gpu_problems(&holder_entries(now), &alive, &observed, now, &thresholds());
        assert!(problems.is_empty());
    }

    #[test]
    fn quiet_log_with_an_idle_tree_is_flagged() {
        let now = 100_000;
        let observed = [
            observed_with_idle(10, 1, 3_000),
            observed_with_idle(11, 10, 2_000),
        ];
        let alive = |_: u32| true;
        let problems = gpu_problems(&holder_entries(now), &alive, &observed, now, &thresholds());
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].kind, "gpu-log-stale");
    }

    #[test]
    fn gpu_holder_and_waiter_are_flagged_only_when_alive() {
        let entry = |pid, state: &str, since, log| GpuEntry {
            file: format!("{pid}.txt"),
            pid,
            state: state.to_owned(),
            since_unix: Some(since),
            timeout_min: Some(20),
            cwd: String::new(),
            log: String::new(),
            run: String::from("capture"),
            log_mtime_unix: log,
        };
        let now = 100_000;
        let entries = vec![
            entry(10, "running", now - 3_600, Some(now - 1_200)),
            entry(11, "waiting", now - 2_000, None),
            entry(12, "waiting", now - 4_000, None),
        ];
        let alive = |pid: u32| pid != 12;
        let observed = [observed_with_idle(10, 1, 3_000)];
        let kinds: Vec<&str> = gpu_problems(&entries, &alive, &observed, now, &thresholds())
            .iter()
            .map(|p| p.kind)
            .collect();
        assert_eq!(kinds, vec!["gpu-log-stale", "gpu-waiting"]);
    }

    #[test]
    fn low_disk_is_flagged_under_the_threshold() {
        let disks = [
            Disk {
                drive: String::from("C:"),
                total_gb: 500.0,
                free_gb: 5.4,
            },
            Disk {
                drive: String::from("D:"),
                total_gb: 900.0,
                free_gb: 200.0,
            },
        ];
        let problems = disk_problems(&disks, &thresholds());
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].key, "disk:C:");
    }

    #[test]
    fn watch_reports_each_problem_once() {
        let mut seen = BTreeSet::new();
        let first = new_problems(
            &mut seen,
            disk_problems(
                &[Disk {
                    drive: String::from("C:"),
                    total_gb: 1.0,
                    free_gb: 1.0,
                }],
                &thresholds(),
            ),
        );
        let again = new_problems(
            &mut seen,
            disk_problems(
                &[Disk {
                    drive: String::from("C:"),
                    total_gb: 1.0,
                    free_gb: 1.0,
                }],
                &thresholds(),
            ),
        );
        assert_eq!(first.len(), 1);
        assert!(again.is_empty());
    }
}
