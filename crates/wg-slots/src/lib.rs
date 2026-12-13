//! The heavy-slot queue: a machine-wide FIFO that lets one build, test run or app run (or as many
//! as the capacity of its kind allows) hold the machine at a time. Agents join the queue and are
//! started in turn, instead of polling for running processes and giving up.
//!
//! * [`spec`] (Pure): the queue rules (join, grant, heartbeat, expiry, release), their stored
//!   form, the documents and text the commands print, and the options;
//! * [`service`] (Shell): the queue files and their lock, the clock, the heartbeat thread, the
//!   command `slot run` starts and the task metrics each finished lease writes;
//! * [`cli`] and [`mcp`] (Shell): `workgraph slot ...` and the `slot_status`, `slot_acquire` and
//!   `slot_release` tools.
//!
//! The feature exports [`FEATURE`]; the binaries collect it into their ordered feature lists.

pub mod cli;
pub mod mcp;
pub mod service;
pub mod spec;

use wg_runtime::Feature;

/// The slots feature: its `slot` command group and its MCP tools. It has no route, resource or job.
pub static FEATURE: Feature = Feature {
    name: "slots",
    cli: &[cli::GROUP],
    routes: &[],
    tools: mcp::TOOLS,
    resources: &[],
    jobs: &[],
    maintenance: &[],
};
