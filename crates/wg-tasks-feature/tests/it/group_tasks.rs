//! Group tasks (WG-6402) through MCP: a parent flagged as a group holds no work of its own, is
//! refused a claim, a work status and attempts, is accepted when every child is closed, reopens
//! when a child reopens, and unblocks its dependents when it closes.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::PathBuf;

use serde_json::{Value, json};
use wg_iface::mcp::options::Agent;
use wg_registry_feature::service::registry::workspace_create;
use wg_runtime::{App, human_context};
use wg_tasks_feature::mcp;
use wg_tasks_feature::service;
use wg_types::Permission;

type TestResult = Result<(), Box<dyn Error>>;

/// A fresh app with the workspace `main` (key prefix `WG`).
fn app(name: &str) -> Result<App, Box<dyn Error>> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("group_tasks")
        .join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    let mut app = App::open(Some(&dir))?;
    let human = human_context(None)?;
    let body = json!({"slug": "main", "name": "Main", "description": "", "key_prefix": "WG"});
    workspace_create(&mut app, &human, &body, true)?;
    Ok(app)
}

fn create_body(title: &str, depends_on: &[&str]) -> Value {
    json!({
        "title": title, "description": "", "acceptance_criteria": ["it works"],
        "priority": "medium", "status": "backlog", "tags": [], "files": [],
        "projects": [], "repositories": [], "depends_on": depends_on, "auto_execute": false,
    })
}

/// Creates a task in backlog, depending on `depends_on`.
fn create(app: &mut App, title: &str, depends_on: &[&str]) -> TestResult {
    let context = human_context(None)?;
    service::task_create_from(app, &context, None, &create_body(title, depends_on), true)?;
    Ok(())
}

/// An MCP call as an agent with the task permissions; errors read `code: message`.
fn mcp(app: &mut App, name: &str, arguments: Value) -> Result<Value, String> {
    let agent = Agent {
        name: "claude-code".to_owned(),
        permissions: BTreeSet::from([
            Permission::WorkspaceRead,
            Permission::TaskRead,
            Permission::TaskWrite,
            Permission::TaskClaim,
            Permission::TaskAccept,
        ]),
    };
    match mcp::call(app, &agent, name, &arguments) {
        Some(Ok(value)) => Ok(value),
        Some(Err(error)) => Err(format!("{}: {}", error.code.as_str(), error.message)),
        None => Err(format!("no MCP tool {name}")),
    }
}

fn update(app: &mut App, key: &str, arguments: Value) -> Result<Value, String> {
    let mut args = arguments;
    args["task"] = json!(key);
    mcp(app, "task_update", args)
}

fn get(app: &mut App, key: &str) -> Result<Value, String> {
    mcp(app, "task_get", json!({"task": key}))
}

fn status(app: &mut App, key: &str) -> Result<String, String> {
    Ok(get(app, key)?["status"]
        .as_str()
        .unwrap_or_default()
        .to_owned())
}

/// Two children WG-2 and WG-3 under the group WG-1, which is flagged as a group.
fn group_with_two_children(app: &mut App) -> TestResult {
    create(app, "Group", &[])?;
    create(app, "First child", &[])?;
    create(app, "Second child", &[])?;
    update(app, "WG-2", json!({"parent": "WG-1"}))?;
    update(app, "WG-3", json!({"parent": "WG-1"}))?;
    update(app, "WG-1", json!({"group": true}))?;
    Ok(())
}

#[test]
fn a_group_cannot_be_claimed_run_or_moved_to_a_work_status() -> TestResult {
    let mut app = app("refusals")?;
    group_with_two_children(&mut app)?;

    let claim = mcp(&mut app, "task_claim", json!({"task": "WG-1"}))
        .err()
        .unwrap_or_default();
    assert!(claim.contains("is a group"), "{claim}");

    let ready = update(&mut app, "WG-1", json!({"status": "ready"}))
        .err()
        .unwrap_or_default();
    assert!(ready.contains("a group cannot be ready"), "{ready}");

    // A task that holds work cannot be turned into a group either.
    create(&mut app, "Working", &[])?;
    update(&mut app, "WG-4", json!({"status": "ready"}))?;
    let refused = update(&mut app, "WG-4", json!({"group": true}))
        .err()
        .unwrap_or_default();
    assert!(
        refused.contains("cannot become a group while ready"),
        "{refused}"
    );
    Ok(())
}

#[test]
fn a_group_is_accepted_when_its_children_close_and_reopens_with_one() -> TestResult {
    let mut app = app("derive")?;
    group_with_two_children(&mut app)?;
    assert_eq!(status(&mut app, "WG-1")?, "backlog");

    mcp(
        &mut app,
        "task_close_delivered",
        json!({"task": "WG-2", "reason": "done elsewhere"}),
    )?;
    assert_eq!(status(&mut app, "WG-1")?, "backlog", "one child still open");

    mcp(
        &mut app,
        "task_close_delivered",
        json!({"task": "WG-3", "reason": "done elsewhere"}),
    )?;
    assert_eq!(status(&mut app, "WG-1")?, "accepted");

    update(&mut app, "WG-3", json!({"status": "backlog"}))?;
    assert_eq!(
        status(&mut app, "WG-1")?,
        "backlog",
        "a reopened child reopens the group"
    );
    Ok(())
}

#[test]
fn a_cancelled_child_counts_only_with_a_reason() -> TestResult {
    let mut app = app("cancel")?;
    group_with_two_children(&mut app)?;
    mcp(
        &mut app,
        "task_close_delivered",
        json!({"task": "WG-2", "reason": "done"}),
    )?;

    update(&mut app, "WG-3", json!({"status": "cancelled"}))?;
    assert_eq!(
        status(&mut app, "WG-1")?,
        "backlog",
        "a cancel without a reason does not close"
    );

    update(&mut app, "WG-3", json!({"status": "backlog"}))?;
    update(
        &mut app,
        "WG-3",
        json!({"status": "cancelled", "reason": "dropped from scope"}),
    )?;
    assert_eq!(status(&mut app, "WG-1")?, "accepted");
    Ok(())
}

#[test]
fn a_dependent_of_a_group_sees_it_close() -> TestResult {
    let mut app = app("dependents")?;
    group_with_two_children(&mut app)?;
    create(&mut app, "Waiting", &["WG-1"])?;
    assert_eq!(
        get(&mut app, "WG-4")?["dependency_state"]["satisfied"],
        json!(false)
    );

    mcp(
        &mut app,
        "task_close_delivered",
        json!({"task": "WG-2", "reason": "done"}),
    )?;
    mcp(
        &mut app,
        "task_close_delivered",
        json!({"task": "WG-3", "reason": "done"}),
    )?;
    assert_eq!(
        get(&mut app, "WG-4")?["dependency_state"]["satisfied"],
        json!(true)
    );
    Ok(())
}

#[test]
fn the_group_flag_can_be_set_and_cleared_on_update() -> TestResult {
    let mut app = app("flag")?;
    group_with_two_children(&mut app)?;
    assert_eq!(get(&mut app, "WG-1")?["metadata"]["group"], json!(true));
    update(&mut app, "WG-1", json!({"group": false}))?;
    assert_eq!(get(&mut app, "WG-1")?["metadata"]["group"], json!(false));
    Ok(())
}

#[test]
fn clearing_the_group_of_an_accepted_group_reopens_it() -> TestResult {
    let mut app = app("ungroup_accepted")?;
    group_with_two_children(&mut app)?;
    mcp(
        &mut app,
        "task_close_delivered",
        json!({"task": "WG-2", "reason": "done"}),
    )?;
    mcp(
        &mut app,
        "task_close_delivered",
        json!({"task": "WG-3", "reason": "done"}),
    )?;
    assert_eq!(status(&mut app, "WG-1")?, "accepted");

    update(&mut app, "WG-1", json!({"group": false}))?;
    assert_eq!(get(&mut app, "WG-1")?["metadata"]["group"], json!(false));
    assert_eq!(status(&mut app, "WG-1")?, "backlog");
    Ok(())
}

/// An MCP create as an agent, with `tasks.intake_proposed` on (every other agent create is
/// proposed). A group is not triaged by intake, so `task_create` with `group` lands it in backlog.
#[test]
fn an_agent_can_create_a_group_and_give_it_children() -> TestResult {
    let mut app = app("agent_create")?;
    let mut config = serde_json::Map::new();
    config.insert("tasks".to_owned(), json!({"intake_proposed": true}));
    app.save_config(&config)?;

    let group = mcp(
        &mut app,
        "task_create",
        json!({"title": "Group", "acceptance_criteria": ["children close"], "group": true}),
    )?;
    let key = group["key"].as_str().unwrap_or_default().to_owned();
    assert_eq!(status(&mut app, &key)?, "backlog");
    assert_eq!(get(&mut app, &key)?["metadata"]["group"], json!(true));

    // `ready` does not apply to a group: it is still created, in backlog, with the reason.
    let ready = mcp(
        &mut app,
        "task_create",
        json!({"title": "Ready group", "acceptance_criteria": ["x"], "group": true, "ready": true}),
    )?;
    let ready_key = ready["key"].as_str().unwrap_or_default().to_owned();
    assert_eq!(status(&mut app, &ready_key)?, "backlog");

    let child = mcp(
        &mut app,
        "task_create",
        json!({"title": "Child", "acceptance_criteria": ["works"], "parent": key}),
    )?;
    let child_key = child["key"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        get(&mut app, &child_key)?["parent_id"].as_str(),
        Some(group["id"].as_str().unwrap_or_default())
    );
    Ok(())
}
