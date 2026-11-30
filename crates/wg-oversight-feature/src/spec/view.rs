//! The report: one JSON document, and the text rendering of that same document. Pure.

use serde_json::{Value, json};

use super::problems::{Disk, Problem, Thresholds};
use super::track::Observed;

/// Everything one sample saw, ready to render.
pub struct Report<'a> {
    pub now: i64,
    pub roots: &'a [String],
    pub thresholds: &'a Thresholds,
    pub observed: &'a [Observed],
    pub gpu: Value,
    pub disks: &'a [Disk],
    pub problems: &'a [Problem],
}

/// The report as the JSON document every front end serves.
/// `text` with every control character written as an escape, so a command line holding a newline,
/// tab or NUL is shown on one line with no raw control bytes in the terminal.
#[must_use]
pub fn escape_controls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[must_use]
pub fn document(report: &Report<'_>) -> Value {
    let processes: Vec<Value> = report
        .observed
        .iter()
        .map(|item| {
            json!({
                "pid": item.row.pid,
                "parent": item.row.parent,
                "name": item.row.name,
                "command": item.row.command,
                "age_secs": item.row.age_secs,
                "cpu_secs": round(item.row.cpu_secs),
                "cpu_delta_secs": round(item.cpu_delta_secs),
                "idle_secs": item.idle_secs,
                "worktree": item.worktree,
                "task": item.task,
            })
        })
        .collect();
    let disks: Vec<Value> = report
        .disks
        .iter()
        .map(|disk| {
            json!({
                "drive": disk.drive,
                "total_gb": round(disk.total_gb),
                "free_gb": round(disk.free_gb),
            })
        })
        .collect();
    json!({
        "generated_at_unix": report.now,
        "roots": report.roots,
        "thresholds": {
            "idle_min": report.thresholds.idle_min,
            "queue_min": report.thresholds.queue_min,
            "log_idle_min": report.thresholds.log_idle_min,
            "tree_idle_min": report.thresholds.tree_idle_min,
            "min_free_gb": report.thresholds.min_free_gb,
        },
        "processes": processes,
        "gpu_lock": report.gpu,
        "disks": disks,
        "problems": report.problems.iter().map(Problem::to_json).collect::<Vec<_>>(),
    })
}

/// Rounds to one hundredth, for readable numbers.
fn round(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn text_of(value: &Value) -> String {
    match value {
        Value::Null => String::from("-"),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Human text for the document: the process table, the GPU lock, the disks and the problems.
#[must_use]
pub fn text(document: &Value) -> String {
    let mut out = String::new();
    let processes = document["processes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    out.push_str(&format!("agent processes: {}\n", processes.len()));
    out.push_str("PID      AGE      CPU_S    DELTA_S  IDLE     TASK        COMMAND\n");
    for item in processes {
        let command: String = escape_controls(&text_of(&item["command"]))
            .chars()
            .take(80)
            .collect();
        out.push_str(&format!(
            "{:<8} {:<8} {:<8} {:<8} {:<8} {:<11} {}\n",
            text_of(&item["pid"]),
            format_secs(item["age_secs"].as_i64().unwrap_or(0)),
            text_of(&item["cpu_secs"]),
            text_of(&item["cpu_delta_secs"]),
            format_secs(item["idle_secs"].as_i64().unwrap_or(0)),
            text_of(&item["task"]),
            command,
        ));
    }
    let entries = document["gpu_lock"]["entries"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    out.push_str(&format!("gpu lock queue: {} entries\n", entries.len()));
    for entry in entries {
        out.push_str(&format!(
            "  pid {} {} alive={} waited={} log_idle={} {}\n",
            text_of(&entry["pid"]),
            text_of(&entry["state"]),
            text_of(&entry["alive"]),
            format_secs(entry["waited_secs"].as_i64().unwrap_or(0)),
            format_secs(entry["log_idle_secs"].as_i64().unwrap_or(0)),
            text_of(&entry["run"]),
        ));
    }
    for disk in document["disks"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        out.push_str(&format!(
            "disk {}: {} GB free of {} GB\n",
            text_of(&disk["drive"]),
            text_of(&disk["free_gb"]),
            text_of(&disk["total_gb"]),
        ));
    }
    let problems = document["problems"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if problems.is_empty() {
        out.push_str("problems: none\n");
    } else {
        out.push_str(&format!("problems: {}\n", problems.len()));
        for problem in problems {
            out.push_str(&format!(
                "  [{}] {}\n",
                text_of(&problem["kind"]),
                text_of(&problem["message"])
            ));
        }
    }
    out
}

/// One problem as a single line, for `--watch`.
#[must_use]
pub fn watch_line(problem: &Problem, now: i64) -> String {
    format!("{now} [{}] {}", problem.kind, problem.message)
}

/// `90` becomes `1m30s`, `5400` becomes `1h30m`.
#[must_use]
pub fn format_secs(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m{:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h{:02}m", secs / 3_600, (secs % 3_600) / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_short_and_readable() {
        assert_eq!(format_secs(45), "45s");
        assert_eq!(format_secs(90), "1m30s");
        assert_eq!(format_secs(5_400), "1h30m");
    }

    #[test]
    fn ps_numbers_are_plain_json_numbers() {
        use crate::spec::process::ProcessRow;
        let observed = [Observed {
            row: ProcessRow {
                pid: 16620,
                parent: 4,
                name: "node.exe".into(),
                command: "node worker.js".into(),
                age_secs: 90,
                cpu_secs: 2.25,
            },
            worktree: None,
            task: None,
            cpu_delta_secs: 0.5,
            idle_secs: 0,
        }];
        let thresholds = Thresholds {
            idle_min: 15,
            queue_min: 30,
            log_idle_min: 15,
            tree_idle_min: 15,
            min_free_gb: 10.0,
            sat_pct: 90.0,
            sat_min: 5,
            hog_min: 60,
        };
        let report = Report {
            now: 1_700_000_000,
            roots: &[],
            thresholds: &thresholds,
            observed: &observed,
            gpu: Value::Null,
            disks: &[],
            problems: &[],
        };
        let text = wg_json::http_json(&wg_json::to_value(&document(&report))).unwrap();
        assert!(text.contains(r#""pid":16620"#), "{text}");
        assert!(text.contains(r#""age_secs":90"#), "{text}");
        assert!(!text.contains("serde_json"), "{text}");
    }
}
