//! What the slot commands print: the status text, the per-task wait and hold summary and the
//! documents the CLI and the MCP tools return.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::queue::{Finished, Outcome, Queue, Standing, status_json};

fn secs(ms: i64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let value = ms as f64 / 1000.0;
    (value * 10.0).round() / 10.0
}

/// The wait and hold time, per task, of the tickets in `history`: how many leases, the total and
/// the longest wait, the total and the longest hold, and how many ended by expiry. Tickets with no
/// task are summed under `"-"`. Rows are ordered by total hold time, longest first.
#[must_use]
pub fn stats_json(history: &[Finished]) -> Value {
    #[derive(Default)]
    struct Row {
        leases: u64,
        wait_total: i64,
        wait_max: i64,
        hold_total: i64,
        hold_max: i64,
        expired: u64,
    }
    let mut rows: BTreeMap<(String, String), Row> = BTreeMap::new();
    for done in history {
        let row = rows
            .entry((
                done.kind.clone(),
                done.task.clone().unwrap_or_else(|| String::from("-")),
            ))
            .or_default();
        row.leases += 1;
        row.wait_total += done.wait_ms;
        row.wait_max = row.wait_max.max(done.wait_ms);
        row.hold_total += done.hold_ms;
        row.hold_max = row.hold_max.max(done.hold_ms);
        if done.outcome != Outcome::Released {
            row.expired += 1;
        }
    }
    let mut ordered: Vec<_> = rows.into_iter().collect();
    ordered.sort_by(|a, b| b.1.hold_total.cmp(&a.1.hold_total).then(a.0.cmp(&b.0)));
    Value::Array(
        ordered
            .into_iter()
            .map(|((kind, task), row)| {
                json!({
                    "kind": kind,
                    "task": task,
                    "leases": row.leases,
                    "wait_total_secs": secs(row.wait_total),
                    "wait_max_secs": secs(row.wait_max),
                    "hold_total_secs": secs(row.hold_total),
                    "hold_max_secs": secs(row.hold_max),
                    "not_released": row.expired,
                })
            })
            .collect(),
    )
}

/// The status document: every queue, and the per-task summary of the finished leases.
#[must_use]
pub fn status_document(queues: &[Queue], history: &[Finished], now: i64) -> Value {
    json!({
        "slots": queues.iter().map(|queue| status_json(queue, now)).collect::<Vec<_>>(),
        "stats": stats_json(history),
    })
}

fn who(row: &Value) -> String {
    let task = row["task"].as_str().unwrap_or("-");
    let label = row["label"].as_str().unwrap_or("");
    if label.is_empty() {
        task.to_owned()
    } else {
        format!("{task}  {label}")
    }
}

/// What a holder's command has been doing: CPU time and output, and how long each has been still.
fn activity_text(row: &Value) -> String {
    if row["cpu_secs"].is_null() && row["output_bytes"].is_null() {
        return String::new();
    }
    format!(
        "\n          cpu {}s (still {}s), output {} bytes (still {}s)",
        row["cpu_secs"], row["cpu_still_secs"], row["output_bytes"], row["output_still_secs"]
    )
}

/// The status document for people.
#[must_use]
pub fn status_text(document: &Value) -> String {
    let mut out = String::new();
    for slot in document["slots"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "{}: {} of {} in use\n",
            slot["kind"].as_str().unwrap_or("?"),
            slot["holders"].as_array().map_or(0, Vec::len),
            slot["capacity"]
        ));
        if let Some(idle) = slot["idle_window_secs"].as_f64() {
            out.push_str(&format!("  idle window {idle}s\n"));
        }
        if let Some(limit) = slot["hold_limit_secs"].as_f64() {
            out.push_str(&format!("  hold limit {limit}s\n"));
        }
        for row in slot["holders"].as_array().into_iter().flatten() {
            out.push_str(&format!(
                "  holds   {}  {}  held {}s{}{}, lease expires in {}s{}\n",
                row["lease"].as_str().unwrap_or("?"),
                who(row),
                row["hold_secs"],
                if row["overdue"] == true {
                    " (OVERDUE)"
                } else {
                    ""
                },
                if row["stale"] == true {
                    format!(" (STALE, idle {}s)", row["idle_secs"])
                } else {
                    String::new()
                },
                row["expires_in_secs"],
                activity_text(row)
            ));
            if let Some(program) = row["program"].as_str() {
                out.push_str(&format!("          runs {program}\n"));
            }
        }
        for row in slot["queue"].as_array().into_iter().flatten() {
            out.push_str(&format!(
                "  waits {} {}  {}  priority {}  waited {}s\n",
                row["position"],
                row["lease"].as_str().unwrap_or("?"),
                who(row),
                row["priority"].as_str().unwrap_or("normal"),
                row["wait_secs"]
            ));
        }
    }
    if document["slots"].as_array().is_none_or(Vec::is_empty) {
        out.push_str("no slot queue has been used yet\n");
    }
    let stats = document["stats"].as_array().cloned().unwrap_or_default();
    if !stats.is_empty() {
        out.push_str("\nfinished leases by task (longest hold first):\n");
        for row in stats.iter().take(10) {
            out.push_str(&format!(
                "  {}  {}  {} lease(s)  waited {}s (max {}s)  held {}s (max {}s)\n",
                row["kind"].as_str().unwrap_or("?"),
                row["task"].as_str().unwrap_or("-"),
                row["leases"],
                row["wait_total_secs"],
                row["wait_max_secs"],
                row["hold_total_secs"],
                row["hold_max_secs"]
            ));
        }
    }
    out
}

/// The document `acquire` and the `slot_acquire` tool return: the lease and where it stands.
#[must_use]
pub fn acquired_document(lease: &str, standing: &Standing, queue: &Queue, now: i64) -> Value {
    let (state, position) = match standing {
        Standing::Held => ("held", Value::Null),
        Standing::Waiting { position } => ("queued", json!(position)),
        Standing::Gone => ("gone", Value::Null),
    };
    let ticket = queue.tickets.iter().find(|ticket| ticket.lease == lease);
    json!({
        "lease": lease,
        "kind": queue.kind,
        "state": state,
        "position": position,
        "waited_secs": ticket.map(|ticket| secs(ticket.granted_at.unwrap_or(now) - ticket.enqueued_at)),
        "expires_in_secs": ticket.map(|ticket| {
            let ttl = if ticket.granted_at.is_some() { ticket.hold_ttl } else { ticket.wait_ttl };
            secs(ticket.heartbeat_at + ttl - now)
        }),
    })
}

/// The document `release` and the `slot_release` tool return.
#[must_use]
pub fn released_document(done: &Finished) -> Value {
    json!({
        "lease": done.lease,
        "kind": done.kind,
        "task": done.task,
        "waited_secs": secs(done.wait_ms),
        "held_secs": secs(done.hold_ms),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::queue::Priority;

    fn done(task: Option<&str>, wait: i64, hold: i64, outcome: Outcome) -> Finished {
        Finished {
            kind: String::from("heavy"),
            lease: String::from("heavy-1"),
            seq: 1,
            task: task.map(str::to_owned),
            label: String::new(),
            priority: Priority::Normal,
            outcome,
            enqueued_at: 0,
            left_at: wait + hold,
            wait_ms: wait,
            hold_ms: hold,
        }
    }

    #[test]
    fn stats_sum_wait_and_hold_per_task_longest_hold_first() {
        let history = [
            done(Some("WG-1"), 1_000, 10_000, Outcome::Released),
            done(Some("WG-1"), 3_000, 20_000, Outcome::Expired),
            done(Some("WG-2"), 0, 60_000, Outcome::Released),
            done(None, 500, 500, Outcome::Released),
        ];
        let stats = stats_json(&history);
        assert_eq!(stats[0]["task"], "WG-2");
        assert_eq!(stats[1]["task"], "WG-1");
        assert_eq!(stats[1]["leases"], 2);
        assert_eq!(stats[1]["wait_total_secs"], 4.0);
        assert_eq!(stats[1]["wait_max_secs"], 3.0);
        assert_eq!(stats[1]["hold_total_secs"], 30.0);
        assert_eq!(stats[1]["not_released"], 1);
        assert_eq!(stats[2]["task"], "-");
    }
}
