//! The oversight feature (`workgraph ps`): the agent processes on this machine, with how long they
//! have been idle, the GPU-lock queue, free disk, and the problems to look at.
//!
//! * [`spec`] (Pure): the rules: which processes are agents, the stdin-reader test, CPU tracking,
//!   the GPU queue format, the problem flags and the report;
//! * [`service`] (Shell): the process table, the drives, the queue directory and the saved tracks;
//! * [`cli`], [`mcp`] and [`http`]: the three front ends, each one call to [`service::sample`].
//!
//! The feature exports [`FEATURE`]; the binary collects it into its ordered feature list.

pub mod cli;
pub mod http;
pub mod mcp;
pub mod service;
pub mod spec;

use wg_runtime::Feature;

/// The oversight feature: its `ps` command, its route and its MCP tool.
pub static FEATURE: Feature = Feature {
    name: "oversight",
    cli: &[cli::GROUP],
    routes: &[http::GROUP],
    tools: mcp::TOOLS,
    resources: &[],
    jobs: &[],
    maintenance: &[],
};
