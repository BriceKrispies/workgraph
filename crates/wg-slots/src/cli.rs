//! `workgraph slot ...`: the clap group comes from the snapshot, so help and parameters match
//! `contracts/cli.json`. Each command parses its options with [`crate::spec`], runs one
//! [`crate::service`] entry point and prints the document.

use std::io::Write;
use std::time::Duration;

use clap::ArgMatches;
use wg_iface::cli::args::{one, option_text};
use wg_iface::cli::{CliFailure, not_implemented_message};
use wg_json::Value;
use wg_runtime::{CliGroup, CliState, human_context};
use wg_types::WgError;

use crate::service::record::record_finished;
use crate::service::{self, Store};
use crate::spec;
use crate::spec::queue::{DEFAULT_KIND, Finished, Queue, Standing, check_kind};
use crate::spec::view;

/// The `slot` group.
pub const GROUP: CliGroup = CliGroup {
    name: "slot",
    command: spec::command,
    run,
};

fn run(state: &mut CliState, path: &[String], m: &ArgMatches) -> Result<(), CliFailure> {
    let store = Store::in_data_dir(state.app()?.paths.data_dir().as_str());
    match path.get(1).map(String::as_str) {
        Some("acquire") => acquire(state, &store, m),
        Some("run") => run_command(state, &store, m),
        Some("hold") => hold(state, &store, m),
        Some("release") => release(state, &store, m),
        Some("heartbeat") => heartbeat(state, &store, m),
        Some("status") => status(state, &store, m),
        Some("capacity") => capacity(state, &store, m),
        _ => Err(CliFailure::fail(not_implemented_message(path), 1)),
    }
}

/// Prints the position line a waiting caller shows: where it stands and who holds the slot.
fn waiting_line(lease: &str, position: usize, queue: &Queue) {
    let holders: Vec<String> = queue
        .tickets
        .iter()
        .filter(|ticket| ticket.granted_at.is_some())
        .map(|ticket| {
            let task = ticket.task.as_deref().unwrap_or("-");
            if ticket.label.is_empty() {
                task.to_owned()
            } else {
                format!("{task}: {}", ticket.label)
            }
        })
        .collect();
    let _ = writeln!(
        std::io::stderr(),
        "workgraph slot: {lease} queued at position {position} for '{}' (held by {})",
        queue.kind,
        holders.join(", ")
    );
}

/// Writes the metrics of the tickets that left a queue; a problem is a warning on standard error.
fn record(state: &mut CliState, finished: &[Finished]) -> Result<(), CliFailure> {
    if finished.iter().all(|done| done.task.is_none()) {
        return Ok(());
    }
    let context = human_context(None)?;
    let workspace = state.workspace_ref(None);
    let warnings = record_finished(state.app()?, &context, workspace.as_deref(), finished);
    for line in warnings {
        state.eprint(&format!("workgraph slot: {line}\n"));
    }
    Ok(())
}

fn who(m: &ArgMatches) -> Result<spec::Who, CliFailure> {
    Ok(spec::who(
        option_text(m, "--kind"),
        option_text(m, "--task"),
        option_text(m, "--label"),
        option_text(m, "--priority"),
    )?)
}

/// The token of a lease the caller already holds, when it names a held lease of `kind`.
fn nested(store: &Store, kind: &str) -> Result<Option<String>, CliFailure> {
    let token = std::env::var(service::TOKEN_VAR).ok();
    Ok(service::nested_lease(
        store,
        kind,
        token.as_deref(),
        service::now_ms(),
    )?)
}

/// The suffix of the lease `acquire` prints when the caller already holds the slot; releasing or
/// heartbeating it does nothing, so the outer lease is never given back by an inner caller.
const NESTED_SUFFIX: &str = ":nested";

fn acquire(state: &mut CliState, store: &Store, m: &ArgMatches) -> Result<(), CliFailure> {
    let who = who(m)?;
    let life =
        spec::seconds(m, "--ttl", Some(spec::ACQUIRE_TTL_SECS))?.unwrap_or(spec::ACQUIRE_TTL_SECS);
    let timeout = spec::seconds(m, "--timeout", None)?
        .map(|secs| Duration::from_secs(u64::try_from(secs).unwrap_or(1)));
    let owner = spec::seconds(m, "--owner-pid", None)?.and_then(|pid| u32::try_from(pid).ok());
    if let Some(outer) = nested(store, &who.kind)? {
        let lease = format!("{outer}{NESTED_SUFFIX}");
        let document = wg_json::to_value(&serde_json::json!({
            "lease": lease, "kind": who.kind, "state": "held", "waited_secs": 0.0, "nested": true,
        }));
        return state.emit(&document, Some(&|_| format!("{lease}\n")));
    }
    let request = spec::join_request(&who, spec::WAIT_TTL_SECS, spec::RUN_TTL_SECS);
    let got = service::acquire(store, &who.kind, &request, timeout, &waiting_line, &|| {
        false
    })?;
    record(state, &got.finished)?;
    service::spawn_holder(
        state.home.as_deref(),
        &got.lease,
        spec::RUN_TTL_SECS,
        life,
        owner,
    )?;
    let document = wg_json::to_value(&serde_json::json!({
        "lease": got.lease,
        "kind": who.kind,
        "state": "held",
        "waited_secs": got.waited_ms as f64 / 1000.0,
        "lifetime_secs": life,
    }));
    let lease = got.lease.clone();
    state.emit(&document, Some(&|_| format!("{lease}\n")))
}

fn run_command(state: &mut CliState, store: &Store, m: &ArgMatches) -> Result<(), CliFailure> {
    let words = spec::command_words(m);
    let mut who = who(m)?;
    if who.label.is_empty() {
        who.label = spec::default_label(&words);
    }
    if let Some(outer) = nested(store, &who.kind)? {
        return exit_with(service::run_command(&words, &outer));
    }
    let ttl = spec::seconds(m, "--ttl", Some(spec::RUN_TTL_SECS))?.unwrap_or(spec::RUN_TTL_SECS);
    let timeout = spec::seconds(m, "--timeout", None)?
        .map(|secs| Duration::from_secs(u64::try_from(secs).unwrap_or(1)));
    let request = spec::join_request(&who, spec::WAIT_TTL_SECS, ttl);
    let got = service::acquire(store, &who.kind, &request, timeout, &waiting_line, &|| {
        false
    })?;
    let mut finished = got.finished;
    if got.waited_ms >= 1000 {
        state.eprint(&format!(
            "workgraph slot: {} granted after {:.1}s\n",
            got.lease,
            got.waited_ms as f64 / 1000.0
        ));
    }
    let held = match service::run_supervised(store, &got.lease, ttl * 1000, &words) {
        Ok(held) => held,
        Err(err) => {
            if let Ok(left) = service::leave(store, &got.lease, service::now_ms()) {
                finished.extend(left.finished);
            }
            record(state, &finished)?;
            return Err(err.into());
        }
    };
    finished.extend(held.finished);
    record(state, &finished)?;
    if held.lost {
        state.eprint(&format!(
            "workgraph slot: lease {} expired while the command ran; another command may have started alongside it\n",
            got.lease
        ));
    }
    exit_with(Ok(held.value))
}

fn exit_with(result: Result<i32, WgError>) -> Result<(), CliFailure> {
    match result? {
        0 => Ok(()),
        code => Err(CliFailure::Exit(u8::try_from(code).unwrap_or(1))),
    }
}

/// `slot hold LEASE`: the background process `acquire` starts. It heartbeats the lease until the
/// lease is released, its lifetime is spent or the owner process it watches ends.
fn hold(state: &mut CliState, store: &Store, m: &ArgMatches) -> Result<(), CliFailure> {
    let lease = one(m, "lease").unwrap_or_default();
    let ttl = spec::seconds(m, "--ttl", Some(spec::RUN_TTL_SECS))?.unwrap_or(spec::RUN_TTL_SECS);
    let lifetime = spec::seconds(m, "--lifetime", Some(spec::ACQUIRE_TTL_SECS))?
        .unwrap_or(spec::ACQUIRE_TTL_SECS);
    let owner = spec::seconds(m, "--owner-pid", None)?.and_then(|pid| u32::try_from(pid).ok());
    let stop = std::sync::atomic::AtomicBool::new(false);
    let alive = move || owner.is_none_or(service::process_alive);
    let (_, finished) = service::keep_alive(
        store,
        &lease,
        ttl * 1000,
        Some(Duration::from_secs(u64::try_from(lifetime).unwrap_or(1))),
        &alive,
        &stop,
    )?;
    record(state, &finished)
}

fn release(state: &mut CliState, store: &Store, m: &ArgMatches) -> Result<(), CliFailure> {
    let lease = one(m, "lease").unwrap_or_default();
    if lease.ends_with(NESTED_SUFFIX) {
        let document = wg_json::to_value(&serde_json::json!({"lease": lease, "nested": true}));
        return state.emit(
            &document,
            Some(&|_| {
                format!("{lease} is nested in a lease its caller holds; nothing to release\n")
            }),
        );
    }
    let left = service::leave(store, &lease, service::now_ms())?;
    record(state, &left.finished)?;
    let own = left
        .finished
        .iter()
        .find(|done| done.lease == lease)
        .ok_or_else(|| WgError::workgraph(format!("lease {lease} was not released")))?;
    let document = wg_json::to_value(&view::released_document(own));
    let line = format!(
        "released {lease} (waited {}s, held {}s)\n",
        document_number(&document, "waited_secs"),
        document_number(&document, "held_secs")
    );
    state.emit(&document, Some(&|_| line.clone()))
}

fn document_number(document: &Value, key: &str) -> String {
    wg_iface::cli::args::s(wg_iface::cli::args::get(document, key))
}

fn heartbeat(state: &mut CliState, store: &Store, m: &ArgMatches) -> Result<(), CliFailure> {
    let lease = one(m, "lease").unwrap_or_default();
    if lease.ends_with(NESTED_SUFFIX) {
        let document = wg_json::to_value(
            &serde_json::json!({"lease": lease, "state": "held", "nested": true}),
        );
        return state.emit(&document, Some(&|_| format!("{lease} held (nested)\n")));
    }
    let now = service::now_ms();
    let polled = service::poll(store, &lease, now, None)?;
    record(state, &polled.finished)?;
    let document = wg_json::to_value(&view::acquired_document(
        &lease,
        &polled.value,
        &polled.queue,
        now,
    ));
    let line = match &polled.value {
        Standing::Held => format!("{lease} held\n"),
        Standing::Waiting { position } => format!("{lease} waiting at position {position}\n"),
        Standing::Gone => format!("{lease} gone\n"),
    };
    state.emit(&document, Some(&|_| line.clone()))
}

fn status(state: &mut CliState, store: &Store, m: &ArgMatches) -> Result<(), CliFailure> {
    let kind = option_text(m, "--kind")
        .map(|kind| check_kind(&kind))
        .transpose()?;
    let now = service::now_ms();
    let queues = service::queues(store, kind.as_deref(), now)?;
    let kinds: Vec<String> = queues.iter().map(|queue| queue.kind.clone()).collect();
    let history = store.history(&kinds)?;
    let document = view::status_document(&queues, &history, now);
    let value = wg_json::to_value(&document);
    state.emit(&value, Some(&|_| view::status_text(&document)))
}

fn capacity(state: &mut CliState, store: &Store, m: &ArgMatches) -> Result<(), CliFailure> {
    let kind = check_kind(&option_text(m, "--kind").unwrap_or_else(|| DEFAULT_KIND.to_owned()))?;
    let now = service::now_ms();
    let limit = match option_text(m, "--hold-limit") {
        None => None,
        Some(text) => match text.trim().parse::<i64>() {
            Ok(0) => Some(None),
            Ok(secs) if secs > 0 => Some(Some(secs * 1000)),
            _ => {
                return Err(WgError::validation(format!(
                    "--hold-limit must be a whole number of seconds (0 turns the overdue mark off), not '{text}'"
                ))
                .into());
            }
        },
    };
    let idle = match option_text(m, "--idle-window") {
        None => None,
        Some(text) => Some(
            text.trim()
                .parse::<i64>()
                .ok()
                .filter(|secs| *secs > 0)
                .map(|secs| secs * 1000)
                .ok_or_else(|| {
                    WgError::validation(format!(
                        "--idle-window must be a whole number of seconds above zero, not '{text}'"
                    ))
                })?,
        ),
    };
    let number = match one(m, "capacity") {
        None => None,
        Some(text) => Some(
            text.trim()
                .parse::<u32>()
                .ok()
                .filter(|n| *n >= 1)
                .ok_or_else(|| {
                    WgError::validation(format!(
                        "capacity must be a whole number of 1 or more, not '{text}'"
                    ))
                })?,
        ),
    };
    if number.is_some() || limit.is_some() || idle.is_some() {
        let changed = service::configure(store, &kind, number, limit, idle, now)?;
        record(state, &changed.finished)?;
    }
    let queues = service::queues(store, Some(&kind), now)?;
    let capacity = queues.first().map_or(1, |queue| queue.capacity);
    let hold_limit = queues
        .first()
        .and_then(|queue| queue.hold_limit)
        .map(|ms| ms / 1000);
    let idle_window = queues
        .first()
        .map_or(spec::queue::DEFAULT_IDLE_MS, |queue| queue.idle_window)
        / 1000;
    let document = wg_json::to_value(&serde_json::json!({
        "kind": kind,
        "capacity": capacity,
        "hold_limit_secs": hold_limit,
        "idle_window_secs": idle_window,
    }));
    let limit_text = hold_limit.map_or_else(|| String::from("none"), |secs| format!("{secs}s"));
    state.emit(
        &document,
        Some(&|_| {
            format!(
                "{kind}: capacity {capacity}, hold limit {limit_text}, idle window {idle_window}s\n"
            )
        }),
    )
}
