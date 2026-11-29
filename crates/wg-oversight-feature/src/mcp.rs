//! The oversight tool `oversight_ps`: the same sample as `workgraph ps --json`, with the thresholds
//! and roots the arguments name.

use serde_json::Value;
use wg_iface::mcp::options::Agent;
use wg_iface::mcp::{require, structured, tool_permissions};
use wg_runtime::{App, ToolRun};
use wg_types::WgError;

use crate::service;
use crate::spec;

/// The feature's tool descriptor: one [`call`].
pub const TOOLS: &[ToolRun] = &[call];

/// Runs tool `name` for `agent`, or returns `None` when the tool is not `oversight_ps`.
pub fn call(
    app: &mut App,
    agent: &Agent,
    name: &str,
    arguments: &Value,
) -> Option<Result<Value, WgError>> {
    if name != "oversight_ps" {
        return None;
    }
    let needed = tool_permissions(name)?;
    let actor = format!("agent:{}", agent.name);
    if let Err(err) = require(&actor, &agent.permissions, needed) {
        return Some(Err(err));
    }
    Some(oversight_ps(app, arguments))
}

fn oversight_ps(app: &App, arguments: &Value) -> Result<Value, WgError> {
    let options = spec::options_from_json(arguments);
    let tracks = service::tracks_path(app.paths.data_dir().as_str());
    let sample = service::sample(&tracks, &options, service::now_unix())?;
    structured(&wg_json::to_value(&sample.document))
}
