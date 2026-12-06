//! `task group-convert` (WG-6402): turns the existing parents of a workspace into groups. A parent
//! that holds work (`ready`, `claimed`, `running`, awaiting or failed) is skipped, since a group
//! holds no work; its owner moves it to backlog first. The report lists what would convert and
//! which groups would close at once, and a dry run changes nothing. Only the parents the scope
//! names are looked at: `--task`, `--tag`, `--project` and `--under` narrow the set, and a
//! conversion over the whole workspace needs `--all`.

use wg_json::{Value, dict};
use wg_model::stamp::Stamp;
use wg_model::{Decision, Task, TaskSlice, Write};
use wg_registry::resolve;
use wg_rows::task_world_sql::TaskWorld;
use wg_tasks::groups::{GROUP_STATUSES, derive, is_group, rollup_text, with_group_flag};
use wg_tasks::hierarchy::descendants;
use wg_tasks::transition::{Applied, refresh_group};
use wg_types::{Id, Permission, WgError};

/// Which parents a conversion looks at. The filters combine: a parent is in scope when it matches
/// every filter given. `all` converts the whole workspace and cannot be combined with the others.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupScope {
    /// Keys of the parents to convert. Empty means no key filter.
    pub keys: Vec<String>,
    /// Tags a parent must all carry.
    pub tags: Vec<String>,
    /// A project reference a parent must belong to.
    pub project: Option<String>,
    /// A key whose subtree the parents must belong to, the key itself included.
    pub under: Option<String>,
    /// Every parent in the workspace.
    pub all: bool,
}

impl GroupScope {
    /// Whether no filter and no `all` was given, which a conversion refuses.
    #[must_use]
    pub fn is_unscoped(&self) -> bool {
        !self.all
            && self.keys.is_empty()
            && self.tags.is_empty()
            && self.project.is_none()
            && self.under.is_none()
    }
}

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
    scope: &GroupScope,
    dry_run: bool,
) -> Result<Decision<Value>, WgError> {
    stamp.require(&[Permission::TaskWrite])?;
    let tasks = &world.tasks;
    if scope.is_unscoped() {
        return Err(WgError::validation(
            "give --task, --tag, --project, --under or --all to choose the parents to convert",
        ));
    }
    let wanted_keys = scope
        .keys
        .iter()
        .map(|key| resolve::task(tasks, Some(workspace), key).map(|task| task.id))
        .collect::<Result<Vec<Id>, WgError>>()?;
    let project = scope
        .project
        .as_deref()
        .filter(|reference| !reference.is_empty())
        .map(|reference| resolve::project(&tasks.registry, workspace, reference).map(|p| p.id))
        .transpose()?;
    let subtree: Option<Vec<Id>> = scope
        .under
        .as_deref()
        .filter(|reference| !reference.is_empty())
        .map(|reference| {
            let root = resolve::task(tasks, Some(workspace), reference)?;
            let mut ids = vec![root.id];
            ids.extend(descendants(tasks, root.id).into_iter().map(|task| task.id));
            Ok::<Vec<Id>, WgError>(ids)
        })
        .transpose()?;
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
        .filter(|task| wanted_keys.is_empty() || wanted_keys.contains(&task.id))
        .filter(|task| {
            scope
                .tags
                .iter()
                .all(|tag| tasks.tags_of(task.id).any(|have| have == tag))
        })
        .filter(|task| project.is_none_or(|id| tasks.task_projects.contains_key(&(task.id, id))))
        .filter(|task| subtree.as_ref().is_none_or(|ids| ids.contains(&task.id)))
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
    for id in &wanted_keys {
        if !candidates.iter().any(|candidate| candidate.task.id == *id) {
            let key = tasks
                .task(*id)
                .map_or_else(String::new, |task| task.key.to_string());
            skipped.push(dict!({
                "key": Value::Str(key.into()),
                "reason": Value::Str("not a parent to convert: no children, already a group, or outside the other filters".to_owned().into()),
            }));
        }
    }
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

/// The rollup of every group in `workspace`, `n/m accepted` by key, for the task list.
#[must_use]
pub fn group_rollups(tasks: &TaskSlice, workspace: Id) -> Vec<(String, String)> {
    tasks
        .tasks
        .values()
        .filter(|task| task.workspace_id == workspace && is_group(task))
        .filter_map(|task| {
            derive(tasks, task.id).map(|state| (task.key.to_string(), rollup_text(&state)))
        })
        .collect()
}
