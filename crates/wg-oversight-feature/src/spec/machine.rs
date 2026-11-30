//! Machine-wide CPU: whether the whole machine stays saturated, and the processes that keep a core
//! busy with no task and no agent above them (busy loops, orphans). Pure: the caller supplies the
//! clock, the core count and the previous sample, and keeps the new sample.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use super::problems::{Problem, Thresholds, brief};
use super::process::{
    ProcessRow, is_agent_shell, is_known_system_service, is_workgraph_infrastructure,
};

/// A process busy at this share of one core, or more, is a hog candidate.
pub const HOG_CORE_PCT: f64 = 50.0;

/// How many of the top consumers a saturation problem names.
const TOP_CONSUMERS: usize = 5;

/// A pid reused by another process has a different start time; more than this apart is a new
/// process.
const START_TOLERANCE_SECS: i64 = 5;

/// The processes at one sample, and the machine's saturation streak. Kept between samples.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Machine {
    /// When the sample was taken, as seconds since the epoch.
    pub at_unix: i64,
    /// When the current run of saturated samples began, if the machine is saturated now.
    pub saturated_since_unix: Option<i64>,
    /// Every process at the sample: pid to (start, CPU seconds so far).
    pub procs: BTreeMap<u32, (i64, f64)>,
    /// Processes busy at a core or more at the sample, as pid to (start, since). `since` is when
    /// their current run of busy samples began, so a hog must stay busy for `hog_min` minutes.
    pub hot: BTreeMap<u32, (i64, i64)>,
}

impl Machine {
    /// The sample as the JSON the watch keeps between runs.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "at": self.at_unix,
            "saturated_since": self.saturated_since_unix,
            "procs": self.procs.iter().map(|(pid, (start, cpu))| {
                json!({ "pid": pid, "start": start, "cpu": cpu })
            }).collect::<Vec<_>>(),
            "hot": self.hot.iter().map(|(pid, (start, since))| {
                json!({ "pid": pid, "start": start, "since": since })
            }).collect::<Vec<_>>(),
        })
    }

    /// The sample read back from [`Machine::to_json`]. `None` when the document is not one.
    #[must_use]
    pub fn from_json(value: &Value) -> Option<Machine> {
        let procs = value
            .get("procs")?
            .as_array()?
            .iter()
            .filter_map(|item| {
                let pid = u32::try_from(item.get("pid")?.as_u64()?).ok()?;
                Some((
                    pid,
                    (item.get("start")?.as_i64()?, item.get("cpu")?.as_f64()?),
                ))
            })
            .collect();
        // A sample written before the hog streaks existed has none.
        let hot = value
            .get("hot")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let pid = u32::try_from(item.get("pid")?.as_u64()?).ok()?;
                        Some((
                            pid,
                            (item.get("start")?.as_i64()?, item.get("since")?.as_i64()?),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Machine {
            at_unix: value.get("at")?.as_i64()?,
            saturated_since_unix: value.get("saturated_since").and_then(Value::as_i64),
            procs,
            hot,
        })
    }
}

/// The problems of one sample, and the sample to keep for the next.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub problems: Vec<Problem>,
    pub next: Machine,
}

/// Whether a command line is a busy loop with nothing in it: `while(true)`, `for(;;)` and the
/// like, with the whitespace removed first.
#[must_use]
pub fn is_bare_busy_loop(command: &str) -> bool {
    let squeezed: String = command
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    [
        "while($true)",
        "while(true)",
        "for(;;)",
        "whiletrue;do",
        "while:;do",
    ]
    .iter()
    .any(|pattern| squeezed.contains(pattern))
}

/// The CPU seconds a process used since the previous sample. A process that was not there
/// before counts all its CPU when it started after the previous sample, and none otherwise.
fn row_delta(row: &ProcessRow, now: i64, previous: &Machine) -> f64 {
    let start = now - i64::try_from(row.age_secs).unwrap_or(i64::MAX);
    match previous.procs.get(&row.pid) {
        Some((prev_start, prev_cpu)) if (prev_start - start).abs() <= START_TOLERANCE_SECS => {
            (row.cpu_secs - prev_cpu).max(0.0)
        }
        _ if start >= previous.at_unix => row.cpu_secs,
        _ => 0.0,
    }
}

/// The machine's CPU and the processes busy with no owner, judged against `previous`. `agent` is
/// the pids of the agent processes (their trees included) and `tasked` the pids a task owns. A busy
/// bare loop is a hog; a busy process outside the agent scope is never one, only a top consumer
/// when the machine is saturated. The idle process (pid 0) is not
/// work and is left out of every sum. With no `previous` sample, nothing is judged yet.
#[must_use]
pub fn machine_problems(
    rows: &[ProcessRow],
    agent: &BTreeSet<u32>,
    tasked: &BTreeSet<u32>,
    previous: Option<&Machine>,
    now: i64,
    cpus: u32,
    thresholds: &Thresholds,
) -> Outcome {
    let rows: Vec<&ProcessRow> = rows.iter().filter(|row| row.pid != 0).collect();
    let mut next = Machine {
        at_unix: now,
        saturated_since_unix: None,
        procs: rows
            .iter()
            .map(|row| {
                let start = now - i64::try_from(row.age_secs).unwrap_or(i64::MAX);
                (row.pid, (start, row.cpu_secs))
            })
            .collect(),
        hot: BTreeMap::new(),
    };
    let Some(previous) = previous else {
        return Outcome {
            problems: Vec::new(),
            next,
        };
    };
    let elapsed = now - previous.at_unix;
    if elapsed <= 0 || cpus == 0 {
        return Outcome {
            problems: Vec::new(),
            next,
        };
    }
    let dt = i64_to_f64(elapsed);
    let deltas: Vec<(&ProcessRow, f64)> = rows
        .iter()
        .map(|row| (*row, row_delta(row, now, previous)))
        .collect();
    // Windows system services (antivirus, the search indexer, children of services.exe) are never
    // agent processes. They are not hogs, but they stay visible as top consumers, marked as system.
    let names: BTreeMap<u32, String> = rows
        .iter()
        .map(|row| (row.pid, row.name.to_ascii_lowercase()))
        .collect();
    // Workgraph's own serve and mcp processes are infrastructure: never hogs, shown as top consumers.
    let system: BTreeSet<u32> = rows
        .iter()
        .filter(|row| {
            is_known_system_service(&row.name)
                || is_workgraph_infrastructure(&row.name, &row.command)
                || names.get(&row.parent).map(String::as_str) == Some("services.exe")
        })
        .map(|row| row.pid)
        .collect();
    // A process started, directly or not, from an agent shell is agent work, whatever its command
    // line says about worktrees (a relative path names none).
    let by_pid: BTreeMap<u32, &ProcessRow> = rows.iter().map(|row| (row.pid, *row)).collect();
    let agent_owned: BTreeSet<u32> = rows
        .iter()
        .filter(|row| descends_from_agent(row, &by_pid))
        .map(|row| row.pid)
        .collect();
    let busy_total: f64 = deltas.iter().map(|(_, delta)| delta).sum();
    let machine_pct = busy_total / (dt * f64::from(cpus)) * 100.0;

    let mut problems = Vec::new();
    if machine_pct >= thresholds.sat_pct {
        next.saturated_since_unix = Some(previous.saturated_since_unix.unwrap_or(previous.at_unix));
    }
    if let Some(since) = next.saturated_since_unix {
        let streak = now - since;
        if streak >= i64::try_from(thresholds.sat_min * 60).unwrap_or(i64::MAX) {
            let mut top: Vec<(&ProcessRow, f64)> = deltas
                .iter()
                .filter(|(_, delta)| *delta > 0.0)
                .map(|(row, delta)| (*row, *delta))
                .collect();
            top.sort_by(|a, b| b.1.total_cmp(&a.1));
            let consumers: Vec<String> = top
                .iter()
                .take(TOP_CONSUMERS)
                .map(|(row, delta)| {
                    let in_scope = agent.contains(&row.pid)
                        || agent_owned.contains(&row.pid)
                        || tasked.contains(&row.pid);
                    let marker = if system.contains(&row.pid) {
                        " [system]"
                    } else if !in_scope {
                        " [outside scope]"
                    } else {
                        ""
                    };
                    format!(
                        "{} ({}){marker} {:.0}%",
                        row.name,
                        row.pid,
                        delta / dt * 100.0
                    )
                })
                .collect();
            problems.push(Problem {
                key: String::from("cpu-saturated"),
                kind: "cpu-saturated",
                pid: None,
                message: format!(
                    "machine CPU at or above {:.0}% for {} min; top consumers: {}",
                    thresholds.sat_pct,
                    streak / 60,
                    consumers.join("; ")
                ),
            });
        }
    }

    // A busy process keeps a streak from the start of its run of busy samples. The streak carries
    // over while the process stays busy and the pid keeps its start time; a single busy sample
    // starts a new streak and cannot be flagged on its own.
    let mut hot_since: BTreeMap<u32, i64> = BTreeMap::new();
    for (row, delta) in &deltas {
        let pct = delta / dt * 100.0;
        if pct < HOG_CORE_PCT || system.contains(&row.pid) {
            continue;
        }
        let start = now - i64::try_from(row.age_secs).unwrap_or(i64::MAX);
        let since = match previous.hot.get(&row.pid) {
            Some(&(prev_start, prev_since))
                if (prev_start - start).abs() <= START_TOLERANCE_SECS =>
            {
                prev_since
            }
            _ => previous.at_unix,
        };
        next.hot.insert(row.pid, (start, since));
        hot_since.insert(row.pid, since);
    }
    let hog_secs = i64::try_from(thresholds.hog_min * 60).unwrap_or(i64::MAX);

    let mut groups: BTreeMap<String, Vec<(u32, f64)>> = BTreeMap::new();
    for (row, delta) in &deltas {
        let pct = delta / dt * 100.0;
        let Some(&since) = hot_since.get(&row.pid) else {
            continue;
        };
        if now - since < hog_secs {
            continue;
        }
        // A hog is a bare busy loop, wherever it runs. Any other busy process with no task and no
        // agent above it is the user's own software (a browser, a game) and is never a hog: it is
        // outside the agent scope, so it can only appear among `cpu-saturated`'s top consumers.
        if is_bare_busy_loop(&row.command) {
            let command = row.command.split_whitespace().collect::<Vec<_>>().join(" ");
            groups.entry(command).or_default().push((row.pid, pct));
        }
    }
    for (command, members) in groups {
        let count = members.len();
        let average = members.iter().map(|(_, pct)| pct).sum::<f64>() / usize_to_f64(count);
        let pids: Vec<String> = members
            .iter()
            .take(TOP_CONSUMERS)
            .map(|(pid, _)| pid.to_string())
            .collect();
        problems.push(Problem {
            key: format!("cpu-hog:{command}"),
            kind: "cpu-hog",
            pid: members.first().map(|(pid, _)| *pid),
            message: format!(
                "{count} process(es) busy at {average:.0}% of a core each, owned by no task or agent (pids {}) ({})",
                pids.join(", "),
                brief(&command)
            ),
        });
    }
    Outcome { problems, next }
}

/// Whether the row, or any ancestor of it, is an agent shell or the Claude Code process. The walk
/// stops at a root, at a repeated pid, or after one step per process.
fn descends_from_agent(row: &ProcessRow, by_pid: &BTreeMap<u32, &ProcessRow>) -> bool {
    let mut current = Some(row);
    for _ in 0..=by_pid.len() {
        let Some(process) = current else {
            return false;
        };
        if is_agent_shell(&process.name, &process.command) {
            return true;
        }
        current = by_pid
            .get(&process.parent)
            .copied()
            .filter(|parent| parent.pid != process.pid);
    }
    false
}

#[allow(clippy::cast_precision_loss)]
fn i64_to_f64(value: i64) -> f64 {
    value as f64
}

#[allow(clippy::cast_precision_loss)]
fn usize_to_f64(value: usize) -> f64 {
    value as f64
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// A process that started long before the samples and has used `cpu` seconds so far.
    fn row(pid: u32, name: &str, command: &str, cpu: f64) -> ProcessRow {
        ProcessRow {
            pid,
            parent: 1,
            name: name.to_owned(),
            command: command.to_owned(),
            age_secs: 10_000,
            cpu_secs: cpu,
        }
    }

    fn none() -> BTreeSet<u32> {
        BTreeSet::new()
    }

    /// Two samples ten minutes apart. The first returns no problems; the second judges the gap.
    fn second_sample(
        first: &[ProcessRow],
        second: &[ProcessRow],
        agent: &BTreeSet<u32>,
        tasked: &BTreeSet<u32>,
        cpus: u32,
    ) -> Outcome {
        let first_outcome = machine_problems(first, agent, tasked, None, 0, cpus, &thresholds());
        assert!(first_outcome.problems.is_empty());
        // The processes are the same ones ten minutes older.
        let aged: Vec<ProcessRow> = second
            .iter()
            .map(|r| ProcessRow {
                age_secs: r.age_secs + 600,
                ..r.clone()
            })
            .collect();
        machine_problems(
            &aged,
            agent,
            tasked,
            Some(&first_outcome.next),
            600,
            cpus,
            &thresholds(),
        )
    }

    #[test]
    fn a_saturated_machine_is_flagged_once_the_streak_is_long_enough() {
        // Two cores. Each of two processes uses all of the ten minutes: 100% of the machine.
        let first = [
            row(20, "a.exe", "a.exe", 0.0),
            row(21, "b.exe", "b.exe", 0.0),
        ];
        let second = [
            row(20, "a.exe", "a.exe", 600.0),
            row(21, "b.exe", "b.exe", 600.0),
        ];
        let outcome = second_sample(&first, &second, &none(), &none(), 2);
        let saturated: Vec<&Problem> = outcome
            .problems
            .iter()
            .filter(|p| p.kind == "cpu-saturated")
            .collect();
        assert_eq!(saturated.len(), 1);
        assert!(
            saturated[0].message.contains("a.exe (20)"),
            "{}",
            saturated[0].message
        );
        assert_eq!(outcome.next.saturated_since_unix, Some(0));
    }

    #[test]
    fn a_short_or_unsaturated_run_is_not_flagged() {
        // Only 25% of the machine: the saturation rule stays quiet.
        let first = [row(20, "a.exe", "a.exe", 0.0)];
        let second = [row(20, "a.exe", "a.exe", 300.0)];
        let outcome = second_sample(&first, &second, &none(), &none(), 2);
        assert!(outcome.problems.iter().all(|p| p.kind != "cpu-saturated"));
        assert_eq!(outcome.next.saturated_since_unix, None);

        // One core, saturated from 300 s to 500 s: a 200 s streak, under sat_min minutes.
        let at_300 = machine_problems(&first, &none(), &none(), None, 300, 1, &thresholds()).next;
        let mut busy = row(20, "a.exe", "a.exe", 200.0);
        busy.age_secs = 10_200;
        let short = machine_problems(
            &[busy],
            &none(),
            &none(),
            Some(&at_300),
            500,
            1,
            &thresholds(),
        );
        assert!(short.problems.iter().all(|p| p.kind != "cpu-saturated"));
        assert_eq!(short.next.saturated_since_unix, Some(300));
    }

    #[test]
    fn the_idle_process_is_not_counted_as_work() {
        // Windows' idle process accrues CPU time while the machine is idle; it must not saturate it.
        let first = [
            row(0, "System Idle Process", "", 0.0),
            row(20, "a.exe", "a.exe", 0.0),
        ];
        let second = [
            row(0, "System Idle Process", "", 100_000.0),
            row(20, "a.exe", "a.exe", 10.0),
        ];
        let outcome = second_sample(&first, &second, &none(), &none(), 2);
        assert!(outcome.problems.is_empty(), "{:?}", outcome.problems);
    }

    #[test]
    fn identical_orphaned_busy_loops_are_one_hog_problem() {
        let command = "pwsh.exe -Command while($true){}";
        let first = [
            row(30, "pwsh.exe", command, 0.0),
            row(31, "pwsh.exe", command, 0.0),
            row(32, "pwsh.exe", command, 0.0),
        ];
        let second = [
            row(30, "pwsh.exe", command, 600.0),
            row(31, "pwsh.exe", command, 600.0),
            row(32, "pwsh.exe", command, 600.0),
        ];
        let outcome = second_sample(&first, &second, &none(), &none(), 8);
        let hogs: Vec<&Problem> = outcome
            .problems
            .iter()
            .filter(|p| p.kind == "cpu-hog")
            .collect();
        assert_eq!(hogs.len(), 1, "{:?}", outcome.problems);
        assert!(
            hogs[0].message.starts_with("3 process(es)"),
            "{}",
            hogs[0].message
        );
    }

    #[test]
    fn a_busy_user_application_outside_the_agent_scope_is_never_a_hog() {
        // Firefox's content process at a core for ten minutes, no task and no agent above it.
        let command = r"C:\Program Files\Mozilla Firefox\firefox.exe -contentproc -childID 3";
        let first = [row(50, "firefox.exe", command, 0.0)];
        let second = [row(50, "firefox.exe", command, 600.0)];
        let outcome = second_sample(&first, &second, &none(), &none(), 8);
        assert!(
            outcome.problems.iter().all(|p| p.kind != "cpu-hog"),
            "{:?}",
            outcome.problems
        );
    }

    #[test]
    fn a_bare_busy_loop_is_a_hog_even_outside_the_roots() {
        let command = "powershell.exe -Command while(true){ }";
        let first = [row(60, "powershell.exe", command, 0.0)];
        let second = [row(60, "powershell.exe", command, 600.0)];
        let outcome = second_sample(&first, &second, &none(), &none(), 8);
        let hogs: Vec<&Problem> = outcome
            .problems
            .iter()
            .filter(|p| p.kind == "cpu-hog")
            .collect();
        assert_eq!(hogs.len(), 1, "{:?}", outcome.problems);
    }

    #[test]
    fn saturation_top_consumers_name_out_of_scope_processes_as_such() {
        // Two cores, both busy: a user's browser and an agent-owned build.
        let first = [
            row(
                70,
                "firefox.exe",
                r"C:\Program Files\Mozilla Firefox\firefox.exe",
                0.0,
            ),
            row(71, "cargo.exe", "cargo test", 0.0),
        ];
        let second = [
            row(
                70,
                "firefox.exe",
                r"C:\Program Files\Mozilla Firefox\firefox.exe",
                600.0,
            ),
            row(71, "cargo.exe", "cargo test", 600.0),
        ];
        let agent = BTreeSet::from([71]);
        let outcome = second_sample(&first, &second, &agent, &none(), 2);
        let saturated = outcome
            .problems
            .iter()
            .find(|p| p.kind == "cpu-saturated")
            .expect("saturation flagged");
        assert!(
            saturated
                .message
                .contains("firefox.exe (70) [outside scope]"),
            "{}",
            saturated.message
        );
        assert!(
            saturated.message.contains("cargo.exe (71) 100%")
                && !saturated.message.contains("cargo.exe (71) [outside scope]"),
            "{}",
            saturated.message
        );
    }

    #[test]
    fn a_busy_process_owned_by_a_task_or_an_agent_is_not_a_hog() {
        let first = [
            row(40, "cargo.exe", "cargo test", 0.0),
            row(41, "rustc.exe", "rustc x", 0.0),
        ];
        let second = [
            row(40, "cargo.exe", "cargo test", 600.0),
            row(41, "rustc.exe", "rustc x", 600.0),
        ];
        let agent = BTreeSet::from([40]);
        let tasked = BTreeSet::from([41]);
        let outcome = second_sample(&first, &second, &agent, &tasked, 8);
        assert!(
            outcome.problems.iter().all(|p| p.kind != "cpu-hog"),
            "{:?}",
            outcome.problems
        );
    }

    #[test]
    fn a_system_service_busy_at_a_core_is_not_a_hog_but_a_top_consumer() {
        // Defender runs under services.exe with no readable command line; the indexer is named
        // directly. Both keep a core busy, and neither is an agent process.
        let services = row(5, "services.exe", "services.exe", 0.0);
        let defender = ProcessRow {
            parent: 5,
            command: String::new(),
            ..row(50, "MsMpEng.exe", "", 0.0)
        };
        let indexer = row(51, "SearchIndexer.exe", "SearchIndexer.exe /Embedding", 0.0);
        let first = [services.clone(), defender.clone(), indexer.clone()];
        let second = [
            services,
            ProcessRow {
                cpu_secs: 342.0,
                ..defender
            },
            ProcessRow {
                cpu_secs: 300.0,
                ..indexer
            },
        ];
        let outcome = second_sample(&first, &second, &none(), &none(), 1);
        assert!(
            outcome.problems.iter().all(|p| p.kind != "cpu-hog"),
            "{:?}",
            outcome.problems
        );
        // One core, about 100% of the machine for the ten minutes: the saturation problem names
        // them, marked as system.
        let saturated = outcome
            .problems
            .iter()
            .find(|p| p.kind == "cpu-saturated")
            .expect("the machine is saturated");
        assert!(
            saturated.message.contains("MsMpEng.exe (50) [system]"),
            "{}",
            saturated.message
        );
        assert!(
            saturated
                .message
                .contains("SearchIndexer.exe (51) [system]"),
            "{}",
            saturated.message
        );
    }

    #[test]
    fn a_process_under_an_agent_shell_is_not_an_orphan_hog() {
        // The gate probe from the Claude Code shell: its command line is relative, so no worktree
        // names it, but its parent is the agent's bash.
        let shell = row(
            100,
            "bash.exe",
            "bash.exe -c \"source /c/Users/Brice/.claude/shell-snapshots/snapshot-bash-1.sh\"",
            0.0,
        );
        let probe = |cpu: f64| ProcessRow {
            parent: 100,
            ..row(
                27008,
                "python.exe",
                "C:\\python\\python.exe -I tools/nemora_kernels/gate.py probe out/stack/k1/pa",
                cpu,
            )
        };
        let first = [shell.clone(), probe(0.0)];
        let second = [shell.clone(), probe(342.0)];
        let outcome = second_sample(&first, &second, &none(), &none(), 8);
        assert!(
            outcome.problems.iter().all(|p| p.kind != "cpu-hog"),
            "{:?}",
            outcome.problems
        );

        // The same busy process with no agent above it and no root in its command line is outside
        // the agent scope: it is the user's own software, never a hog.
        let orphan_first = [row(
            27008,
            "python.exe",
            "C:\\python\\python.exe -I gate.py",
            0.0,
        )];
        let orphan_second = [row(
            27008,
            "python.exe",
            "C:\\python\\python.exe -I gate.py",
            342.0,
        )];
        let orphan = second_sample(&orphan_first, &orphan_second, &none(), &none(), 8);
        assert!(
            orphan.problems.iter().all(|p| p.kind != "cpu-hog"),
            "{:?}",
            orphan.problems
        );
    }

    #[test]
    fn a_hog_must_stay_busy_for_hog_min_minutes_not_one_sample() {
        // One core, sampled every minute, a bare busy loop at 100% of a core. The pid keeps the
        // same start time (0) across samples, so its streak carries over.
        let busy = |now: i64, cpu: f64| {
            vec![ProcessRow {
                pid: 60,
                parent: 1,
                name: String::from("pwsh.exe"),
                command: String::from("pwsh.exe -Command while($true){}"),
                age_secs: u64::try_from(now).unwrap_or(0),
                cpu_secs: cpu,
            }]
        };
        let th = thresholds();
        let mut previous = machine_problems(&busy(0, 0.0), &none(), &none(), None, 0, 1, &th).next;
        // Minutes 1 to 2: still under the 3-minute window, so no hog yet.
        for minute in 1..=2_i64 {
            let now = minute * 60;
            let outcome = machine_problems(
                &busy(now, f64::from(u32::try_from(now).unwrap_or(0))),
                &none(),
                &none(),
                Some(&previous),
                now,
                1,
                &th,
            );
            assert!(
                outcome.problems.iter().all(|p| p.kind != "cpu-hog"),
                "minute {minute}: {:?}",
                outcome.problems
            );
            previous = outcome.next;
        }
        // Minute 3: the streak reaches hog_min, so the hog is flagged.
        let outcome = machine_problems(
            &busy(180, 180.0),
            &none(),
            &none(),
            Some(&previous),
            180,
            1,
            &th,
        );
        assert!(
            outcome.problems.iter().any(|p| p.kind == "cpu-hog"),
            "{:?}",
            outcome.problems
        );
    }

    #[test]
    fn a_single_busy_sample_is_not_a_hog_and_resets_the_streak() {
        let quiet = |now: i64, cpu: f64| {
            vec![ProcessRow {
                pid: 61,
                parent: 1,
                name: String::from("pwsh.exe"),
                command: String::from("pwsh.exe -Command while($true){}"),
                age_secs: u64::try_from(now).unwrap_or(0),
                cpu_secs: cpu,
            }]
        };
        let th = thresholds();
        // Busy in the first minute only; then idle for three minutes.
        let mut previous = machine_problems(&quiet(0, 0.0), &none(), &none(), None, 0, 1, &th).next;
        // The busy minute: 60 CPU seconds in 60 s on one core, so the process is hot once.
        let outcome = machine_problems(
            &quiet(60, 60.0),
            &none(),
            &none(),
            Some(&previous),
            60,
            1,
            &th,
        );
        assert!(outcome.problems.iter().all(|p| p.kind != "cpu-hog"));
        assert!(outcome.next.hot.contains_key(&61));
        previous = outcome.next;
        // The CPU total stays at 60 s from here on, so each later minute is idle and the streak
        // is dropped instead of carried over.
        for now in [120_i64, 180, 240] {
            let outcome = machine_problems(
                &quiet(now, 60.0),
                &none(),
                &none(),
                Some(&previous),
                now,
                1,
                &th,
            );
            assert!(
                outcome.problems.iter().all(|p| p.kind != "cpu-hog"),
                "{:?}",
                outcome.problems
            );
            previous = outcome.next;
        }
        assert!(previous.hot.is_empty(), "an idle process keeps no streak");
    }

    #[test]
    fn workgraph_serve_and_mcp_are_never_hogs_but_stay_top_consumers() {
        let serve =
            "C:\\Users\\Brice\\.local\\bin\\workgraph.exe serve --host 127.0.0.1 --port 8765";
        let mcp = "C:\\Users\\Brice\\.local\\bin\\workgraph.exe mcp --agent-name claude-code";
        let first = [
            row(70, "workgraph.exe", serve, 0.0),
            row(71, "workgraph.exe", mcp, 0.0),
        ];
        let second = [
            row(70, "workgraph.exe", serve, 600.0),
            row(71, "workgraph.exe", mcp, 600.0),
        ];
        let outcome = second_sample(&first, &second, &none(), &none(), 2);
        assert!(
            outcome.problems.iter().all(|p| p.kind != "cpu-hog"),
            "{:?}",
            outcome.problems
        );
        let saturated = outcome
            .problems
            .iter()
            .find(|p| p.kind == "cpu-saturated")
            .expect("both processes keep the machine busy");
        assert!(
            saturated.message.contains("workgraph.exe (70) [system]"),
            "{}",
            saturated.message
        );
    }

    #[test]
    fn a_workgraph_command_other_than_serve_or_mcp_is_not_infrastructure() {
        assert!(is_workgraph_infrastructure(
            "workgraph.exe",
            "workgraph.exe serve --port 8765"
        ));
        assert!(!is_workgraph_infrastructure(
            "workgraph.exe",
            "workgraph.exe task show WG-1"
        ));
        assert!(!is_workgraph_infrastructure("pwsh.exe", "pwsh.exe serve"));
    }

    #[test]
    fn a_machine_sample_round_trips_through_json() {
        let first = [row(20, "a.exe", "a.exe", 5.0)];
        let outcome = machine_problems(&first, &none(), &none(), None, 100, 4, &thresholds());
        let back = Machine::from_json(&outcome.next.to_json());
        assert_eq!(back, Some(outcome.next));
    }
}
