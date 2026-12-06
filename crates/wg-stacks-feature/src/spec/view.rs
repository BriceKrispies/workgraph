//! The human views of the `stack` commands (`cli/commands/stacks.py`): the key-value block, tables
//! and notices a result prints, as functions of the result document and the console. Each returns
//! the text Python's `console` would write, line by line.

use serde_json::Value as Json;
use wg_iface::cli::args::{cell, get, items, opt, python, s, when};
use wg_json::Value;
use wg_render::Console;
use wg_types::pyval::prefix;

/// `short(value, n)`: the first `n` characters, or nothing when there is no value.
fn short(value: Option<&Value>, n: usize) -> String {
    prefix(&cell(value), n)
}

/// A JSON scalar as Python's `str()` shows it (`None` for null, `True`/`False` for booleans).
fn json_text(value: &Json) -> String {
    match value {
        Json::Null => "None".to_owned(),
        Json::Bool(true) => "True".to_owned(),
        Json::Bool(false) => "False".to_owned(),
        Json::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The strings of a JSON list, or none (`x or []`).
fn json_strings(value: Option<&Json>) -> Vec<String> {
    value
        .and_then(Json::as_array)
        .map(|members| {
            members
                .iter()
                .filter_map(Json::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Why a pending item cannot merge yet (WG-6280): the note the integration pass recorded, or, when
/// none is recorded yet, the command that records it. `None` when the item is not pending.
pub fn waiting_reason(item: &Value, parent_key: &str) -> Option<String> {
    if s(get(item, "state")) != "pending" {
        return None;
    }
    let recorded = opt(get(item, "detail"))
        .and_then(|text| serde_json::from_str::<Json>(&text).ok())
        .and_then(|parsed| {
            parsed
                .get(wg_stacks::queue::WAITING_KEY)
                .and_then(Json::as_str)
                .map(str::to_owned)
        });
    Some(recorded.unwrap_or_else(|| {
        format!(
            "{} is pending with no recorded reason yet; `workgraph stack integrate {parent_key}` records it",
            s(get(item, "task_key"))
        )
    }))
}

/// The detail cell of a stack item: its detail summary, plus the waiting note while the item is
/// pending (a note left by an earlier pass is not shown once the item has moved on).
fn item_detail_line(item: &Value, parent_key: &str) -> String {
    let summary = detail_summary(opt(get(item, "detail")).as_deref());
    let waiting = waiting_reason(item, parent_key);
    let mut parts: Vec<String> = Vec::new();
    if !summary.is_empty() {
        parts.push(summary);
    }
    if let Some(note) = waiting {
        parts.push(format!("waiting: {note}"));
    }
    parts.extend(
        stale_notes(item)
            .into_iter()
            .map(|note| format!("not merged: {note}")),
    );
    parts.join("; ")
}

/// The stale-head notes of an item: why a recorded head is not merged because its attempt branch
/// moved on (`wg_stacks::queue::STALE_KEY`).
fn stale_notes(item: &Value) -> Vec<String> {
    opt(get(item, "detail"))
        .and_then(|text| serde_json::from_str::<Json>(&text).ok())
        .and_then(|parsed| {
            parsed
                .get(wg_stacks::queue::STALE_KEY)
                .and_then(Json::as_object)
                .map(|notes| {
                    notes
                        .values()
                        .filter_map(Json::as_str)
                        .map(str::to_owned)
                        .collect()
                })
        })
        .unwrap_or_default()
}

/// The recorded head of an item in each repository, with the attempt branch's tip when that branch
/// now points elsewhere.
fn item_head_line(item: &Value) -> String {
    items(get(item, "recorded_heads"))
        .iter()
        .map(|row| {
            let repository = s(get(row, "repository"));
            let head = s(get(row, "head"));
            let shown = short(get(row, "head"), 12);
            match (opt(get(row, "branch")), opt(get(row, "tip"))) {
                (Some(branch), Some(tip)) if tip != head => {
                    format!(
                        "{repository} {shown} (branch {branch} now at {})",
                        prefix(&tip, 12)
                    )
                }
                _ => format!("{repository} {shown}"),
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// `_detail_summary`: one line for an item's detail, naming its conflicting paths and its ejection
/// when it has either. A detail that is not a JSON object is shown as it is.
#[must_use]
pub fn detail_summary(text: Option<&str>) -> String {
    let text = text.unwrap_or_default();
    if text.is_empty() {
        return String::new();
    }
    let parsed: Json = match serde_json::from_str(text) {
        Ok(parsed) => parsed,
        Err(_) => return text.to_owned(),
    };
    let Some(detail) = parsed.as_object() else {
        return text.to_owned();
    };
    let conflicts = detail
        .get("conflicts")
        .and_then(Json::as_object)
        .into_iter()
        .flatten()
        .map(|(repository, conflict)| {
            let paths = json_strings(conflict.get("paths")).join(", ");
            let paths = if paths.is_empty() {
                "no paths reported".to_owned()
            } else {
                paths
            };
            format!("conflict in {repository}: {paths}")
        });
    let ejection = detail
        .get("ejection")
        .and_then(Json::as_object)
        .filter(|ejection| !ejection.is_empty())
        .map(|ejection| {
            let failed = json_strings(ejection.get("failed_checks")).join(", ");
            let position = ejection
                .get("position")
                .map_or_else(|| "None".to_owned(), json_text);
            format!("ejected at position {position}: {failed}")
        });
    conflicts
        .chain(ejection)
        .collect::<Vec<String>>()
        .join("; ")
}

/// `_render_stack`: the stack's key-value block, its repositories, its items, and the notice of a
/// verified stack.
#[must_use]
pub fn stack_view(console: &Console, stack: &Value) -> String {
    let parent_key = s(get(stack, "parent_key"));
    let title = format!("stack {parent_key}");
    let status = s(get(stack, "status"));
    let id = s(get(stack, "id"));
    let parent_title = s(get(stack, "parent_title"));
    let key_block = console
        .kv(
            &[
                ("parent", Some(parent_key.as_str())),
                ("title", Some(parent_title.as_str())),
                ("status", Some(status.as_str())),
                ("id", Some(id.as_str())),
            ],
            Some(&title),
        )
        .text;
    let repositories: Vec<Vec<String>> = items(get(stack, "repositories"))
        .iter()
        .map(|row| {
            vec![
                s(get(row, "repository_name")),
                short(get(row, "base_sha"), 12),
                s(get(row, "integration_branch")),
                short(get(row, "integration_tip"), 12),
            ]
        })
        .collect();
    let repository_table = console
        .table(
            &repositories,
            &["repository", "base", "integration branch", "tip"],
            None,
        )
        .text;
    let stack_items = items(get(stack, "items"));
    let rows: Vec<Vec<String>> = stack_items
        .iter()
        .map(|item| {
            let merge_order = match get(item, "merge_order") {
                None | Some(Value::Null | Value::Int(0)) => String::new(),
                Some(order) => python(order),
            };
            vec![
                merge_order,
                s(get(item, "task_key")),
                s(get(item, "state")),
                item_head_line(item),
                item_detail_line(item, &parent_key),
                s(get(item, "task_title")),
            ]
        })
        .collect();
    let item_table = console
        .table(
            &rows,
            &["merge order", "task", "state", "head", "detail", "title"],
            None,
        )
        .text;
    let unfinished: Vec<String> = stack_items
        .iter()
        .filter(|item| s(get(item, "state")) != "verified")
        .map(|item| format!("{} ({})", s(get(item, "task_key")), s(get(item, "state"))))
        .collect();
    let notice = match (status == "verified", unfinished.is_empty()) {
        (false, _) => String::new(),
        (true, true) => console
            .print(&format!(
                "Verified on the integration tip. Land it with: workgraph task accept {parent_key}"
            ))
            .text,
        (true, false) => console
            .print(&format!(
                "Verified on the integration tip. Landing releases the unverified children from the stack ({}) and lands the rest. Land it with: workgraph task accept {parent_key}",
                unfinished.join(", ")
            ))
            .text,
    };
    [key_block, repository_table, item_table, notice].concat()
}

/// `_event_summary`: the event's fields that carry a value, as `key=value`.
fn event_summary(event: &Value) -> String {
    const KEYS: [&str; 8] = [
        "task_key",
        "from",
        "to",
        "position",
        "passed",
        "run_id",
        "verification_run_id",
        "failed_checks",
    ];
    let data = get(event, "data");
    KEYS.iter()
        .filter_map(|key| {
            let value = data.and_then(|data| get(data, key))?;
            let empty = match value {
                Value::Null => true,
                Value::List(members) => members.is_empty(),
                Value::Dict(entries) => entries.is_empty(),
                other => python(other).is_empty(),
            };
            (!empty).then(|| format!("{key}={}", python(value)))
        })
        .collect::<Vec<String>>()
        .join(", ")
}

/// `_render_history`: the stack's events in order.
#[must_use]
pub fn history_view(console: &Console, events: &Value) -> String {
    let rows: Vec<Vec<String>> = items(Some(events))
        .iter()
        .map(|event| {
            vec![
                s(get(event, "seq")),
                when(get(event, "occurred_at")),
                s(get(event, "event_type")),
                event_summary(event),
            ]
        })
        .collect();
    console
        .table(&rows, &["seq", "time", "event", "detail"], None)
        .text
}

/// `_render_integration`: one row per repository's integration job.
#[must_use]
pub fn integration_view(console: &Console, out: &Value) -> String {
    let rows: Vec<Vec<String>> = items(get(out, "jobs"))
        .iter()
        .map(|job| vec![s(get(job, "repository")), s(get(job, "job_id"))])
        .collect();
    console
        .table(&rows, &["repository", "integration job"], None)
        .text
}

/// `_render_verification`: the stack and its verification job.
#[must_use]
pub fn verification_view(console: &Console, out: &Value) -> String {
    let rows = vec![vec![s(get(out, "stack")), s(get(out, "job_id"))]];
    console
        .table(&rows, &["stack", "verification job"], None)
        .text
}

/// The `stack list` table: one row per stack.
#[must_use]
pub fn list_view(console: &Console, stacks: &Value) -> String {
    let listed = items(Some(stacks));
    let rows: Vec<Vec<String>> = listed
        .iter()
        .map(|stack| {
            vec![
                s(get(stack, "parent_key")),
                s(get(stack, "status")),
                items(get(stack, "repositories")).len().to_string(),
                items(get(stack, "items")).len().to_string(),
                s(get(stack, "parent_title")),
            ]
        })
        .collect();
    let table = console
        .table(
            &rows,
            &["parent", "status", "repositories", "tasks", "title"],
            None,
        )
        .text;
    // Each waiting child of each stack, with its reason (WG-6280).
    let notes: Vec<String> = listed
        .iter()
        .flat_map(|stack| {
            let parent_key = s(get(stack, "parent_key"));
            items(get(stack, "items"))
                .iter()
                .filter_map(|item| waiting_reason(item, &parent_key))
                .map(|reason| {
                    console
                        .print(&format!("waiting: {parent_key}: {reason}"))
                        .text
                })
                .collect::<Vec<_>>()
        })
        .collect();
    [table, notes.concat()].concat()
}

#[cfg(test)]
mod waiting_tests {
    use super::waiting_reason;
    use serde_json::json;
    use wg_json::to_value;

    /// WG-6280: a pending child names its reason in `stack list`/`show`, and says how to record one
    /// when no pass has recorded it yet; a child that has moved on shows no reason.
    #[test]
    fn pending_children_show_a_reason_and_others_do_not() {
        let recorded = to_value(&json!({"task_key": "WG-7", "state": "pending",
            "detail": "{\"waiting\": \"WG-7 has no succeeded head\"}"}));
        assert_eq!(
            waiting_reason(&recorded, "WG-6").as_deref(),
            Some("WG-7 has no succeeded head")
        );
        let unrecorded = to_value(&json!({"task_key": "WG-8", "state": "pending", "detail": null}));
        let reason = waiting_reason(&unrecorded, "WG-6").expect("pending has a reason");
        assert!(reason.contains("WG-8 is pending"), "{reason}");
        assert!(
            reason.contains("workgraph stack integrate WG-6"),
            "{reason}"
        );
        let merged = to_value(&json!({"task_key": "WG-9", "state": "merged", "detail": null}));
        assert_eq!(waiting_reason(&merged, "WG-6"), None);
    }
}
