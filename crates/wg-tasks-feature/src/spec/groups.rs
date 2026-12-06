//! `task group-convert` (WG-6402): turns the existing parents of a workspace into groups. A parent
//! that holds work (`ready`, `claimed`, `running`, awaiting or failed) is skipped, since a group
//! holds no work; its owner moves it to backlog first. The report lists what would convert and
//! which groups would close at once, and a dry run changes nothing.

use wg_json::{Value, dict};
use wg_model::stamp::Stamp;
use wg_model::{Decision, Task, Write};
use wg_rows::task_world_sql::TaskWorld;
use wg_tasks::groups::{GROUP_STATUSES, derive, is_group, with_group_flag};
use wg_tasks::transition::{Applied, refresh_group};
use wg_types::{Id, Permission, WgError};

/// One parent the conversion looks at.
struct Candidate<'a> {
    task: &'a Task,
    /// Why it is skipped, when it is.
    skip: Option<String>,
}

/// The report of a conversion: what converts, what is skipped and what closes.
fn report_row(task: &Task, closes: bool) -> Value {
    dict!({
        "key": Value::Str(task.key.to_string().into()),
        "title": Value::Str(task.title.clone().into()),
        "status": Value::Str(task.status.as_str().into()),
        "closes": Value::Bool(closes),
    })
}

/// `task group-convert`: converts every workspace parent that is not a group yet. A parent in a
/// work status is reported as skipped; the others become groups and, when their children are all
/// closed, are accepted by the same derivation a child change runs. A dry run writes nothing.
pub fn group_convert(
    world: &TaskWorld,
    stamp: &Stamp,
    workspace: Id,
    dry_run: bool,
) -> Result<Decision<Value>, WgError> {
    stamp.require(&[Permission::TaskWrite])?;
    let tasks = &world.tasks;
    let mut parents: Vec<&Task> = tasks
        .tasks
        .values()
        .filter(|task| task.workspace_id == workspace && !is_group(task))
        .filter(|task| {
            tasks
                .tasks
                .values()
                .any(|child| child.parent_id == Some(task.id))
        })
        .collect();
    parents.sort_by_key(|task| task.number);
    let candidates: Vec<Candidate<'_>> = parents
        .into_iter()
        .map(|task| Candidate {
            task,
            skip: (!GROUP_STATUSES.contains(&task.status)).then(|| {
                format!(
                    "holds work in status {}; move it to backlog first",
                    task.status
                )
            }),
        })
        .collect();

    let mut skipped: Vec<Value> = Vec::new();
    let mut converted: Vec<Value> = Vec::new();
    let mut closed: Vec<Value> = Vec::new();
    let mut decision = Decision::new(());
    let mut state = tasks.clone();
    let mut ids = stamp.ids();
    for candidate in &candidates {
        if let Some(reason) = &candidate.skip {
            skipped.push(dict!({
                "key": Value::Str(candidate.task.key.to_string().into()),
                "reason": Value::Str(reason.clone().into()),
            }));
            continue;
        }
        let closes = derive(&state, candidate.task.id).is_some_and(|found| found.closed);
        converted.push(report_row(candidate.task, closes));
        if dry_run {
            continue;
        }
        let current = state
            .task(candidate.task.id)
            .ok_or_else(|| WgError::workgraph("the parent vanished"))?;
        let flagged = Task {
            metadata: with_group_flag(&current.metadata, true),
            version: current.version + 1,
            updated_at: stamp.at,
            ..current.clone()
        };
        decision = decision.write(Write::update(flagged.clone()));
        state = state.apply_all(std::iter::once(&Write::update(flagged)));
        let step = refresh_group(
            Applied {
                decision: Decision::new(()),
                ids,
                tasks: state,
            },
            &world.stacks,
            stamp,
            candidate.task.id,
            None,
        )?;
        ids = step.ids;
        state = step.tasks;
        if state
            .task(candidate.task.id)
            .is_some_and(|task| task.status == wg_types::TaskStatus::Accepted)
        {
            closed.push(Value::Str(candidate.task.key.to_string().into()));
        }
        decision = decision.then(step.decision);
    }
    let reply = dict!({
        "dry_run": Value::Bool(dry_run),
        "convert": Value::List(converted),
        "skipped": Value::List(skipped),
        "closed": Value::List(closed),
    });
    Ok(decision.with_reply(reply))
}
