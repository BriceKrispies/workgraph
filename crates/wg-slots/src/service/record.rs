//! Writes the wait and hold time of tickets that left a queue to the tasks they name, as numeric
//! task metrics (`slot_wait_secs`, `slot_hold_secs`), one round per lease. `workgraph task metrics
//! series --metric 'slot_*'` and the `task_metrics_series` tool read them back.

use serde_json::json;
use wg_metrics::service::{Recording, record};
use wg_runtime::{App, RequestContext};

use crate::spec::queue::Finished;

/// The metric names written for each lease.
pub const WAIT_METRIC: &str = "slot_wait_secs";
pub const HOLD_METRIC: &str = "slot_hold_secs";

/// Records every ticket of `finished` that names a task. A ticket whose task is unknown, or one
/// the caller may not write to, is not recorded; the first such problem is returned as a warning
/// line so the caller can print it, and the queue is not affected.
pub fn record_finished(
    app: &mut App,
    context: &RequestContext,
    workspace: Option<&str>,
    finished: &[Finished],
) -> Vec<String> {
    let mut warnings = Vec::new();
    for done in finished {
        let Some(task) = done.task.as_deref() else {
            continue;
        };
        #[allow(clippy::cast_precision_loss)]
        let values = json!({
            WAIT_METRIC: {"value": done.wait_ms as f64 / 1000.0, "unit": "s"},
            HOLD_METRIC: {"value": done.hold_ms as f64 / 1000.0, "unit": "s"},
        });
        let source = format!(
            "workgraph slot ({}, {} priority)",
            done.outcome.as_str(),
            done.priority.as_str()
        );
        let recording = Recording {
            task,
            round: &done.lease,
            seq: i64::try_from(done.seq).unwrap_or(i64::MAX),
            values: &values,
            source: Some(&source),
        };
        if let Err(err) = record(app, context, workspace, &recording) {
            warnings.push(format!(
                "slot {}: its wait and hold times were not recorded on {task}: {}",
                done.lease, err.message
            ));
        }
    }
    warnings
}
