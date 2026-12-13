//! The command groups implemented so far, one module per group (`commands/<group>.rs`).
//!
//! A group is implemented once it is in [`GROUPS`] or in a feature's `cli` table listed in
//! [`FEATURES`]; `tests/if01_cli.rs` derives its implemented list from both and compares each
//! group's clap command against `contracts/cli.json`. A top-level command or group that is not
//! implemented is a placeholder built from the snapshot (see `wg_iface::cli::tree`).

pub mod daemon;
pub mod job;
pub mod serve;
pub mod ui;
pub mod worker;

use wg_runtime::{CliGroup, CliRun, Feature};

/// What a handler receives: the global state, the command path below the root
/// (`["task", "list"]`) and the matches of the leaf command.
pub type Handler = CliRun;

/// One top-level command or group (the descriptor of `wg_runtime::feature`).
pub type Group = CliGroup;

/// The features of this binary, in the order their command groups are dispatched and listed as
/// implemented. A feature task adds its crate's `Feature` here.
pub const FEATURES: &[&Feature] = &[
    &wg_tasks_feature::FEATURE,
    &wg_decisions::FEATURE,
    &wg_metrics::FEATURE,
    &wg_experiments_feature::FEATURE,
    &wg_registry_feature::FEATURE,
    &wg_automation_feature::FEATURE,
    &wg_analytics_feature::FEATURE,
    &wg_git_feature::FEATURE,
    &wg_exec_feature::FEATURE,
    &wg_jobs_feature::FEATURE,
    &wg_trackers_feature::FEATURE,
    &wg_intel_feature::FEATURE,
    &wg_archive_feature::FEATURE,
    &wg_stacks_feature::FEATURE,
    &wg_events_feature::FEATURE,
    &wg_telemetry_feature::FEATURE,
    &wg_verify_feature::FEATURE,
    &wg_demo_feature::FEATURE,
    &wg_oversight_feature::FEATURE,
    &wg_slots::FEATURE,
];

/// The implemented groups that predate the feature descriptor, in CLI help order.
pub const GROUPS: &[Group] = &[
    serve::MCP,
    serve::SERVE,
    job::GROUP,
    ui::GROUP,
    worker::GROUP,
];

#[cfg(test)]
mod tests {
    use super::FEATURES;
    use wg_jobs::dispatch::unwired_kinds;
    use wg_runtime::HandlerRegistry;

    /// Every kind of Python's `HANDLERS` has a handler in the binary's registry, so the worker
    /// never dead-letters a job with "handler not ported".
    #[test]
    fn registry_covers_every_job_kind() {
        let registry = HandlerRegistry::from_features(FEATURES);
        let wired: Vec<String> = registry.handlers.keys().cloned().collect();
        assert_eq!(unwired_kinds(&wired), Vec::<&str>::new());
    }
}
