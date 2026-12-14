//! The slot tools: `slot_status`, `slot_acquire` and `slot_release`. They return the documents the
//! CLI prints with `--json`. A tool call never blocks: `slot_acquire` joins the queue and answers
//! `held` or `queued` with the lease, and the caller calls it again with that lease to poll (each
//! poll keeps the ticket alive) until the state is `held`.

use serde_json::{Map, Value, json};
use wg_iface::mcp::options::Agent;
use wg_iface::mcp::{require, structured, tool_permissions};
use wg_runtime::{App, ToolRun, agent_context};
use wg_types::WgError;

use crate::service::record::record_finished;
use crate::service::{self, Store};
use crate::spec;
use crate::spec::queue::{self, check_kind, kind_of_lease};
use crate::spec::view;

/// The tools of the feature.
pub const NAMES: &[&str] = &["slot_status", "slot_acquire", "slot_release"];

/// The feature's tool descriptor: one [`call`].
pub const TOOLS: &[ToolRun] = &[call];

/// Runs tool `name` for `agent`, or returns `None` when the tool is not a slot tool.
pub fn call(
    app: &mut App,
    agent: &Agent,
    name: &str,
    arguments: &Value,
) -> Option<Result<Value, WgError>> {
    if !NAMES.contains(&name) {
        return None;
    }
    let needed = tool_permissions(name)?;
    let actor = format!("agent:{}", agent.name);
    if let Err(err) = require(&actor, &agent.permissions, needed) {
        return Some(Err(err));
    }
    let wanted = arguments.as_object().cloned().unwrap_or_default();
    Some(match name {
        "slot_status" => status(app, &wanted),
        "slot_acquire" => acquire(app, agent, &wanted),
        _ => release(app, agent, &wanted),
    })
}

fn text(arguments: &Map<String, Value>, name: &str) -> Option<String> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|value| !value.trim().is_empty())
}

fn store(app: &App) -> Store {
    Store::in_data_dir(app.paths.data_dir().as_str())
}

fn record(
    app: &mut App,
    agent: &Agent,
    arguments: &Map<String, Value>,
    finished: &[crate::spec::queue::Finished],
) -> Result<(), WgError> {
    if finished.iter().all(|done| done.task.is_none()) {
        return Ok(());
    }
    let context = agent_context(&agent.name, Some(agent.permissions.clone()))?;
    let workspace = text(arguments, "workspace");
    // A task that cannot be written to is not a reason to refuse the slot.
    let _ = record_finished(app, &context, workspace.as_deref(), finished);
    Ok(())
}

fn status(app: &App, arguments: &Map<String, Value>) -> Result<Value, WgError> {
    let store = store(app);
    let kind = text(arguments, "kind")
        .map(|kind| check_kind(&kind))
        .transpose()?;
    let now = service::now_ms();
    let queues = service::queues(&store, kind.as_deref(), now)?;
    let kinds: Vec<String> = queues.iter().map(|queue| queue.kind.clone()).collect();
    let history = store.history(&kinds)?;
    structured(&wg_json::to_value(&view::status_document(
        &queues, &history, now,
    )))
}

fn seconds(arguments: &Map<String, Value>, name: &str, default: i64) -> Result<i64, WgError> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value.as_i64().filter(|secs| *secs > 0).ok_or_else(|| {
            WgError::validation(format!(
                "{name} must be a whole number of seconds above zero"
            ))
        }),
    }
}

fn acquire(app: &mut App, agent: &Agent, arguments: &Map<String, Value>) -> Result<Value, WgError> {
    let store = store(app);
    let now = service::now_ms();
    let (lease, standing, queue, finished) = match text(arguments, "lease") {
        Some(lease) => {
            let polled = service::poll(&store, &lease, now, None)?;
            (lease, polled.value, polled.queue, polled.finished)
        }
        None => {
            let who = spec::who(
                text(arguments, "kind"),
                text(arguments, "task"),
                text(arguments, "label"),
                text(arguments, "priority"),
            )?;
            // A tool lease has no holder process, so its hold ttl is the kind's idle window: it
            // expires that long after the last poll unless the caller polls it again.
            let idle = service::queues(&store, Some(&who.kind), now)?
                .first()
                .map_or(queue::DEFAULT_IDLE_MS, |queue| queue.idle_window);
            let request = spec::join_request(
                &who,
                seconds(arguments, "wait_ttl", spec::TOOL_WAIT_TTL_SECS)?,
                seconds(arguments, "hold_ttl", idle / 1000)?,
            );
            let entered = service::enter(&store, &who.kind, &request, now)?;
            let (lease, standing) = entered.value;
            (lease, standing, entered.queue, entered.finished)
        }
    };
    record(app, agent, arguments, &finished)?;
    structured(&wg_json::to_value(&view::acquired_document(
        &lease, &standing, &queue, now,
    )))
}

fn release(app: &mut App, agent: &Agent, arguments: &Map<String, Value>) -> Result<Value, WgError> {
    let lease = text(arguments, "lease").ok_or_else(|| WgError::validation("lease is required"))?;
    kind_of_lease(&lease)?;
    let left = service::leave(&store(app), &lease, service::now_ms())?;
    record(app, agent, arguments, &left.finished)?;
    let own = left
        .finished
        .iter()
        .find(|done| done.lease == lease)
        .ok_or_else(|| WgError::workgraph(format!("lease {lease} was not released")))?;
    structured(&wg_json::to_value(&json!(view::released_document(own))))
}
