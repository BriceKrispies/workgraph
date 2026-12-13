//! The steps that touch the machine: the queue files under the data directory, the lock that
//! serialises changes to them, the clock, the heartbeat thread and the command `run` starts.
//! [`crate::spec::queue`] decides what every change means.
//!
//! One kind of slot is three things in `<data dir>/slots/`: `<kind>.json` (the queue),
//! `<kind>.history.jsonl` (the tickets that left it, for the per-task summary) and `<kind>.lock`,
//! a directory made for the length of one change. Every change loads the queue, settles it
//! (drops what expired, grants the next waiters), applies the change and writes it back, all under
//! the lock, so concurrent callers see one order.

pub mod job;
pub mod record;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use wg_types::WgError;

use crate::spec::queue::{
    Activity, DEFAULT_CAPACITY, Finished, Join, Queue, Standing, finished_from_json, finished_json,
    join, kind_of_lease, queue_from_json, queue_json, release, settle, standing, touch_with,
    with_capacity, with_hold_limit, with_idle_window, with_program,
};

/// How long a change may wait for the lock before it gives up.
const LOCK_WAIT: Duration = Duration::from_secs(20);

/// A lock directory older than this belonged to a process that died.
const LOCK_STALE: Duration = Duration::from_secs(15);

/// The history lines kept per kind once the file grows past [`HISTORY_TRIM_BYTES`].
const HISTORY_KEEP: usize = 2000;
const HISTORY_TRIM_BYTES: u64 = 1_000_000;

/// How long a waiting caller sleeps between polls.
pub const POLL: Duration = Duration::from_millis(1000);

/// Milliseconds since the epoch.
#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

fn io_error(what: &str, path: &Path, err: &std::io::Error) -> WgError {
    WgError::workgraph(format!(
        "slot queue: cannot {what} {}: {err}",
        path.display()
    ))
}

/// Where the slot queues of one data directory live.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// The store under `<data_dir>/slots`.
    #[must_use]
    pub fn in_data_dir(data_dir: &str) -> Self {
        Self {
            dir: Path::new(data_dir).join("slots"),
        }
    }

    fn queue_path(&self, kind: &str) -> PathBuf {
        self.dir.join(format!("{kind}.json"))
    }

    fn lock_path(&self, kind: &str) -> PathBuf {
        self.dir.join(format!("{kind}.lock"))
    }

    fn history_path(&self, kind: &str) -> PathBuf {
        self.dir.join(format!("{kind}.history.jsonl"))
    }

    fn load(&self, kind: &str) -> Result<Queue, WgError> {
        let path = self.queue_path(kind);
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let value: serde_json::Value = serde_json::from_str(&text).map_err(|err| {
                    WgError::workgraph(format!(
                        "slot queue {} is not JSON ({err}); remove the file to reset the queue",
                        path.display()
                    ))
                })?;
                queue_from_json(kind, &value)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Ok(Queue::empty(kind, DEFAULT_CAPACITY))
            }
            Err(err) => Err(io_error("read", &path, &err)),
        }
    }

    fn save(&self, queue: &Queue) -> Result<(), WgError> {
        let path = self.queue_path(&queue.kind);
        let temp = self.dir.join(format!("{}.json.tmp", queue.kind));
        let text = serde_json::to_string_pretty(&queue_json(queue))
            .map_err(|err| WgError::workgraph(format!("slot queue: {err}")))?;
        std::fs::write(&temp, text).map_err(|err| io_error("write", &temp, &err))?;
        std::fs::rename(&temp, &path).map_err(|err| io_error("replace", &path, &err))
    }

    fn append_history(&self, kind: &str, finished: &[Finished]) -> Result<(), WgError> {
        use std::io::Write;
        if finished.is_empty() {
            return Ok(());
        }
        let path = self.history_path(kind);
        let mut text = String::new();
        for done in finished {
            text.push_str(&finished_json(done).to_string());
            text.push('\n');
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|err| io_error("open", &path, &err))?;
        file.write_all(text.as_bytes())
            .map_err(|err| io_error("append to", &path, &err))?;
        let big = std::fs::metadata(&path).is_ok_and(|meta| meta.len() > HISTORY_TRIM_BYTES);
        if big {
            let all = self.history_lines(kind)?;
            let keep = all.len().saturating_sub(HISTORY_KEEP);
            let mut kept = all[keep..].join("\n");
            kept.push('\n');
            std::fs::write(&path, kept).map_err(|err| io_error("trim", &path, &err))?;
        }
        Ok(())
    }

    fn history_lines(&self, kind: &str) -> Result<Vec<String>, WgError> {
        let path = self.history_path(kind);
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(text.lines().map(str::to_owned).collect()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(io_error("read", &path, &err)),
        }
    }

    /// Every kind that has a queue file, in name order.
    pub fn kinds(&self) -> Result<Vec<String>, WgError> {
        let mut kinds = Vec::new();
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(kinds),
            Err(err) => return Err(io_error("list", &self.dir, &err)),
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(kind) = name.strip_suffix(".json")
                && !kind.contains('.')
            {
                kinds.push(kind.to_owned());
            }
        }
        kinds.sort();
        Ok(kinds)
    }

    /// The tickets that left the queues of `kinds`, oldest first. Rows that do not parse are
    /// skipped.
    pub fn history(&self, kinds: &[String]) -> Result<Vec<Finished>, WgError> {
        let mut all = Vec::new();
        for kind in kinds {
            for line in self.history_lines(kind)? {
                if let Some(done) = serde_json::from_str(&line)
                    .ok()
                    .and_then(|value| finished_from_json(&value))
                {
                    all.push(done);
                }
            }
        }
        all.sort_by_key(|done| done.left_at);
        Ok(all)
    }
}

/// The lock on one kind's queue; dropping it unlocks.
struct Locked {
    path: PathBuf,
}

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.path);
    }
}

fn lock(store: &Store, kind: &str) -> Result<Locked, WgError> {
    std::fs::create_dir_all(&store.dir).map_err(|err| io_error("create", &store.dir, &err))?;
    let path = store.lock_path(kind);
    let started = Instant::now();
    loop {
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(Locked { path }),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let age = std::fs::metadata(&path)
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok());
                if age.is_some_and(|age| age > LOCK_STALE) {
                    let _ = std::fs::remove_dir(&path);
                    continue;
                }
                if started.elapsed() > LOCK_WAIT {
                    return Err(WgError::resource_busy(format!(
                        "slot queue '{kind}' stayed locked for {} s; if no workgraph command is running, remove {}",
                        LOCK_WAIT.as_secs(),
                        path.display()
                    )));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(err) => return Err(io_error("lock", &path, &err)),
        }
    }
}

/// What a change to a queue produced: the queue as written, what the change returned and the
/// tickets that left the queue (expired, abandoned or released) while it ran.
#[derive(Debug)]
pub struct Changed<T> {
    pub queue: Queue,
    pub value: T,
    pub finished: Vec<Finished>,
}

/// Runs one change under the lock: load, settle, `change`, settle again, write, record history.
fn change<T>(
    store: &Store,
    kind: &str,
    now: i64,
    change: impl FnOnce(&Queue) -> Result<(Queue, Vec<Finished>, T), WgError>,
) -> Result<Changed<T>, WgError> {
    let _lock = lock(store, kind)?;
    let (queue, mut finished) = settle(&store.load(kind)?, now);
    let (queue, more, value) = change(&queue)?;
    finished.extend(more);
    let (queue, last) = settle(&queue, now);
    finished.extend(last);
    store.save(&queue)?;
    store.append_history(kind, &finished)?;
    Ok(Changed {
        queue,
        value,
        finished,
    })
}

/// A new ticket at the end of the queue of `kind`, granted at once when there is capacity.
pub fn enter(
    store: &Store,
    kind: &str,
    request: &Join,
    now: i64,
) -> Result<Changed<(String, Standing)>, WgError> {
    let changed = change(store, kind, now, |queue| {
        let (queue, lease) = join(queue, request, now);
        Ok((queue, Vec::new(), lease))
    })?;
    let at = standing(&changed.queue, &changed.value, now);
    Ok(Changed {
        value: (changed.value, at),
        queue: changed.queue,
        finished: changed.finished,
    })
}

/// Marks `lease` alive and reports where it stands. Refused when the lease is gone. `activity` is
/// what the holder's command has done, when the caller knows it.
pub fn poll(
    store: &Store,
    lease: &str,
    now: i64,
    activity: Option<&Activity>,
) -> Result<Changed<Standing>, WgError> {
    let kind = kind_of_lease(lease)?;
    let changed = change(store, &kind, now, |queue| {
        Ok((touch_with(queue, lease, now, activity)?, Vec::new(), ()))
    })?;
    let at = standing(&changed.queue, lease, now);
    Ok(Changed {
        queue: changed.queue,
        value: at,
        finished: changed.finished,
    })
}

/// Gives `lease` back (or cancels it while it waits). The first ticket of the returned list is the
/// lease itself. Refused when the lease is gone.
pub fn leave(store: &Store, lease: &str, now: i64) -> Result<Changed<()>, WgError> {
    let kind = kind_of_lease(lease)?;
    change(store, &kind, now, |queue| {
        let (queue, finished) = release(queue, lease, now)?;
        Ok((queue, finished, ()))
    })
}

/// Sets how many callers of `kind` may hold at once and, when given, how long a holder may hold
/// before it is marked overdue (`Some(None)` turns the mark off).
pub fn configure(
    store: &Store,
    kind: &str,
    capacity: Option<u32>,
    hold_limit_ms: Option<Option<i64>>,
    idle_window_ms: Option<i64>,
    now: i64,
) -> Result<Changed<()>, WgError> {
    change(store, kind, now, |queue| {
        let mut next = queue.clone();
        if let Some(capacity) = capacity {
            next = with_capacity(&next, capacity);
        }
        if let Some(limit) = hold_limit_ms {
            next = with_hold_limit(&next, limit);
        }
        if let Some(idle) = idle_window_ms {
            next = with_idle_window(&next, idle);
        }
        Ok((next, Vec::new(), ()))
    })
}

/// The queues of `kind` (or of every kind), as they stand once what expired is dropped. Nothing is
/// written: the next change settles for real.
pub fn queues(store: &Store, kind: Option<&str>, now: i64) -> Result<Vec<Queue>, WgError> {
    let kinds = match kind {
        Some(kind) => vec![kind.to_owned()],
        None => store.kinds()?,
    };
    kinds
        .iter()
        .map(|kind| Ok(settle(&store.load(kind)?, now).0))
        .collect()
}

/// How a blocking acquire ended.
pub struct Acquired {
    pub lease: String,
    pub waited_ms: i64,
    /// Tickets that left the queue while this caller joined and waited.
    pub finished: Vec<Finished>,
}

/// Joins the queue and waits for the slot, touching the ticket every poll. `timeout` of `None`
/// waits as long as the caller lives. `on_wait` is told the position whenever it changes (and
/// once on joining), for a progress line. When the timeout passes, the ticket is cancelled and the
/// call fails as busy; so does a `cancelled` probe that answers true.
pub fn acquire(
    store: &Store,
    kind: &str,
    request: &Join,
    timeout: Option<Duration>,
    on_wait: &dyn Fn(&str, usize, &Queue),
    cancelled: &dyn Fn() -> bool,
) -> Result<Acquired, WgError> {
    let started = Instant::now();
    let begun = now_ms();
    let entered = enter(store, kind, request, begun)?;
    let (lease, mut at) = entered.value.clone();
    let mut finished = entered.finished;
    let mut queue = entered.queue;
    let mut told = 0;
    loop {
        match at {
            Standing::Held => {
                return Ok(Acquired {
                    lease,
                    waited_ms: now_ms() - begun,
                    finished,
                });
            }
            Standing::Gone => {
                return Err(WgError::workgraph(format!(
                    "lease {lease} was dropped from the queue while waiting"
                )));
            }
            Standing::Waiting { position } => {
                if position != told {
                    on_wait(&lease, position, &queue);
                    told = position;
                }
            }
        }
        if cancelled() {
            if let Ok(left) = leave(store, &lease, now_ms()) {
                finished.extend(left.finished);
            }
            return Err(WgError::resource_busy(format!(
                "cancelled while waiting for a '{kind}' slot; the ticket was cancelled"
            )));
        }
        if timeout.is_some_and(|limit| started.elapsed() >= limit) {
            if let Ok(left) = leave(store, &lease, now_ms()) {
                finished.extend(left.finished);
            }
            return Err(WgError::resource_busy(format!(
                "waited {} s for a '{kind}' slot and was not granted one; the ticket was cancelled",
                started.elapsed().as_secs()
            )));
        }
        std::thread::sleep(POLL);
        let polled = poll(store, &lease, now_ms(), None)?;
        finished.extend(polled.finished);
        at = polled.value;
        queue = polled.queue;
    }
}

/// The environment variable that carries a held lease to the commands it runs. A `slot run` or
/// `slot acquire` that finds it names a held lease of its own kind runs at once instead of
/// queueing behind the lease its caller already holds, which would deadlock.
pub const TOKEN_VAR: &str = "WORKGRAPH_SLOT_LEASE";

/// The lease `token` names, when it is a lease of `kind` that is held right now. A token that is
/// absent, of another kind, released or expired is not one: the caller then queues as usual.
pub fn nested_lease(
    store: &Store,
    kind: &str,
    token: Option<&str>,
    now: i64,
) -> Result<Option<String>, WgError> {
    let Some(token) = token.map(str::trim).filter(|token| !token.is_empty()) else {
        return Ok(None);
    };
    if kind_of_lease(token).ok().as_deref() != Some(kind) {
        return Ok(None);
    }
    let queues = queues(store, Some(kind), now)?;
    Ok(queues
        .first()
        .filter(|queue| standing(queue, token, now) == Standing::Held)
        .map(|_| token.to_owned()))
}

/// How a held lease ended after the work finished.
#[derive(Debug)]
pub struct Held<T> {
    pub value: T,
    /// Whether a heartbeat found the lease already gone (it expired while the work ran).
    pub lost: bool,
    /// Tickets that left the queue while the work ran, including this lease on release.
    pub finished: Vec<Finished>,
}

/// How long the heartbeat of a lease with this ttl waits between touches.
pub(crate) fn beat_every(hold_ttl_ms: i64) -> Duration {
    Duration::from_millis(u64::try_from((hold_ttl_ms / 4).clamp(1000, 15_000)).unwrap_or(1000))
}

/// Starts `words` under a Job Object that ends the whole tree when this process dies, forwards its
/// output to this process's standard streams, and heartbeats `lease` while it runs, reporting the
/// tree's CPU time and output so far with each beat. The command gets the lease in
/// [`TOKEN_VAR`]. Returns the exit code, and releases the lease when the command is done.
pub fn run_supervised(
    store: &Store,
    lease: &str,
    hold_ttl_ms: i64,
    words: &[String],
) -> Result<Held<i32>, WgError> {
    use std::io::{Read, Write};
    let Some((program, args)) = words.split_first() else {
        return Err(WgError::validation("slot run needs a command after --"));
    };
    let resolved = resolve_program(program)?;
    let shown = resolved.display().to_string();
    let mut command = wg_proc::Spawn::new(&resolved);
    command
        .args(args)
        .env(TOKEN_VAR, lease)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    command.own_process_group();
    let mut child = command
        .spawn()
        .map_err(|err| WgError::workgraph(format!("cannot start '{program}': {err}")))?;
    drop(command);
    let _ = record_program(store, lease, &shown);
    {
        let mut err = std::io::stderr().lock();
        let _ = writeln!(err, "workgraph slot: '{program}' runs {shown}");
    }
    let guard = wg_proc::TreeGuard::attach(&child);
    let bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut pumps = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        let bytes = Arc::clone(&bytes);
        pumps.push(std::thread::spawn(move || {
            let mut buffer = [0_u8; 8192];
            while let Ok(read @ 1..) = pipe.read(&mut buffer) {
                bytes.fetch_add(read as u64, Ordering::Relaxed);
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(&buffer[..read]).and_then(|()| out.flush());
            }
        }));
    }
    if let Some(mut pipe) = child.stderr.take() {
        let bytes = Arc::clone(&bytes);
        pumps.push(std::thread::spawn(move || {
            let mut buffer = [0_u8; 8192];
            while let Ok(read @ 1..) = pipe.read(&mut buffer) {
                bytes.fetch_add(read as u64, Ordering::Relaxed);
                let mut err = std::io::stderr().lock();
                let _ = err.write_all(&buffer[..read]).and_then(|()| err.flush());
            }
        }));
    }
    let every = beat_every(hold_ttl_ms);
    let mut finished = Vec::new();
    let mut lost = false;
    let mut last_beat = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(1),
            Ok(None) => {}
            Err(err) => {
                let _ = guard.kill_tree(&mut child);
                return Err(WgError::workgraph(format!(
                    "waiting for '{program}': {err}"
                )));
            }
        }
        if last_beat.elapsed() >= every {
            last_beat = Instant::now();
            let seen = Activity {
                cpu_ms: guard.cpu_ms(),
                out_bytes: bytes.load(Ordering::Relaxed),
            };
            match poll(store, lease, now_ms(), Some(&seen)) {
                Ok(polled) => finished.extend(polled.finished),
                Err(_) => lost = true,
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    for pump in pumps {
        let _ = pump.join();
    }
    match leave(store, lease, now_ms()) {
        Ok(left) => finished.extend(left.finished),
        Err(_) => lost = true,
    }
    Ok(Held {
        value: code,
        lost,
        finished,
    })
}

/// Why [`keep_alive`] stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum KeptUntil {
    /// The lease was released or expired elsewhere.
    Gone,
    /// The stop flag was raised: the lease was released here.
    Stopped,
    /// The longest life the holder was given ran out: the lease was released here.
    Lifetime,
    /// The process the holder watches ended: the lease was released here.
    OwnerGone,
}

/// The loop of the background holder that `slot acquire` starts: heartbeats `lease` every few
/// seconds so it lives exactly as long as this loop does, whatever the agent that asked for it is
/// doing. It ends when the lease is gone, `stop` is raised, `lifetime` is spent or `owner_alive`
/// says the process it watches has ended, and then releases the lease. A holder killed from
/// outside never reaches the release: its lease expires after `hold_ttl_ms` and the next waiter
/// starts.
pub fn keep_alive(
    store: &Store,
    lease: &str,
    hold_ttl_ms: i64,
    lifetime: Option<Duration>,
    owner_alive: &dyn Fn() -> bool,
    stop: &AtomicBool,
) -> Result<(KeptUntil, Vec<Finished>), WgError> {
    let started = Instant::now();
    let every = beat_every(hold_ttl_ms);
    let mut last_beat = Instant::now();
    let mut finished = Vec::new();
    let until = loop {
        if stop.load(Ordering::SeqCst) {
            break KeptUntil::Stopped;
        }
        if lifetime.is_some_and(|limit| started.elapsed() >= limit) {
            break KeptUntil::Lifetime;
        }
        if last_beat.elapsed() >= every {
            last_beat = Instant::now();
            if !owner_alive() {
                break KeptUntil::OwnerGone;
            }
            match poll(store, lease, now_ms(), None) {
                Ok(polled) => finished.extend(polled.finished),
                Err(_) => return Ok((KeptUntil::Gone, finished)),
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if let Ok(left) = leave(store, lease, now_ms()) {
        finished.extend(left.finished);
    }
    Ok((until, finished))
}

/// Starts `slot hold` for `lease` as a background process that outlives this one: its own process
/// group, a hidden console, no standard streams.
pub fn spawn_holder(
    home: Option<&Path>,
    lease: &str,
    ttl_secs: i64,
    lifetime_secs: i64,
    owner_pid: Option<u32>,
) -> Result<(), WgError> {
    let exe = std::env::current_exe().map_err(|err| {
        WgError::workgraph(format!("cannot find the workgraph executable: {err}"))
    })?;
    wg_proc::stop_std_handles_inheritance();
    let mut command = wg_proc::Spawn::new(exe);
    command.own_process_group().force_hidden_console();
    if let Some(home) = home {
        command.arg("--home").arg(home);
    }
    command
        .args([
            "slot",
            "hold",
            lease,
            "--ttl",
            &ttl_secs.to_string(),
            "--lifetime",
            &lifetime_secs.to_string(),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(pid) = owner_pid {
        command.args(["--owner-pid", &pid.to_string()]);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|err| WgError::workgraph(format!("cannot start the slot holder: {err}")))
}

/// Whether process `pid` still runs.
#[must_use]
pub fn process_alive(pid: u32) -> bool {
    wg_proc::process_alive(pid)
}

/// Resolves a bare program name the way the caller's shell does: the first match on this process's
/// `PATH`, with `PATHEXT` on Windows. Spawning the bare name instead would let Windows pick
/// `System32` first (so `bash` would start WSL's `bash.exe` even under Git Bash). A name with a
/// directory part is checked as given.
pub fn resolve_program(program: &str) -> Result<PathBuf, WgError> {
    let path = std::env::var_os("PATH");
    let pathext = std::env::var_os("PATHEXT");
    resolve_program_in(program, path.as_deref(), pathext.as_deref())
}

/// [`resolve_program`] with an explicit `PATH` and `PATHEXT`.
pub fn resolve_program_in(
    program: &str,
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Result<PathBuf, WgError> {
    wg_proc::resolve_executable_in(program, path, pathext)
        .map_err(|err| WgError::workgraph(format!("cannot start '{program}': {err}")))
}

/// Records the resolved executable of a held lease, for `slot status`.
pub fn record_program(store: &Store, lease: &str, program: &str) -> Result<(), WgError> {
    let kind = kind_of_lease(lease)?;
    change(store, &kind, now_ms(), |queue| {
        Ok((with_program(queue, lease, program)?, Vec::new(), ()))
    })
    .map(|_| ())
}

/// Runs `words` with this process's console, with `token` as the lease the command runs under, and
/// returns its exit code. Used where the caller already holds the slot and nothing queues.
pub fn run_command(words: &[String], token: &str) -> Result<i32, WgError> {
    let Some((program, args)) = words.split_first() else {
        return Err(WgError::validation("slot run needs a command after --"));
    };
    let resolved = resolve_program(program)?;
    let mut child = wg_proc::Spawn::new(&resolved);
    child.args(args).env(TOKEN_VAR, token);
    let status = child
        .status()
        .map_err(|err| WgError::workgraph(format!("cannot start '{program}': {err}")))?;
    Ok(status.code().unwrap_or(1))
}
