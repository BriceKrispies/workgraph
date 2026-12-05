//! WG-6243: `doctor` warns, naming the repositories, when stacks are auto-accepted and a repository
//! has no full check; a repository with every check in place gets a passing row.

#![allow(clippy::expect_used)]

use std::time::Duration;

use wg_registry_feature::spec::setup::{DoctorFacts, doctor_checks};

fn facts(unverified_repositories: Vec<String>) -> DoctorFacts {
    DoctorFacts {
        git: Some("git version 2".into()),
        current_revision: Some("r1".into()),
        head_revision: Some("r1".into()),
        integrity: "ok".into(),
        timed_out: Vec::new(),
        bound: Duration::from_secs(1),
        journal_mode: "wal".into(),
        config_problems: Vec::new(),
        config_file: "config.toml".into(),
        api_token_exists: true,
        api_token_file: "api-token".into(),
        languages: vec!["rust".into()],
        llm: Vec::new(),
        agents: Vec::new(),
        execution_enabled: false,
        live_workers: 0,
        dead_jobs: 0,
        spooled_events: 0,
        event_projections: None,
        unverified_repositories,
    }
}

fn row<'a>(
    checks: &'a [wg_registry_feature::spec::setup::Check],
    name: &str,
) -> &'a wg_registry_feature::spec::setup::Check {
    checks
        .iter()
        .find(|check| check.name == name)
        .expect("row present")
}

#[test]
fn a_repository_without_a_full_check_is_named_in_a_warning() {
    let checks = doctor_checks(&facts(vec!["nyn (default)".into()]));
    let stack = row(&checks, "stack full checks");
    assert!(!stack.ok);
    assert_eq!(stack.level, "warning");
    assert!(stack.detail.contains("nyn (default)"), "{}", stack.detail);
}

#[test]
fn every_repository_with_a_full_check_passes() {
    let checks = doctor_checks(&facts(Vec::new()));
    assert!(row(&checks, "stack full checks").ok);
}
