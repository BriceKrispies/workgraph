//! The steps that read the machine: the process table, the drives, the GPU-lock queue and the
//! tracks saved between samples. [`crate::spec`] decides what the readings mean.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use wg_iface::cli::CliFailure;
use wg_procspec::{CaptureLimits, ProcessSpec};
use wg_types::WgError;

use crate::spec::gpu::{GpuEntry, parse_entry};
use std::collections::{BTreeMap, BTreeSet};

use crate::spec::machine::{Machine, machine_problems};
use crate::spec::problems::{Disk, Problem, disk_problems, gpu_problems, process_problems};
use crate::spec::process::{
    Hints, ProcessRow, branch_from_head, is_system_helper, task_of_paths, tasks_by_pid, worktree_of,
};
use crate::spec::track::{Observed, Tracks, observe, tracks_from_json, tracks_to_json};
use crate::spec::view::{Report, document};
use crate::spec::{Options, Thresholds};

/// The file, in the data directory, that keeps the CPU tracks between samples.
pub const TRACK_FILE: &str = "oversight-tracks.json";

/// Seconds since the epoch.
#[must_use]
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

/// The local UTC offset in seconds, used to read the GPU queue's local times. Zero when unknown.
#[must_use]
pub fn local_offset_secs() -> i64 {
    time::UtcOffset::current_local_offset().map_or(0, |offset| i64::from(offset.whole_seconds()))
}

fn run_text(argv: &[&str]) -> Result<String, WgError> {
    let spec = ProcessSpec::new(argv.iter().map(|part| (*part).to_owned()));
    let mut spec = spec;
    spec.timeout_ms = Some(60_000);
    let result = wg_proc::run_capture(
        &spec,
        CaptureLimits {
            max_stdout_bytes: 16 * 1024 * 1024,
            max_stderr_bytes: 64 * 1024,
        },
        None,
    )
    .map_err(|err| WgError::workgraph(format!("oversight could not run {}: {err}", argv[0])))?;
    if !result.ok() {
        return Err(WgError::workgraph(format!(
            "oversight: {} exited with {:?}",
            argv[0], result.exit_code
        )));
    }
    Ok(String::from_utf8_lossy(&result.stdout).into_owned())
}

/// Every process on the machine.
pub fn sample_processes() -> Result<Vec<ProcessRow>, WgError> {
    if cfg!(windows) {
        let script = "@(Get-CimInstance Win32_Process | ForEach-Object { [pscustomobject]@{ pid = [int64]$_.ProcessId; parent = [int64]$_.ParentProcessId; name = [string]$_.Name; command = [string]$_.CommandLine; age = $(if ($_.CreationDate) { [int64]([DateTime]::Now - $_.CreationDate).TotalSeconds } else { 0 }); cpu = ([double]$_.KernelModeTime + [double]$_.UserModeTime) / 1e7 } }) | ConvertTo-Json -Compress";
        let text = run_text(&[
            "powershell",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])?;
        parse_windows_rows(&text)
    } else {
        let text = run_text(&["ps", "-eo", "pid=,ppid=,etimes=,cputimes=,args="])?;
        Ok(parse_unix_rows(&text))
    }
}

/// The PowerShell JSON of [`sample_processes`]. A single process arrives as an object, not an
/// array; both are accepted.
pub fn parse_windows_rows(text: &str) -> Result<Vec<ProcessRow>, WgError> {
    let sanitized = escape_raw_controls_in_strings(text.trim());
    let value: Value = serde_json::from_str(&sanitized)
        .map_err(|err| WgError::workgraph(format!("oversight: process list is not JSON: {err}")))?;
    let items = match value {
        Value::Array(items) => items,
        other => vec![other],
    };
    Ok(items
        .iter()
        .filter_map(|item| {
            Some(ProcessRow {
                pid: u32::try_from(item.get("pid")?.as_i64()?).ok()?,
                parent: u32::try_from(item.get("parent")?.as_i64()?).unwrap_or(0),
                name: item.get("name")?.as_str().unwrap_or("").to_owned(),
                command: item
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                age_secs: u64::try_from(item.get("age")?.as_i64()?).unwrap_or(0),
                cpu_secs: item.get("cpu")?.as_f64()?,
            })
        })
        .collect())
}

/// Escapes raw control characters that sit inside JSON string literals. PowerShell's `ConvertTo-Json`
/// does not always escape them, and one command line with an embedded newline or NUL would make the
/// whole process list unparseable. Characters outside strings are left as they are.
#[must_use]
pub fn escape_raw_controls_in_strings(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in text.chars() {
        if !in_string {
            in_string = ch == '"';
            out.push(ch);
            continue;
        }
        if (ch as u32) < 0x20 {
            if escaped {
                // The backslash before this byte was meant as a literal backslash.
                out.push('\\');
                escaped = false;
            }
            match ch {
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c => out.push_str(&format!("\\u{:04x}", c as u32)),
            }
            continue;
        }
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            in_string = false;
        }
        out.push(ch);
    }
    out
}

/// The `ps -eo pid=,ppid=,etimes=,cputimes=,args=` lines.
#[must_use]
pub fn parse_unix_rows(text: &str) -> Vec<ProcessRow> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let parent = parts.next()?.parse().ok()?;
            let age_secs = parts.next()?.parse().ok()?;
            let cpu_secs: f64 = parts.next()?.parse().ok()?;
            let command: Vec<&str> = parts.collect();
            let command = command.join(" ");
            let name = command
                .split_whitespace()
                .next()
                .unwrap_or("")
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_owned();
            Some(ProcessRow {
                pid,
                parent,
                name,
                command,
                age_secs,
                cpu_secs,
            })
        })
        .collect()
}

/// The fixed drives and their space. Empty where the platform has no reading here.
pub fn sample_disks() -> Vec<Disk> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let script = "Get-PSDrive -PSProvider FileSystem | ForEach-Object { '{0}|{1}|{2}' -f $_.Name, ($_.Used + $_.Free), $_.Free }";
    let Ok(text) = run_text(&[
        "powershell",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ]) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let mut parts = line.trim().split('|');
            let drive = format!("{}:", parts.next()?);
            let total: f64 = parts.next()?.parse().ok()?;
            let free: f64 = parts.next()?.parse().ok()?;
            Some(Disk {
                drive,
                total_gb: total / 1e9,
                free_gb: free / 1e9,
            })
        })
        .collect()
}

/// The queue files in `dir`, parsed. `present` is false when the directory does not exist.
#[must_use]
pub fn read_gpu_queue(dir: &str, offset_secs: i64) -> (bool, Vec<GpuEntry>) {
    let path = Path::new(dir);
    let Ok(read) = std::fs::read_dir(path) else {
        return (false, Vec::new());
    };
    let mut entries: Vec<GpuEntry> = read
        .filter_map(Result::ok)
        .filter(|file| file.path().extension().is_some_and(|ext| ext == "txt"))
        .filter_map(|file| {
            let name = file.file_name().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(file.path()).ok()?;
            let mut entry = parse_entry(&name, &text, offset_secs)?;
            entry.log_mtime_unix = std::fs::metadata(&entry.log)
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_secs()).ok());
            Some(entry)
        })
        .collect();
    entries.sort_by(|a, b| a.file.cmp(&b.file));
    (true, entries)
}

/// One sample of the machine: what the flags are raised from, and the JSON document.
pub struct Sample {
    pub document: Value,
    pub problems: Vec<Problem>,
    pub observed: Vec<Observed>,
}

/// Takes one sample. The CPU tracks are read from and written to `tracks_path`, so the idle time
/// of a process is measured across calls.
pub fn sample(tracks_path: &Path, options: &Options, now: i64) -> Result<Sample, WgError> {
    let rows = sample_processes()?;
    let own_pid = std::process::id();
    let (present, entries) = read_gpu_queue(&options.gpu_queue, local_offset_secs());
    let hints = Hints {
        branches: branches_of(&rows, &options.roots),
        queue: queue_tasks(&entries, &options.roots),
    };
    let mut tracks = load_tracks(tracks_path);
    let observed = observe(&mut tracks, &rows, &options.roots, own_pid, now, &hints);
    save_tracks(tracks_path, &tracks);
    let machine_path = tracks_path.with_extension("machine.json");
    let agent: BTreeSet<u32> = observed.iter().map(|item| item.row.pid).collect();
    let tasked: BTreeSet<u32> = tasks_by_pid(&rows, &options.roots, &hints)
        .into_keys()
        .collect();
    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let machine = machine_problems(
        &rows,
        &agent,
        &tasked,
        load_machine(&machine_path).as_ref(),
        now,
        u32::try_from(cpus).unwrap_or(u32::MAX),
        &options.thresholds,
    );
    save_machine(&machine_path, &machine.next);
    let alive = |pid: u32| rows.iter().any(|row| row.pid == pid);
    let gpu = serde_json::json!({
        "queue_dir": options.gpu_queue,
        "present": present,
        "entries": entries.iter().map(|e| e.to_json(alive(e.pid), now)).collect::<Vec<_>>(),
    });
    // Console hosts and system helpers are noise unless `--all`. They still count toward a GPU
    // holder's process tree, so the stale check reads every observed process.
    let visible: Vec<Observed> = observed
        .iter()
        .filter(|item| options.show_all || !is_system_helper(&item.row.name))
        .cloned()
        .collect();
    let disks = sample_disks();
    let thresholds: &Thresholds = &options.thresholds;
    // A live GPU-lock waiter is queued on purpose; its process tree is not idle for that reason.
    let gpu_waiters: BTreeSet<u32> = entries
        .iter()
        .filter(|e| e.state == "waiting" && alive(e.pid))
        .map(|e| e.pid)
        .collect();
    let mut problems = process_problems(&visible, &observed, &gpu_waiters, thresholds);
    problems.extend(gpu_problems(&entries, &alive, &observed, now, thresholds));
    problems.extend(machine.problems);
    problems.extend(disk_problems(&disks, thresholds));
    let document = document(&Report {
        now,
        roots: &options.roots,
        thresholds,
        observed: &visible,
        gpu,
        disks: &disks,
        problems: &problems,
    });
    Ok(Sample {
        document,
        problems,
        observed: visible,
    })
}

/// The branch checked out in each worktree that the rows run in, read from its `.git` (a file
/// pointing at the git directory of a linked worktree, or a directory) and that directory's `HEAD`.
fn branches_of(rows: &[ProcessRow], roots: &[String]) -> BTreeMap<String, String> {
    let worktrees: BTreeSet<String> = rows
        .iter()
        .filter_map(|row| worktree_of(&row.command, roots))
        .collect();
    worktrees
        .into_iter()
        .filter_map(|worktree| {
            let branch = branch_of_worktree(Path::new(&worktree))?;
            Some((worktree, branch))
        })
        .collect()
}

/// The branch a worktree directory has checked out, or `None` when it is detached or unreadable.
#[must_use]
pub fn branch_of_worktree(dir: &Path) -> Option<String> {
    let dot_git = dir.join(".git");
    let head = if dot_git.is_dir() {
        dot_git.join("HEAD")
    } else {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let gitdir = text
            .lines()
            .find_map(|line| line.strip_prefix("gitdir:"))?
            .trim();
        let gitdir = if Path::new(gitdir).is_absolute() {
            PathBuf::from(gitdir)
        } else {
            dir.join(gitdir)
        };
        gitdir.join("HEAD")
    };
    std::fs::read_to_string(head)
        .ok()
        .and_then(|text| branch_from_head(&text))
}

/// The task of each GPU-lock entry's process, from its working directory or log.
fn queue_tasks(entries: &[GpuEntry], roots: &[String]) -> BTreeMap<u32, String> {
    entries
        .iter()
        .filter_map(|entry| {
            let task = task_of_paths(&[entry.cwd.as_str(), entry.log.as_str()], roots)?;
            Some((entry.pid, task))
        })
        .collect()
}

/// The track file of an application data directory.
#[must_use]
pub fn tracks_path(data_dir: &str) -> PathBuf {
    PathBuf::from(data_dir).join(TRACK_FILE)
}

fn load_tracks(path: &Path) -> Tracks {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .map(|value| tracks_from_json(&value))
        .unwrap_or_default()
}

/// The machine sample the previous run kept beside the tracks, if there is one.
fn load_machine(path: &Path) -> Option<Machine> {
    let text = std::fs::read_to_string(path).ok()?;
    Machine::from_json(&serde_json::from_str::<Value>(&text).ok()?)
}

fn save_machine(path: &Path, machine: &Machine) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, machine.to_json().to_string());
}

fn save_tracks(path: &Path, tracks: &Tracks) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, tracks_to_json(tracks).to_string());
}

/// A failed sample as the command reports it.
pub fn failure(error: WgError) -> CliFailure {
    CliFailure::Domain(error)
}

#[cfg(test)]
mod tests {
    use super::{escape_raw_controls_in_strings, parse_windows_rows};

    #[test]
    fn a_command_line_with_raw_newline_tab_and_nul_is_sampled_and_shown_escaped() {
        let raw = "[{\"pid\":7,\"parent\":1,\"name\":\"bash.exe\",\"command\":\"bash -c 'echo\tx\nb\u{0}c'\",\"age\":3,\"cpu\":0.5}]";
        let rows = parse_windows_rows(raw).expect("raw control characters must still parse");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].pid, 7);
        assert_eq!(rows[0].command, "bash -c 'echo\tx\nb\u{0}c'");
        assert_eq!(
            crate::spec::view::escape_controls(&rows[0].command),
            "bash -c 'echo\\tx\\nb\\u0000c'"
        );
    }

    #[test]
    fn a_backslash_before_a_raw_control_byte_stays_a_literal_backslash() {
        let raw = "{\"command\":\"a\\\u{1}b\"}";
        let fixed = escape_raw_controls_in_strings(raw);
        let value: serde_json::Value = serde_json::from_str(&fixed).expect("must parse");
        assert_eq!(value["command"], "a\\\u{1}b");
    }

    #[test]
    fn valid_json_with_escapes_is_left_unchanged() {
        let text = r#"{"command":"x\"y\\","n":1}"#;
        assert_eq!(escape_raw_controls_in_strings(text), text);
    }
}
