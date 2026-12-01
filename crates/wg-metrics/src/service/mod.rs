//! The metrics entry points of the application: `record` and `series`, behind `task metrics` and
//! the `task_metrics_*` tools. Each one resolves the workspace and the tasks, then hands the pure
//! functions of [`crate::spec`] what they need and applies the rows they return.

use std::collections::BTreeSet;

use serde_json::Value as Json;
use wg_json::Value;
use wg_model::Decision;
use wg_model::entity::Task;
use wg_registry::resolve;
use wg_runtime::{App, RequestContext};
use wg_store::Session;
use wg_types::{Id, Permission, WgError};

use crate::spec::{self, Selector, Series};

/// The arguments of one recording.
pub struct Recording<'a> {
    pub task: &'a str,
    pub round: &'a str,
    pub seq: i64,
    pub values: &'a Json,
    pub source: Option<&'a str>,
}

/// `record`: stores the values of one round against a task. Each metric is one appended row; the
/// earlier values of the same (task, round, metric) stay in the table as history.
pub fn record(
    app: &mut App,
    context: &RequestContext,
    workspace: Option<&str>,
    recording: &Recording<'_>,
) -> Result<Value, WgError> {
    let scope = app.workspace_or_all(workspace)?;
    let applied = app.runtime.decide_then(
        context,
        |session| session.task_world(scope, &[]),
        |world, stamp| {
            stamp.require(&[Permission::TaskWrite])?;
            let round = spec::round_label(recording.round)?;
            let seq = spec::check_seq(recording.seq)?;
            let source = spec::source_note(recording.source)?;
            let metrics = spec::parse_values(recording.values)?;
            let task: &Task = resolve::task(&world.tasks, scope, recording.task)?;
            let statements = spec::sql::record_statements(
                stamp,
                task.workspace_id,
                task.id,
                &round,
                seq,
                source.as_deref(),
                &metrics,
            );
            let out = spec::recorded_out(
                &task.key.to_string(),
                &round,
                seq,
                source.as_deref(),
                &metrics,
            );
            Ok(Decision::new((out, statements)))
        },
        |session, decision| {
            for statement in &decision.reply.1 {
                session.run(statement)?;
            }
            Ok(())
        },
    )?;
    Ok(applied.reply.0)
}

/// `series`: the current values of the selected tasks, one column per round in sequence order.
pub fn series(
    app: &mut App,
    context: &RequestContext,
    workspace: Option<&str>,
    selector: &Selector,
    metric: Option<&str>,
) -> Result<Series, WgError> {
    app.require_read(context)?;
    let scope = app.workspace_or_default(workspace)?;
    app.runtime.query(
        |session| read_series(session, scope, selector, metric),
        |series| Ok(series.clone()),
    )
}

/// The series of one workspace: the task names resolved, the stored values read and the table built.
fn read_series(
    session: &mut Session<'_>,
    scope: Id,
    selector: &Selector,
    metric: Option<&str>,
) -> Result<Series, WgError> {
    let world = session.task_world(Some(scope), &[])?;
    let selected = select_tasks(&world.tasks, Some(scope), selector)?;
    let samples = spec::sql::decode_samples(&session.rows(&spec::sql::samples_of(scope))?)?;
    Ok(spec::build_series(&samples, &selected, metric, &|id| {
        world
            .tasks
            .task(id)
            .map(|task| task.key.to_string())
            .unwrap_or_default()
    }))
}

/// The ids of the tasks a selector names, in the workspace `scope`.
fn select_tasks(
    slice: &wg_model::TaskSlice,
    scope: Option<Id>,
    selector: &Selector,
) -> Result<BTreeSet<Id>, WgError> {
    match selector {
        Selector::Parent(reference) => {
            let parent = resolve::task(slice, scope, reference)?.id;
            Ok(slice
                .tasks
                .values()
                .filter(|task| task.parent_id == Some(parent))
                .map(|task| task.id)
                .collect())
        }
        Selector::Tag(tag) => Ok(slice
            .tasks
            .values()
            .filter(|task| scope.is_none_or(|ws| task.workspace_id == ws))
            .filter(|task| slice.tags_of(task.id).any(|found| found == tag))
            .map(|task| task.id)
            .collect()),
        Selector::Tasks(references) => references
            .iter()
            .map(|reference| resolve::task(slice, scope, reference).map(|task| task.id))
            .collect(),
    }
}
