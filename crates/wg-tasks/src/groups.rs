//! Group tasks (WG-6402). A group is a parent task flagged with `metadata.group`. It holds no
//! work of its own: it cannot be claimed, run or given attempts, and its status is derived from
//! its direct children. It is `accepted` once every child is accepted or cancelled with a reason,
//! and it reopens to `backlog` when a child reopens. Dependents of a group wait for it like for any
//! other task, so they unblock when the group closes.

use serde_json::{Map, Value};
use wg_model::{Task, TaskSlice};
use wg_types::pyval::truthy;
use wg_types::{Id, TaskStatus, WgError};

/// The metadata key that flags a task as a group.
pub const GROUP_KEY: &str = "group";

/// The metadata key that holds why a task was cancelled. A cancelled child counts as closed only
/// when this is set.
pub const CANCELLED_REASON_KEY: &str = "cancelled_reason";

/// The statuses a group may hold. Work statuses (`ready`, `claimed`, `running` and the awaiting
/// and failed states) are refused, so a group never sits in the ready queue or takes a claim.
pub const GROUP_STATUSES: &[TaskStatus] = &[
    TaskStatus::Backlog,
    TaskStatus::Accepted,
    TaskStatus::Cancelled,
];

/// Whether `task` is a group.
pub fn is_group(task: &Task) -> bool {
    task.metadata.get(GROUP_KEY).is_some_and(truthy)
}

/// Refuses `action` on a group, with the reason in the error.
pub fn refuse_group_work(task: &Task, action: &str) -> Result<(), WgError> {
    if is_group(task) {
        return Err(WgError::invalid_transition(format!(
            "task {} is a group; a group holds no work of its own and cannot {action}",
            task.key
        ))
        .detail("group", true)
        .detail("status", task.status.as_str()));
    }
    Ok(())
}

/// The metadata with the group flag set or cleared.
pub fn with_group_flag(metadata: &Map<String, Value>, group: bool) -> Map<String, Value> {
    let mut next = metadata.clone();
    if group {
        next.insert(GROUP_KEY.to_owned(), Value::Bool(true));
    } else {
        next.remove(GROUP_KEY);
    }
    next
}

/// Whether a child counts as closed for its group: accepted, or cancelled with a reason.
pub fn child_closed(child: &Task) -> bool {
    match child.status {
        TaskStatus::Accepted => true,
        TaskStatus::Cancelled => child
            .metadata
            .get(CANCELLED_REASON_KEY)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty()),
        _ => false,
    }
}

/// The derived state of a group from its direct children.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupState {
    /// Every child is closed, and there is at least one child.
    pub closed: bool,
    pub children: usize,
    pub accepted: usize,
}

/// The derived state of `group_id`, or `None` when it has no children (nothing to derive from).
pub fn derive(tasks: &TaskSlice, group_id: Id) -> Option<GroupState> {
    let children: Vec<&Task> = tasks
        .tasks
        .values()
        .filter(|task| task.parent_id == Some(group_id))
        .collect();
    if children.is_empty() {
        return None;
    }
    Some(GroupState {
        closed: children.iter().all(|child| child_closed(child)),
        children: children.len(),
        accepted: children
            .iter()
            .filter(|child| child.status == TaskStatus::Accepted)
            .count(),
    })
}

/// The rollup text of a group, `n/m accepted`.
pub fn rollup_text(state: &GroupState) -> String {
    format!("{}/{} accepted", state.accepted, state.children)
}

/// The task's own refusals for a status it may not hold as a group.
pub fn check_group_status(task: &Task, target: TaskStatus) -> Result<(), WgError> {
    if is_group(task) && !GROUP_STATUSES.contains(&target) {
        return Err(WgError::invalid_transition(format!(
            "task {} is a group; a group cannot be {target}, only backlog, accepted or cancelled",
            task.key
        ))
        .detail("group", true)
        .detail("to", target.as_str()));
    }
    Ok(())
}
