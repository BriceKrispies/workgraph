//! WG-6243: a stack whose repository has no full check is not verified. `uncovered_repositories`
//! names every repository of the stack that no full check covers, and `unverifiable_reason` names
//! them with the command that adds a check, so the stack stays out of `verified` and never lands.

use serde_json::{Value, json};
use std::error::Error;
use wg_stacks::verify::{StackRepoBase, uncovered_repositories, unverifiable_reason};
use wg_verify::CheckSpec;

type TestResult = Result<(), Box<dyn Error>>;

fn spec(repository: Option<&str>) -> Result<CheckSpec, Box<dyn Error>> {
    let mut raw = json!({"name": "suite", "command": ["check"], "tier": "full"});
    if let Some(repository) = repository {
        raw["repository"] = Value::String(repository.into());
    }
    Ok(CheckSpec::from_json(raw.as_object().ok_or("object")?)?)
}

fn repo(id: &str, name: &str) -> StackRepoBase {
    StackRepoBase {
        repository_id: id.into(),
        name: name.into(),
        base_sha: "base".into(),
    }
}

#[test]
fn a_repository_with_zero_full_checks_is_uncovered() -> TestResult {
    let repos = [repo("r-nyn", "nyn")];
    assert_eq!(uncovered_repositories(&repos, &[]), vec!["nyn".to_string()]);
    Ok(())
}

#[test]
fn a_check_naming_another_repository_does_not_cover_it() -> TestResult {
    let repos = [repo("r-nyn", "nyn")];
    let other = spec(Some("other"))?;
    assert_eq!(
        uncovered_repositories(&repos, &[&other]),
        vec!["nyn".to_string()]
    );
    Ok(())
}

#[test]
fn a_workspace_check_or_a_check_naming_the_repository_covers_it() -> TestResult {
    let repos = [repo("r-nyn", "nyn"), repo("r-lib", "lib")];
    let workspace_wide = spec(None)?;
    assert!(uncovered_repositories(&repos, &[&workspace_wide]).is_empty());
    let by_name = spec(Some("nyn"))?;
    let by_id = spec(Some("r-lib"))?;
    assert!(uncovered_repositories(&repos, &[&by_name, &by_id]).is_empty());
    Ok(())
}

#[test]
fn only_the_uncovered_repositories_are_named() -> TestResult {
    let repos = [repo("r-nyn", "nyn"), repo("r-lib", "lib")];
    let nyn = spec(Some("nyn"))?;
    assert_eq!(
        uncovered_repositories(&repos, &[&nyn]),
        vec!["lib".to_string()]
    );
    Ok(())
}

#[test]
fn the_reason_names_the_repository_and_the_command_to_add_a_check() {
    let reason = unverifiable_reason(&["nyn".to_string()]);
    assert!(reason.contains("nyn"), "{reason}");
    assert!(reason.contains("workgraph verify config"), "{reason}");
    assert!(reason.contains("no full checks configured"), "{reason}");
}
