//! Applying a status change to a task. Mirrors `_transition`, `_refresh_dependents` and
//! `_refresh_blocked_state` in `core/services/tasks.py`: the dependency gate, the lifecycle
//! check, the timestamps and claim fields a status sets, the version bump, and the events
//! (`task.status_changed`, then `task.reopened` and `task.became_ready` caused by it), followed by
//! the refresh of the tasks that wait on a task that was accepted, cancelled or reopened.
//!
//! The functions take the slice the change starts from and return a [`Decision`] with the writes
//! and events, the ids still free, and the slice after the writes, so a caller can chain the next
//! change onto it.

use serde_json::{Map, Value};
use wg_model::Task;
use wg_model::event::{EventDraft, EventPayload, TaskKeyed, TaskReopened, TaskStatusChanged};
use wg_model::slice::StackSlice;
use wg_model::stamp::{IdSeq, Stamp};
use wg_model::{Decision, TaskSlice, Write};
use wg_types::{Id, TaskStatus, WgError};

use crate::deps::{
    BLOCKED_BY_DEPENDENCIES, CLAIMABLE_DEPENDENCY_STATUSES, DEPENDENCY_SATISFIED_STATUSES,
};
use crate::groups::{CANCELLED_REASON_KEY, check_group_status, derive, is_group, rollup_text};
use crate::lifecycle::{LAND_REVIEW_SOURCES, check_delivered_close, check_task_transition};
use crate::promote::{Gated, dependency_gate_in, dependents, refresh_blocked_state};
use wg_types::pyval::truthy;

/// How a status change is requested.
#[derive(Debug, Clone, Copy, Default)]
pub struct Change<'a> {
    pub reason: Option<&'a str>,
    /// The acceptance service's flag: entering `accepted` is allowed.
    pub privileged: bool,
    /// A delivered close (`task close-delivered`): `accepted` from backlog, blocked or ready, under
    /// [`check_delivered_close`] instead of the ordinary lifecycle table.
    pub delivered: bool,
    /// A tracker-driven close.
    pub tracker: bool,
    /// A manual claim: blockers awaiting review or verification satisfy the dependency gate.
    pub claimable: bool,
    /// The event that caused the change (`ctx.caused_by`).
    pub caused_by: Option<Id>,
    /// The `attempt_id` key of the status event (`extra={"attempt_id": ...}`): absent, or written
    /// as the id or as null.
    pub attempt_id: Option<Option<Id>>,
    /// The `run_id` key of the status event (`extra={"run_id": ...}`), the same way.
    pub run_id: Option<Option<Id>>,
    /// Work landed on the integration branch: a task in one of `LAND_REVIEW_SOURCES` moves
    /// straight to `awaiting_review`, with no dependency gate and no step through `claimed`.
    /// Ignored for any other change.
    pub landed: bool,
    /// Further keys of the status event (`extra=` in Python), merged after the standard keys.
    pub extra: Option<&'a wg_model::entity::JsonObject>,
    /// A status a group takes from its children (WG-6402): the lifecycle table is not consulted,
    /// since a group is derived rather than moved by hand.
    pub derived: bool,
}

/// What a status change produced: the changes, the ids still free and the slice afterwards.
#[derive(Debug, Clone)]
pub struct Applied {
    pub decision: Decision<()>,
    pub ids: IdSeq,
    pub tasks: TaskSlice,
}

fn missing(task_id: Id) -> WgError {
    WgError::not_found(format!("task {task_id} not found"))
}

/// The metadata with `key` set to `value`.
fn with_entry(metadata: &Map<String, Value>, key: &str, value: Value) -> Map<String, Value> {
    metadata
        .iter()
        .filter(|(name, _)| name.as_str() != key)
        .map(|(name, member)| (name.clone(), member.clone()))
        .chain(std::iter::once((key.to_owned(), value)))
        .collect()
}

/// The metadata without `key`.
fn without_entry(metadata: &Map<String, Value>, key: &str) -> Map<String, Value> {
    metadata
        .iter()
        .filter(|(name, _)| name.as_str() != key)
        .map(|(name, member)| (name.clone(), member.clone()))
        .collect()
}

/// The task as the change leaves it, before its events.
fn moved(
    task: &Task,
    metadata: Map<String, Value>,
    current: TaskStatus,
    target: TaskStatus,
    at: wg_types::Timestamp,
) -> Task {
    let metadata = if target != TaskStatus::Cancelled && metadata.contains_key(CANCELLED_REASON_KEY)
    {
        without_entry(&metadata, CANCELLED_REASON_KEY)
    } else {
        metadata
    };
    let holds_claim = matches!(target, TaskStatus::Claimed | TaskStatus::Running);
    let awaiting = matches!(
        target,
        TaskStatus::AwaitingVerification | TaskStatus::AwaitingReview
    );
    let accepted = target == TaskStatus::Accepted;
    let reopened = matches!(current, TaskStatus::Accepted | TaskStatus::Cancelled);
    Task {
        status: target,
        metadata: if target != TaskStatus::Blocked
            && metadata.get("blocked_reason").is_some_and(truthy)
        {
            without_entry(&metadata, "blocked_reason")
        } else {
            metadata
        },
        started_at: if holds_claim && task.started_at.is_none() {
            Some(at)
        } else {
            task.started_at
        },
        completed_at: if awaiting || (accepted && task.completed_at.is_none()) {
            Some(at)
        } else {
            task.completed_at
        },
        accepted_at: if reopened {
            None
        } else if accepted {
            Some(at)
        } else {
            task.accepted_at
        },
        claimed_by: if holds_claim {
            task.claimed_by.clone()
        } else {
            None
        },
        claim_expires_at: if holds_claim {
            task.claim_expires_at
        } else {
            None
        },
        version: task.version + 1,
        updated_at: at,
        ..task.clone()
    }
}

/// Moves `task_id` to `target` (`TaskService._transition`), then refreshes its dependents when
/// the change accepts or reopens it. A change to the status the task already has changes nothing
/// except the `blocked_reason` the gate may set.
pub fn transition(
    tasks: &TaskSlice,
    stacks: &StackSlice,
    stamp: &Stamp,
    ids: IdSeq,
    task_id: Id,
    target: TaskStatus,
    change: Change<'_>,
) -> Result<Applied, WgError> {
    let task = tasks.task(task_id).ok_or_else(|| missing(task_id))?;
    let current = task.status;
    check_group_status(task, target)?;
    let statuses = if change.claimable {
        CLAIMABLE_DEPENDENCY_STATUSES
    } else {
        DEPENDENCY_SATISFIED_STATUSES
    };
    let direct = change.landed
        && target == TaskStatus::AwaitingReview
        && LAND_REVIEW_SOURCES.contains(&current);
    let gated = if direct {
        Gated {
            target,
            reason: change
                .reason
                .filter(|text| !text.is_empty())
                .map(str::to_owned),
            blocked_by_dependencies: false,
        }
    } else {
        dependency_gate_in(tasks, stacks, task, target, change.reason, statuses)?
    };
    let requested = target;
    let target = gated.target;
    let metadata = if gated.blocked_by_dependencies {
        with_entry(
            &task.metadata,
            "blocked_reason",
            Value::String(BLOCKED_BY_DEPENDENCIES.to_owned()),
        )
    } else {
        task.metadata.clone()
    };
    let metadata = match gated.reason.as_deref() {
        Some(reason) if target == TaskStatus::Cancelled && !reason.trim().is_empty() => with_entry(
            &metadata,
            CANCELLED_REASON_KEY,
            Value::String(reason.to_owned()),
        ),
        _ => metadata,
    };
    if current == target {
        let decision = if metadata == task.metadata {
            Decision::new(())
        } else {
            Decision::new(()).write(Write::update(Task {
                metadata,
                ..task.clone()
            }))
        };
        return Ok(Applied {
            tasks: tasks.apply_all(decision.writes.iter()),
            decision,
            ids,
        });
    }
    if change.delivered {
        check_delivered_close(current, target)?;
    } else if !direct && !change.derived {
        // A ready request whose dependencies are open is parked as blocked. The lifecycle check
        // judges the requested status, so a proposed task admitted with open dependencies lands
        // blocked in one step instead of being refused as proposed -> blocked.
        let checked = if gated.blocked_by_dependencies {
            requested
        } else {
            target
        };
        check_task_transition(current, checked, change.privileged, change.tracker)?;
    }

    let next = moved(task, metadata, current, target, stamp.at);
    let reopened = matches!(current, TaskStatus::Accepted | TaskStatus::Cancelled);
    let workspace = Some(next.workspace_id);
    let (status_id, ids) = ids.next();
    let (reopened_id, ids) = if reopened {
        ids.next()
    } else {
        (status_id, ids)
    };
    let (ready_id, ids) = if target == TaskStatus::Ready {
        ids.next()
    } else {
        (status_id, ids)
    };
    let status_event = EventDraft::new(
        stamp,
        status_id,
        workspace,
        task_id,
        EventPayload::TaskStatusChanged(TaskStatusChanged {
            from: current,
            to: target,
            reason: gated.reason.clone(),
            version: next.version,
            attempt_id: change.attempt_id,
            run_id: change.run_id,
            extra: change.extra.cloned().unwrap_or_default(),
        }),
    );
    let status_event = match change.caused_by {
        Some(cause) => status_event.caused_by(cause),
        None => status_event,
    };
    let reopened_event = reopened.then(|| {
        EventDraft::new(
            stamp,
            reopened_id,
            workspace,
            task_id,
            EventPayload::TaskReopened(TaskReopened {
                from: current,
                to: target,
                reason: gated.reason.clone(),
            }),
        )
        .caused_by(status_id)
    });
    let ready_event = (target == TaskStatus::Ready).then(|| {
        EventDraft::new(
            stamp,
            ready_id,
            workspace,
            task_id,
            EventPayload::TaskBecameReady(TaskKeyed {
                key: next.key.clone(),
            }),
        )
        .caused_by(status_id)
    });
    let decision = std::iter::once(status_event)
        .chain(reopened_event)
        .chain(ready_event)
        .fold(
            Decision::new(()).write(Write::update(next)),
            Decision::event,
        );
    let applied = Applied {
        tasks: tasks.apply_all(decision.writes.iter()),
        decision,
        ids,
    };
    let applied = if DEPENDENCY_SATISFIED_STATUSES.contains(&current)
        || DEPENDENCY_SATISFIED_STATUSES.contains(&target)
    {
        refresh_dependents(applied, stacks, stamp, task_id, status_id)?
    } else {
        applied
    };
    match next_parent(&applied.tasks, task_id) {
        Some(parent) => refresh_group(applied, stacks, stamp, parent, Some(status_id)),
        None => Ok(applied),
    }
}

/// The parent of `task_id` when that parent is a group.
fn next_parent(tasks: &TaskSlice, task_id: Id) -> Option<Id> {
    let parent = tasks.task(task_id)?.parent_id?;
    tasks
        .task(parent)
        .filter(|group| is_group(group))
        .map(|group| group.id)
}

/// Brings a group in line with its children (WG-6402): accepted when every child is closed,
/// reopened to backlog when a child reopens. The change is a transition of the group, so its own
/// dependents and its own group are refreshed in turn, and the status event records the
/// derivation in `extra`.
pub fn refresh_group(
    start: Applied,
    stacks: &StackSlice,
    stamp: &Stamp,
    group_id: Id,
    caused_by: Option<Id>,
) -> Result<Applied, WgError> {
    let Some(group) = start.tasks.task(group_id).filter(|task| is_group(task)) else {
        return Ok(start);
    };
    let Some(state) = derive(&start.tasks, group_id) else {
        return Ok(start);
    };
    let target = if state.closed {
        TaskStatus::Accepted
    } else if group.status == TaskStatus::Accepted {
        TaskStatus::Backlog
    } else {
        return Ok(start);
    };
    if group.status == target {
        return Ok(start);
    }
    let reason = if state.closed {
        format!("group closed: all {} children are closed", state.children)
    } else {
        format!("group reopened: a child reopened ({})", rollup_text(&state))
    };
    let extra: wg_model::entity::JsonObject = [
        ("derived".to_owned(), Value::Bool(true)),
        ("children".to_owned(), Value::from(state.children)),
        ("accepted".to_owned(), Value::from(state.accepted)),
    ]
    .into_iter()
    .collect();
    let step = transition(
        &start.tasks,
        stacks,
        stamp,
        start.ids,
        group_id,
        target,
        Change {
            reason: Some(&reason),
            caused_by,
            derived: true,
            privileged: true,
            extra: Some(&extra),
            ..Change::default()
        },
    )?;
    Ok(Applied {
        decision: start.decision.then(step.decision),
        ids: step.ids,
        tasks: step.tasks,
    })
}

/// Refreshes every task that depends on `task_id` (`_refresh_dependents`), one after the other,
/// each seeing the changes of the ones before it.
pub fn refresh_dependents(
    start: Applied,
    stacks: &StackSlice,
    stamp: &Stamp,
    task_id: Id,
    caused_by: Id,
) -> Result<Applied, WgError> {
    let waiting: Vec<Id> = dependents(&start.tasks, task_id)
        .into_iter()
        .map(|task| task.id)
        .collect();
    waiting.into_iter().try_fold(start, |so_far, dependent| {
        refresh_one(so_far, stacks, stamp, dependent, caused_by)
    })
}

/// Refreshes one task whose dependencies changed (`_refresh_blocked_state`): a blocked task
/// parked by dependencies whose blockers are gone becomes ready, a ready task with blockers is
/// blocked again, any other task is left alone.
pub fn refresh_one(
    start: Applied,
    stacks: &StackSlice,
    stamp: &Stamp,
    task_id: Id,
    caused_by: Id,
) -> Result<Applied, WgError> {
    let Some(task) = start.tasks.task(task_id) else {
        return Ok(start);
    };
    let Some(refresh) = refresh_blocked_state(&start.tasks, stacks, task) else {
        return Ok(start);
    };
    let step = transition(
        &start.tasks,
        stacks,
        stamp,
        start.ids,
        task_id,
        refresh.target,
        Change {
            reason: Some(refresh.reason),
            caused_by: Some(caused_by),
            ..Change::default()
        },
    )?;
    Ok(Applied {
        decision: start.decision.then(step.decision),
        ids: step.ids,
        tasks: step.tasks,
    })
}
