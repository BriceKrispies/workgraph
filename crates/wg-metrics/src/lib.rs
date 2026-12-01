//! The metrics feature: numeric values a task records for a round (judge scores, timings, GPU
//! milliseconds) and their series across rounds.
//!
//! The rows live in `task_metrics` (migration `0012`): one row per recorded value, append-only, so
//! a value recorded again for the same (task, round, metric) keeps its history and the newest row
//! is the current value. The layers follow the other features:
//!
//! * [`spec`] (Pure): the value parsing and validation, the glob filter, the statements, the series
//!   table and its JSON and human views;
//! * [`service`] (Shell): `record` and `series` over `&mut App`, the load-decide-apply glue;
//! * [`cli`] and [`mcp`] (Shell): `workgraph task metrics record|series` (dispatched from the `task`
//!   group) and the `task_metrics_record` and `task_metrics_series` tools.
//!
//! The feature exports [`FEATURE`]; the binaries collect it into their ordered feature lists.

pub mod cli;
pub mod mcp;
pub mod service;
pub mod spec;

use wg_runtime::Feature;

/// The metrics feature. It adds no `workgraph` command group of its own (the commands sit under
/// `task metrics`, dispatched by the task group), and it has no routes, resources or jobs.
pub static FEATURE: Feature = Feature {
    name: "metrics",
    cli: &[],
    routes: &[],
    tools: mcp::TOOLS,
    resources: &[],
    jobs: &[],
    maintenance: &[],
};
