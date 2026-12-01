//! The metrics tools: `task_metrics_record` and `task_metrics_series`. Each runs the
//! [`crate::service`] entry point under the agent's identity and returns the same document as the
//! CLI `--json` output. [`TABLE`] names the tools; [`TOOLS`] is the feature's descriptor table.

use serde_json::{Map, Value};
use wg_iface::mcp::options::Agent;
use wg_iface::mcp::structured;
use wg_runtime::spec::text_param;
use wg_runtime::{App, RequestContext, ToolRun, agent_context};
use wg_types::WgError;

use crate::service::{self, Recording};
use crate::spec;

/// One tool body: the application, the agent's context, the workspace argument and the arguments.
pub type Body = fn(
    &mut App,
    &RequestContext,
    Option<&str>,
    &Map<String, Value>,
) -> Result<wg_json::Value, WgError>;

/// The tools of the feature, by name, with the body each one runs.
pub const TABLE: &[(&str, Body)] = &[
    ("task_metrics_record", record),
    ("task_metrics_series", series),
];

/// The feature's tool descriptor: one [`call`].
pub const TOOLS: &[ToolRun] = &[call];

/// Runs tool `name` for `agent`, or returns `None` when the tool is not a metrics tool.
pub fn call(
    app: &mut App,
    agent: &Agent,
    name: &str,
    arguments: &Value,
) -> Option<Result<Value, WgError>> {
    let (_, body) = TABLE.iter().find(|(tool, _)| *tool == name)?;
    let wanted = arguments.as_object().cloned().unwrap_or_default();
    Some(run(app, agent, &wanted, *body))
}

/// Builds the agent's context, runs `body` and shapes its document as structured output.
fn run(
    app: &mut App,
    agent: &Agent,
    arguments: &Map<String, Value>,
    body: Body,
) -> Result<Value, WgError> {
    let context = agent_context(&agent.name, Some(agent.permissions.clone()))?;
    let workspace = arguments.get("workspace").and_then(Value::as_str);
    structured(&body(app, &context, workspace, arguments)?)
}

fn optional_text(arguments: &Map<String, Value>, name: &str) -> Option<String> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn record(
    app: &mut App,
    context: &RequestContext,
    workspace: Option<&str>,
    arguments: &Map<String, Value>,
) -> Result<wg_json::Value, WgError> {
    let seq = arguments
        .get("seq")
        .and_then(Value::as_i64)
        .ok_or_else(|| WgError::validation("seq must be a whole number"))?;
    let values = arguments.get("values").cloned().unwrap_or(Value::Null);
    let source = optional_text(arguments, "source");
    service::record(
        app,
        context,
        workspace,
        &Recording {
            task: text_param(arguments, "task"),
            round: text_param(arguments, "round"),
            seq,
            values: &values,
            source: source.as_deref(),
        },
    )
}

fn series(
    app: &mut App,
    context: &RequestContext,
    workspace: Option<&str>,
    arguments: &Map<String, Value>,
) -> Result<wg_json::Value, WgError> {
    let tasks: Vec<String> = arguments
        .get("tasks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect();
    let selector = spec::selector(
        optional_text(arguments, "parent"),
        optional_text(arguments, "tag"),
        tasks,
    )?;
    let metric = optional_text(arguments, "metric");
    let series = service::series(app, context, workspace, &selector, metric.as_deref())?;
    Ok(spec::series_out(&series))
}
