//! The GPU-lock queue: the entries `C:\dev\gpu-lock\gpu-run.ps1` writes to its queue directory,
//! one `key=value` file per caller. Pure: the caller reads the files and supplies the offset.

use serde_json::{Value, json};

/// One queue entry. `since_unix` is read from the file's local time with `offset_secs` applied.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuEntry {
    /// The file name, for the report.
    pub file: String,
    pub pid: u32,
    /// `waiting` or `running`.
    pub state: String,
    pub since_unix: Option<i64>,
    pub timeout_min: Option<u64>,
    pub cwd: String,
    pub log: String,
    pub run: String,
    /// The holder's log file modification time, when the log exists.
    pub log_mtime_unix: Option<i64>,
}

impl GpuEntry {
    /// The entry as a JSON object. `alive` says whether its process still runs.
    #[must_use]
    pub fn to_json(&self, alive: bool, now: i64) -> Value {
        json!({
            "file": self.file,
            "pid": self.pid,
            "state": self.state,
            "alive": alive,
            "since_unix": self.since_unix,
            "waited_secs": self.since_unix.map(|since| now - since),
            "timeout_min": self.timeout_min,
            "cwd": self.cwd,
            "log": self.log,
            "log_idle_secs": self.log_mtime_unix.map(|modified| now - modified),
            "run": self.run,
        })
    }
}

/// Parses one queue file. `offset_secs` is the local UTC offset, which the `since=` line lacks.
/// Returns `None` when the pid is missing or not a number.
#[must_use]
pub fn parse_entry(file: &str, text: &str, offset_secs: i64) -> Option<GpuEntry> {
    let mut fields = std::collections::BTreeMap::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some((key, value)) = line.split_once('=') {
            fields.insert(key.trim(), value);
        }
    }
    let pid = fields.get("pid")?.trim().parse::<u32>().ok()?;
    let since_unix = fields
        .get("since")
        .and_then(|text| local_to_unix(text.trim(), offset_secs));
    Some(GpuEntry {
        file: file.to_owned(),
        pid,
        state: fields.get("state").copied().unwrap_or("").trim().to_owned(),
        since_unix,
        timeout_min: fields
            .get("timeout_min")
            .and_then(|text| text.trim().parse().ok()),
        cwd: fields.get("cwd").copied().unwrap_or("").to_owned(),
        log: fields.get("log").copied().unwrap_or("").to_owned(),
        run: fields.get("run").copied().unwrap_or("").to_owned(),
        log_mtime_unix: None,
    })
}

/// `YYYY-MM-DDTHH:MM:SS` in local time to seconds since the epoch.
#[must_use]
pub fn local_to_unix(text: &str, offset_secs: i64) -> Option<i64> {
    let (date, time) = text.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split(':').map(|p| p.parse::<i64>().ok());
    let (hour, minute, second) = (t.next()??, t.next()??, t.next()??);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(
        days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second
            - offset_secs,
    )
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's algorithm).
#[must_use]
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_running_entry_with_local_time() {
        let text = "pid=4460\r\nstate=running\r\nsince=2026-11-29T05:07:00\r\ntimeout_min=20\r\ncwd=C:\\dev\\x\r\nlog=C:\\tmp\\a.log\r\nrun=cargo run --bin a -- --x=1\r\n";
        let entry = parse_entry("4460.txt", text, 0).expect("parses");
        assert_eq!(entry.pid, 4460);
        assert_eq!(entry.state, "running");
        assert_eq!(entry.timeout_min, Some(20));
        assert_eq!(entry.run, "cargo run --bin a -- --x=1");
        assert_eq!(entry.since_unix, Some(1_795_928_820));
    }

    #[test]
    fn the_offset_is_applied() {
        let utc = local_to_unix("2026-11-29T05:07:00", 0).expect("time");
        let cet = local_to_unix("2026-11-29T05:07:00", 3_600).expect("time");
        assert_eq!(utc - cet, 3_600);
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    }

    #[test]
    fn an_entry_without_a_pid_is_skipped() {
        assert!(parse_entry("x.txt", "state=waiting\n", 0).is_none());
    }
}
