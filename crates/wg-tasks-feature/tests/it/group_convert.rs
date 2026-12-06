//! `task group-convert` (WG-6410): the conversion looks only at the parents its scope names, refuses
//! to run unscoped, and the task list rolls up `n/m accepted` for each group.

use std::error::Error;
use std::path::PathBuf;

use serde_json::{Value, json};
use wg_registry_feature::service::registry::{project_create, workspace_create};
use wg_runtime::{App, human_context};
use wg_tasks_feature::service;
use wg_tasks_feature::spec::groups::GroupScope;

type TestResult = Result<(), Box<dyn Error>>;

/// A fresh app with the workspace `main` (key prefix `WG`) and the project `core`.
fn app(name: &str) -> Result<App, Box<dyn Error>> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("group_convert")
        .join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    let mut app = App::open(Some(&dir))?;
    let human = human_context(None)?;
    let body = json!({"slug": "main", "name": "Main", "description": "", "key_prefix": "WG"});
    workspace_create(&mut app, &human, &body, true)?;
    let project = json!({"slug": "core", "name": "Core", "description": ""});
    project_create(&mut app, &human, None, &project)?;
    Ok(app)
}

/// Creates a backlog task with `tags` and in `projects`.
fn create(app: &mut App, title: &str, tags: &[&str], projects: &[&str]) -> TestResult {
    let context = human_context(None)?;
    let body = json!({
        "title": title, "description": "", "acceptance_criteria": ["it works"],
        "priority": "medium", "status": "backlog", "tags": tags, "files": [],
        "projects": projects, "repositories": [], "depends_on": [], "auto_execute": false,
    });
    service::task_create_from(app, &context, None, &body, true)?;
    Ok(())
}

/// Sets `parent` as the parent of `key`.
fn parent(app: &mut App, key: &str, parent: &str) -> TestResult {
    let context = human_context(None)?;
    service::task_update(app, &context, None, key, &json!({"parent": parent}))?;
    Ok(())
}

/// The keys one conversion reports as converted.
fn converted(
    app: &mut App,
    scope: &GroupScope,
    dry_run: bool,
) -> Result<Vec<String>, Box<dyn Error>> {
    let context = human_context(None)?;
    let out = service::task_group_convert(app, &context, None, scope, dry_run)?;
    let out: Value = serde_json::to_value(&out)?;
    Ok(out["convert"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row["key"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default())
}

/// The keys one conversion reports as skipped.
fn skipped(app: &mut App, scope: &GroupScope) -> Result<Vec<String>, Box<dyn Error>> {
    let context = human_context(None)?;
    let out = service::task_group_convert(app, &context, None, scope, true)?;
    let out: Value = serde_json::to_value(&out)?;
    Ok(out["skipped"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row["key"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default())
}

/// WG-1 (tagged `epic`, in `core`) holds WG-2, which holds WG-3. WG-4 holds WG-5. WG-6 is a leaf.
/// The parents are WG-1, WG-2 and WG-4; the subtree of WG-1 is WG-1 and WG-2.
fn tree(app: &mut App) -> TestResult {
    create(app, "Epic", &["epic"], &["core"])?;
    create(app, "Middle", &[], &[])?;
    create(app, "Leaf under epic", &[], &[])?;
    create(app, "Other parent", &[], &[])?;
    create(app, "Other leaf", &[], &[])?;
    create(app, "Standalone", &[], &[])?;
    parent(app, "WG-2", "WG-1")?;
    parent(app, "WG-3", "WG-2")?;
    parent(app, "WG-5", "WG-4")?;
    Ok(())
}

fn keys(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn an_unscoped_conversion_is_refused() -> TestResult {
    let mut app = app("unscoped")?;
    tree(&mut app)?;
    let context = human_context(None)?;
    let refused =
        service::task_group_convert(&mut app, &context, None, &GroupScope::default(), true)
            .err()
            .map(|error| error.message)
            .unwrap_or_default();
    assert!(refused.contains("give --task"), "{refused}");
    let every = GroupScope {
        all: true,
        ..GroupScope::default()
    };
    assert_eq!(converted(&mut app, &every, true)?.len(), 3);
    Ok(())
}

#[test]
fn the_task_filter_converts_only_the_named_parents() -> TestResult {
    let mut app = app("keys")?;
    tree(&mut app)?;
    let scope = GroupScope {
        keys: keys(&["WG-4"]),
        ..GroupScope::default()
    };
    assert_eq!(converted(&mut app, &scope, true)?, keys(&["WG-4"]));
    // A key that is a leaf, not a parent, is listed as skipped.
    let leaf = GroupScope {
        keys: keys(&["WG-6"]),
        ..GroupScope::default()
    };
    assert!(converted(&mut app, &leaf, true)?.is_empty());
    assert_eq!(skipped(&mut app, &leaf)?, keys(&["WG-6"]));
    Ok(())
}

#[test]
fn the_tag_filter_requires_every_tag() -> TestResult {
    let mut app = app("tags")?;
    tree(&mut app)?;
    let epic = GroupScope {
        tags: keys(&["epic"]),
        ..GroupScope::default()
    };
    assert_eq!(converted(&mut app, &epic, true)?, keys(&["WG-1"]));
    let missing = GroupScope {
        tags: keys(&["epic", "absent"]),
        ..GroupScope::default()
    };
    assert!(converted(&mut app, &missing, true)?.is_empty());
    Ok(())
}

#[test]
fn the_project_filter_keeps_parents_in_that_project() -> TestResult {
    let mut app = app("project")?;
    tree(&mut app)?;
    let core = GroupScope {
        project: Some("core".to_owned()),
        ..GroupScope::default()
    };
    assert_eq!(converted(&mut app, &core, true)?, keys(&["WG-1"]));
    Ok(())
}

#[test]
fn the_under_filter_takes_the_subtree_of_a_key() -> TestResult {
    let mut app = app("under")?;
    tree(&mut app)?;
    let under = GroupScope {
        under: Some("WG-1".to_owned()),
        ..GroupScope::default()
    };
    assert_eq!(converted(&mut app, &under, true)?, keys(&["WG-1", "WG-2"]));
    Ok(())
}

#[test]
fn a_real_run_converts_only_its_scope() -> TestResult {
    let mut app = app("real")?;
    tree(&mut app)?;
    let scope = GroupScope {
        keys: keys(&["WG-4"]),
        ..GroupScope::default()
    };
    assert_eq!(converted(&mut app, &scope, false)?, keys(&["WG-4"]));
    // WG-4 is a group now, so the remaining parents are WG-1 and WG-2.
    let rest = GroupScope {
        all: true,
        ..GroupScope::default()
    };
    assert_eq!(converted(&mut app, &rest, true)?, keys(&["WG-1", "WG-2"]));
    Ok(())
}

#[test]
fn the_task_list_rolls_up_accepted_children_of_groups() -> TestResult {
    let mut app = app("rollup")?;
    tree(&mut app)?;
    let scope = GroupScope {
        keys: keys(&["WG-4"]),
        ..GroupScope::default()
    };
    converted(&mut app, &scope, false)?;
    let context = human_context(None)?;
    let rollups = service::task_group_rollups(&mut app, &context, None)?;
    assert_eq!(
        rollups,
        vec![("WG-4".to_owned(), "0/1 accepted".to_owned())]
    );
    Ok(())
}
