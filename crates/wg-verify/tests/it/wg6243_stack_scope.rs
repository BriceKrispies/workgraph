//! WG-6243 follow-up (WG-6230): a stack whose parent task is linked to no repository must still
//! select the repository-scoped full checks of its own repositories. Before the fix the stack
//! verified nyn with no checks, while the doctor reported nyn as covered. `stack_scope` and
//! `repository_has_full_check` are the single source for both, and these tests keep them agreeing.
#![allow(clippy::expect_used)]

use rpds::VectorSync;
use serde_json::{Value, json};
use wg_model::entity::VerificationConfig;
use wg_types::{Id, Timestamp};
use wg_verify::{CheckTier, applicable_checks, repository_has_full_check, stack_scope};

const WORKSPACE: u128 = 1;
const UMBRELLA: u128 = 10;
const NYN: u128 = 4917;
const OTHER: u128 = 41;

fn id(n: u128) -> Id {
    Id::from_u128(n)
}

fn now() -> Timestamp {
    Timestamp::parse_iso("2026-01-01T00:00:00Z").expect("a valid timestamp")
}

/// A stored repository-scoped configuration whose one check names `repository` as the umbrella's
/// `rho-full-tier-tests` does.
fn repository_config(
    scope_id: Id,
    repository: &str,
    tier: &str,
    enabled: bool,
) -> VerificationConfig {
    let check = json!({
        "name": "workspace tests (full tier)",
        "command": ["check"],
        "tier": tier,
        "repository": repository,
        "required": true,
    });
    let checks = match check {
        Value::Object(map) => VectorSync::new_sync().push_back(map),
        _ => unreachable!("an object literal"),
    };
    VerificationConfig {
        id: id(900),
        workspace_id: id(WORKSPACE),
        scope_type: "repository".into(),
        scope_id,
        name: "rho-full-tier-tests".into(),
        checks,
        enabled,
        approved_by: "human:test".into(),
        version: 1,
        created_at: now(),
        updated_at: now(),
    }
}

/// The full-tier checks a stack of `stack_repos` selects, with the parent's repositories as given.
fn selected_full(
    configs: &[VerificationConfig],
    parent_repos: &[Id],
    stack_repos: &[Id],
) -> Vec<String> {
    let scope = stack_scope(
        id(WORKSPACE),
        id(UMBRELLA),
        Vec::new(),
        parent_repos,
        stack_repos,
    );
    applicable_checks(configs, &scope)
        .expect("applicable checks")
        .into_iter()
        .filter(|check| check.spec.tier == CheckTier::Full)
        .map(|check| check.spec.name)
        .collect()
}

#[test]
fn an_umbrella_linked_to_no_repository_still_selects_the_stack_repositorys_check() {
    let configs = [repository_config(id(NYN), "nyn", "full", true)];
    // The umbrella has no repository links; its child is linked to nyn.
    let selected = selected_full(&configs, &[], &[id(NYN)]);
    assert_eq!(selected, vec!["workspace tests (full tier)".to_string()]);
}

#[test]
fn the_parent_repositories_alone_select_nothing_for_an_unlinked_umbrella() {
    // The pre-fix selection: the umbrella's own (empty) repository list. This is the WG-6230 gap.
    let configs = [repository_config(id(NYN), "nyn", "full", true)];
    assert!(selected_full(&configs, &[], &[]).is_empty());
}

#[test]
fn a_check_of_another_repository_is_not_selected_for_the_stack() {
    let configs = [repository_config(id(OTHER), "other", "full", true)];
    assert!(selected_full(&configs, &[], &[id(NYN)]).is_empty());
}

#[test]
fn doctor_coverage_agrees_with_the_stack_selection() {
    let configs = [repository_config(id(NYN), "nyn", "full", true)];
    let covered =
        repository_has_full_check(&configs, id(WORKSPACE), id(NYN), "nyn").expect("coverage");
    let selected = !selected_full(&configs, &[], &[id(NYN)]).is_empty();
    assert!(covered, "doctor covers nyn");
    assert_eq!(covered, selected, "doctor and stack selection agree");
}

#[test]
fn a_repository_is_not_covered_by_a_disabled_or_fast_only_check() {
    let disabled = [repository_config(id(NYN), "nyn", "full", false)];
    assert!(
        !repository_has_full_check(&disabled, id(WORKSPACE), id(NYN), "nyn").expect("coverage")
    );
    assert!(selected_full(&disabled, &[], &[id(NYN)]).is_empty());

    let fast = [repository_config(id(NYN), "nyn", "fast", true)];
    assert!(!repository_has_full_check(&fast, id(WORKSPACE), id(NYN), "nyn").expect("coverage"));
    assert!(selected_full(&fast, &[], &[id(NYN)]).is_empty());
}

#[test]
fn a_repository_is_covered_by_the_stacks_check_when_named_by_id() {
    let configs = [repository_config(
        id(NYN),
        &id(NYN).to_string(),
        "full",
        true,
    )];
    assert!(repository_has_full_check(&configs, id(WORKSPACE), id(NYN), "nyn").expect("coverage"));
    assert_eq!(selected_full(&configs, &[], &[id(NYN)]).len(), 1);
}
