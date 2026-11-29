//! Admitting a proposed task with `status: ready` in one update. When a dependency is still open
//! the task lands blocked, and when every dependency is done it lands ready. The MCP `task_update`
//! and the CLI `task update --status ready` take the same path, and a proposed task with no
//! dependencies still moves to ready.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::PathBuf;

use serde_json::{Value, json};
use wg_iface::mcp::options::Agent;
use wg_registry_feature::service::registry::workspace_create;
use wg_runtime::{App, human_context};
use wg_tasks_feature::mcp;
use wg_tasks_feature::service;
use wg_tasks_feature::spec::args::{command, update_body};
use wg_types::Permission;

type TestResult = Result<(), Box<dyn Error>>;

/// A fresh app with the workspace `main` (key prefix `WG`) and intake on, so an agent create with
/// `status: ready` starts `proposed`.
fn app(name: &str) -> Result<App, Box<dyn Error>> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("proposed_ready")
        .join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    let mut app = App::open(Some(&dir))?;
    let human = human_context(None)?;
    let body = json!({"slug": "main", "name": "Main", "description": "", "key_prefix": "WG"});
    workspace_create(&mut app, &human, &body, true)?;
    let mut config = serde_json::Map::new();
    config.insert("tasks".to_owned(), json!({"intake_proposed": true}));
    app.save_config(&config)?;
    Ok(app)
}

fn create_body(title: &str, status: &str, depends_on: &[&str]) -> Value {
    json!({
        "title": title, "description": "", "acceptance_criteria": ["it works"],
        "priority": "medium", "status": status, "tags": [], "files": [],
        "projects": [], "repositories": [], "depends_on": depends_on, "auto_execute": false,
    })
}

/// An MCP call as a context-free agent with the task permissions; errors read `code: message`.
fn mcp(app: &mut App, name: &str, arguments: Value) -> Result<Value, String> {
    let agent = Agent {
        name: "claude-code".to_owned(),
        permissions: BTreeSet::from([
            Permission::WorkspaceRead,
            Permission::TaskRead,
            Permission::TaskWrite,
        ]),
    };
    match mcp::call(app, &agent, name, &arguments) {
        Some(Ok(value)) => Ok(value),
        Some(Err(error)) => Err(format!("{}: {}", error.code.as_str(), error.message)),
        None => Err(format!("no MCP tool {name}")),
    }
}

fn status_of(app: &mut App, key: &str) -> Result<String, String> {
    let task = mcp(app, "task_get", json!({"task": key}))?;
    task["status"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{key} has no status"))
}

/// `workgraph task update KEY --status ready`, through the clap command and the service.
fn cli_set_ready(app: &mut App, key: &str) -> Result<(), String> {
    let matches = command()
        .try_get_matches_from(["task", "update", key, "--status", "ready"])
        .map_err(|error| error.to_string())?;
    let update = matches
        .subcommand_matches("update")
        .ok_or("no update subcommand")?;
    let body = update_body(update, &|_: &str| Err("no file".to_owned()))
        .map_err(|error| format!("{error:?}"))?;
    let context = human_context(None).map_err(|error| error.to_string())?;
    service::task_update(app, &context, None, key, &body)
        .map(|_| ())
        .map_err(|error| format!("{}: {}", error.code.as_str(), error.message))
}

/// A proposed WG-2 that depends on WG-1, with WG-1 in `dependency_status`.
fn proposed_with_dependency(app: &mut App, dependency_status: &str) -> TestResult {
    let context = human_context(None)?;
    service::task_create_from(
        app,
        &context,
        None,
        &create_body("Base", dependency_status, &[]),
        true,
    )?;
    service::task_create_from(
        app,
        &context,
        None,
        &create_body("Follow", "ready", &["WG-1"]),
        true,
    )?;
    assert_eq!(status_of(app, "WG-2")?, "proposed");
    Ok(())
}

#[test]
fn a_proposed_task_with_an_open_dependency_lands_blocked_in_one_update() -> TestResult {
    let mut app = app("open_dependency")?;
    proposed_with_dependency(&mut app, "backlog")?;
    let landed = mcp(
        &mut app,
        "task_update",
        json!({"task": "WG-2", "status": "ready"}),
    );
    assert!(landed.is_ok(), "{landed:?}");
    assert_eq!(status_of(&mut app, "WG-2")?, "blocked");

    // The CLI path takes the same route: a second proposed task, also refused as proposed -> blocked
    // before the fix, now landing blocked in one call.
    let context = human_context(None)?;
    service::task_create_from(
        &mut app,
        &context,
        None,
        &create_body("Third", "ready", &["WG-1"]),
        true,
    )?;
    cli_set_ready(&mut app, "WG-3")?;
    assert_eq!(status_of(&mut app, "WG-3")?, "blocked");
    Ok(())
}

#[test]
fn a_proposed_task_whose_dependency_is_done_lands_ready() -> TestResult {
    let mut app = app("done_dependency")?;
    proposed_with_dependency(&mut app, "backlog")?;
    mcp(
        &mut app,
        "task_update",
        json!({"task": "WG-1", "status": "cancelled"}),
    )?;
    mcp(
        &mut app,
        "task_update",
        json!({"task": "WG-2", "status": "ready"}),
    )?;
    assert_eq!(status_of(&mut app, "WG-2")?, "ready");
    Ok(())
}

#[test]
fn a_proposed_task_without_dependencies_still_lands_ready() -> TestResult {
    let mut app = app("no_dependency")?;
    let context = human_context(None)?;
    service::task_create_from(
        &mut app,
        &context,
        None,
        &create_body("Plain", "ready", &[]),
        true,
    )?;
    cli_set_ready(&mut app, "WG-1")?;
    assert_eq!(status_of(&mut app, "WG-1")?, "ready");
    Ok(())
}
