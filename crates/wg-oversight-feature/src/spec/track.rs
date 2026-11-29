//! CPU tracking across samples: the CPU delta since the previous sample and how long a process has
//! been idle. Pure: the caller supplies the clock and the previous samples, and keeps the result.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::process::{Hints, ProcessRow, select_agent_rows, tasks_by_pid, worktree_of};

/// What was remembered about one process at its previous sample.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub pid: u32,
    /// The process start, as seconds since the epoch (`now - age` at the time of the sample).
    pub start_unix: i64,
    pub cpu_secs: f64,
    /// The last time the process's CPU time changed, or its first sample.
    pub idle_since_unix: i64,
}

/// The remembered processes, by pid.
pub type Tracks = BTreeMap<u32, Track>;

/// One agent process as observed now.
#[derive(Clone, Debug, PartialEq)]
pub struct Observed {
    pub row: ProcessRow,
    pub worktree: Option<String>,
    pub task: Option<String>,
    /// CPU seconds used since the previous sample; zero on the first sample.
    pub cpu_delta_secs: f64,
    /// Seconds since the process last used CPU (or since it was first seen).
    pub idle_secs: i64,
}

/// A pid reused by another process has a different start time; more than this apart is a new
/// process.
const START_TOLERANCE_SECS: i64 = 5;

/// Selects the agent processes of `rows`, observes them against `tracks` at `now`, and updates
/// `tracks` to the new sample. Processes that have gone are dropped from `tracks`.
pub fn observe(
    tracks: &mut Tracks,
    rows: &[ProcessRow],
    roots: &[String],
    own_pid: u32,
    now: i64,
    hints: &Hints,
) -> Vec<Observed> {
    let selected = select_agent_rows(rows, roots, own_pid);
    let tasks = tasks_by_pid(rows, roots, hints);
    let mut next = Tracks::new();
    let mut out = Vec::with_capacity(selected.len());
    for row in selected {
        let start = now - i64::try_from(row.age_secs).unwrap_or(i64::MAX);
        let previous = tracks
            .get(&row.pid)
            .filter(|track| (track.start_unix - start).abs() <= START_TOLERANCE_SECS);
        let (cpu_delta_secs, idle_since_unix) = match previous {
            None => (0.0, now),
            Some(track) => {
                let delta = row.cpu_secs - track.cpu_secs;
                if delta > 0.0 {
                    (delta, now)
                } else {
                    (0.0, track.idle_since_unix)
                }
            }
        };
        let worktree = worktree_of(&row.command, roots);
        let task = tasks.get(&row.pid).cloned();
        next.insert(
            row.pid,
            Track {
                pid: row.pid,
                start_unix: start,
                cpu_secs: row.cpu_secs,
                idle_since_unix,
            },
        );
        out.push(Observed {
            cpu_delta_secs,
            idle_secs: now - idle_since_unix,
            worktree,
            task,
            row,
        });
    }
    *tracks = next;
    out
}

/// The tracks as a JSON array, for the state file.
#[must_use]
pub fn tracks_to_json(tracks: &Tracks) -> Value {
    Value::Array(
        tracks
            .values()
            .map(|track| {
                json!({
                    "pid": track.pid,
                    "start_unix": track.start_unix,
                    "cpu_secs": track.cpu_secs,
                    "idle_since_unix": track.idle_since_unix,
                })
            })
            .collect(),
    )
}

/// The tracks read back from [`tracks_to_json`]; malformed entries are skipped.
#[must_use]
pub fn tracks_from_json(value: &Value) -> Tracks {
    let mut tracks = Tracks::new();
    for item in value.as_array().map(Vec::as_slice).unwrap_or_default() {
        let pid = item
            .get("pid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());
        let start = item.get("start_unix").and_then(Value::as_i64);
        let cpu = item.get("cpu_secs").and_then(Value::as_f64);
        let idle = item.get("idle_since_unix").and_then(Value::as_i64);
        if let (Some(pid), Some(start_unix), Some(cpu_secs), Some(idle_since_unix)) =
            (pid, start, cpu, idle)
        {
            tracks.insert(
                pid,
                Track {
                    pid,
                    start_unix,
                    cpu_secs,
                    idle_since_unix,
                },
            );
        }
    }
    tracks
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO_HINTS: Hints = Hints {
        branches: std::collections::BTreeMap::new(),
        queue: std::collections::BTreeMap::new(),
    };

    fn row(pid: u32, age: u64, cpu: f64) -> ProcessRow {
        ProcessRow {
            pid,
            parent: 1,
            name: String::from("bash"),
            command: String::from("bash -c cargo test C:/dev/workgraph-wt-5891"),
            age_secs: age,
            cpu_secs: cpu,
        }
    }

    #[test]
    fn idle_time_accumulates_until_cpu_moves() {
        let roots = [String::from("C:/dev")];
        let mut tracks = Tracks::new();
        let first = observe(
            &mut tracks,
            &[row(7, 100, 5.0)],
            &roots,
            99,
            1_000,
            &NO_HINTS,
        );
        assert_eq!(first[0].idle_secs, 0);
        assert_eq!(first[0].cpu_delta_secs, 0.0);
        let still = observe(
            &mut tracks,
            &[row(7, 400, 5.0)],
            &roots,
            99,
            1_300,
            &NO_HINTS,
        );
        assert_eq!(still[0].idle_secs, 300);
        let busy = observe(
            &mut tracks,
            &[row(7, 430, 6.5)],
            &roots,
            99,
            1_330,
            &NO_HINTS,
        );
        assert_eq!(busy[0].idle_secs, 0);
        assert!((busy[0].cpu_delta_secs - 1.5).abs() < 1e-9);
        assert_eq!(busy[0].task.as_deref(), Some("WG-5891"));
    }

    #[test]
    fn a_reused_pid_starts_over() {
        let roots = [String::from("C:/dev")];
        let mut tracks = Tracks::new();
        observe(
            &mut tracks,
            &[row(7, 100, 5.0)],
            &roots,
            99,
            1_000,
            &NO_HINTS,
        );
        let reused = observe(
            &mut tracks,
            &[row(7, 10, 0.5)],
            &roots,
            99,
            2_000,
            &NO_HINTS,
        );
        assert_eq!(reused[0].idle_secs, 0);
        assert_eq!(reused[0].cpu_delta_secs, 0.0);
    }

    #[test]
    fn gone_processes_are_dropped_and_tracks_round_trip() {
        let roots = [String::from("C:/dev")];
        let mut tracks = Tracks::new();
        observe(
            &mut tracks,
            &[row(7, 100, 5.0), row(8, 100, 1.0)],
            &roots,
            99,
            1_000,
            &NO_HINTS,
        );
        observe(
            &mut tracks,
            &[row(8, 200, 1.0)],
            &roots,
            99,
            1_100,
            &NO_HINTS,
        );
        assert_eq!(tracks.keys().copied().collect::<Vec<_>>(), vec![8]);
        let back = tracks_from_json(&tracks_to_json(&tracks));
        assert_eq!(back, tracks);
    }
}
