//! The steps that read the machine: the process table, the drives, the GPU-lock queue and the
//! tracks saved between samples. [`crate::spec`] decides what the readings mean.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use wg_iface::cli::CliFailure;
use wg_procspec::{CaptureLimits, ProcessSpec};
use wg_types::WgError;

use crate::spec::gpu::{GpuEntry, parse_entry};
use crate::spec::problems::{Disk, Problem, disk_problems, gpu_problems, process_problems};
use crate::spec::process::ProcessRow;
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
    let value: Value = serde_json::from_str(text.trim())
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
    let mut tracks = load_tracks(tracks_path);
    let observed = observe(&mut tracks, &rows, &options.roots, own_pid, now);
    save_tracks(tracks_path, &tracks);
    let (present, entries) = read_gpu_queue(&options.gpu_queue, local_offset_secs());
    let alive = |pid: u32| rows.iter().any(|row| row.pid == pid);
    let gpu = serde_json::json!({
        "queue_dir": options.gpu_queue,
        "present": present,
        "entries": entries.iter().map(|e| e.to_json(alive(e.pid), now)).collect::<Vec<_>>(),
    });
    let disks = sample_disks();
    let thresholds: &Thresholds = &options.thresholds;
    let mut problems = process_problems(&observed, thresholds);
    problems.extend(gpu_problems(&entries, &alive, now, thresholds));
    problems.extend(disk_problems(&disks, thresholds));
    let document = document(&Report {
        now,
        roots: &options.roots,
        thresholds,
        observed: &observed,
        gpu,
        disks: &disks,
        problems: &problems,
    });
    Ok(Sample {
        document,
        problems,
        observed,
    })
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
