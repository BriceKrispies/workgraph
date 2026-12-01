//! Metrics checks: values recorded per round against tasks under one parent read back as a series;
//! a recording replaces the current value and keeps the earlier one; a non-numeric value is refused
//! and stores nothing; the glob filter and the selectors behave as the CLI documents.
//!
//! The tasks are created through the tasks feature, and every check runs on a fresh home.

#![allow(clippy::expect_used)]

use std::path::PathBuf;

use serde_json::{Value, json};
use wg_iface::cli::args::{get, s};
use wg_metrics::service::{self, Recording};
use wg_metrics::spec::{self, Selector, Series};
use wg_registry_feature::service::workspace_create;
use wg_registry_feature::spec::registry::workspace_create_body;
use wg_runtime::{App, RequestContext, human_context};
use wg_store::{Raw, Statement};
use wg_types::WgError;

fn scratch(name: &str) -> PathBuf {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("metrics")
        .join(name);
    if home.exists() {
        std::fs::remove_dir_all(&home).expect("clear scratch");
    }
    std::fs::create_dir_all(&home).expect("create scratch");
    home
}

/// A fresh app with the default workspace `t` (key prefix `WG`).
fn open(name: &str) -> App {
    let mut app = App::open(Some(&scratch(name))).expect("open app");
    let ctx = human_context(Some("metrics-test")).expect("human context");
    let body = workspace_create_body("t", Some("T"), "WG", "");
    workspace_create(&mut app, &ctx, &body, true).expect("workspace");
    app
}

fn context() -> RequestContext {
    human_context(Some("metrics-test")).expect("human context")
}

/// Creates a task and returns its key; `parent` is a key, when given.
fn task(app: &mut App, ctx: &RequestContext, title: &str, parent: Option<&str>) -> String {
    let mut body = json!({"title": title});
    if let Some(parent) = parent {
        body["parent"] = json!(parent);
    }
    let out = wg_tasks_feature::service::task_create(app, ctx, None, &body).expect("create task");
    s(get(&out, "key"))
}

fn record(
    app: &mut App,
    ctx: &RequestContext,
    task: &str,
    round: &str,
    seq: i64,
    values: &Value,
) -> Result<wg_json::Value, WgError> {
    service::record(
        app,
        ctx,
        None,
        &Recording {
            task,
            round,
            seq,
            values,
            source: Some("judge"),
        },
    )
}

fn series(
    app: &mut App,
    ctx: &RequestContext,
    selector: &Selector,
    metric: Option<&str>,
) -> Series {
    service::series(app, ctx, None, selector, metric).expect("series")
}

/// The stored rows, history included.
fn stored_rows(app: &mut App) -> i64 {
    let rows = app
        .runtime
        .store
        .read(|session| {
            session.rows(&Statement {
                sql: "SELECT COUNT(*) FROM task_metrics".to_owned(),
                params: Vec::new(),
            })
        })
        .expect("count rows");
    match rows.first().and_then(|row| row.first()) {
        Some(Raw::Int(count)) => *count,
        other => panic!("no count: {other:?}"),
    }
}

fn cell(series: &Series, metric: &str, round: &str) -> Option<f64> {
    let row = series.rows.iter().find(|row| row.metric == metric)?;
    let index = series
        .columns
        .iter()
        .position(|column| column.round == round)?;
    row.cells[index].as_ref().map(|cell| cell.value)
}

#[test]
fn two_rounds_on_two_tasks_under_one_parent_read_back_as_a_series() {
    let mut app = open("series");
    let ctx = context();
    let parent = task(&mut app, &ctx, "valley", None);
    let r1 = task(&mut app, &ctx, "round 1", Some(&parent));
    let r2 = task(&mut app, &ctx, "round 2", Some(&parent));
    record(
        &mut app,
        &ctx,
        &r1,
        "r1",
        1,
        &json!({"judge": 3.5, "gpu_ms.p50": {"value": 12, "unit": "ms"}}),
    )
    .expect("record r1");
    record(&mut app, &ctx, &r2, "r2", 2, &json!({"judge": 4.0})).expect("record r2");

    let table = series(&mut app, &ctx, &Selector::Parent(parent), None);
    let rounds: Vec<&str> = table
        .columns
        .iter()
        .map(|column| column.round.as_str())
        .collect();
    assert_eq!(rounds, ["r1", "r2"], "columns in seq order");
    assert_eq!(cell(&table, "judge", "r1"), Some(3.5));
    assert_eq!(cell(&table, "judge", "r2"), Some(4.0));
    assert_eq!(
        cell(&table, "gpu_ms.p50", "r2"),
        None,
        "a round without the metric has no cell"
    );
    let judge = table
        .rows
        .iter()
        .find(|row| row.metric == "judge")
        .expect("judge row");
    assert_eq!(judge.delta, Some(0.5), "delta to the previous round");
    let gpu = table
        .rows
        .iter()
        .find(|row| row.metric == "gpu_ms.p50")
        .expect("gpu row");
    assert_eq!(gpu.delta, None, "one value has no delta");
    assert_eq!(gpu.unit.as_deref(), Some("ms"));

    let text = spec::view::series_text(&table);
    assert!(text.starts_with("metric"), "table header first: {text}");
    assert!(
        text.contains("judge") && text.contains("+0.5"),
        "delta printed: {text}"
    );
}

#[test]
fn a_second_recording_replaces_the_value_and_keeps_the_history() {
    let mut app = open("replace");
    let ctx = context();
    let parent = task(&mut app, &ctx, "valley", None);
    let r1 = task(&mut app, &ctx, "round 1", Some(&parent));
    record(&mut app, &ctx, &r1, "r1", 1, &json!({"judge": 3.5})).expect("first");
    record(&mut app, &ctx, &r1, "r1", 1, &json!({"judge": 3.8})).expect("replacement");

    let table = series(&mut app, &ctx, &Selector::Parent(parent), None);
    assert_eq!(
        cell(&table, "judge", "r1"),
        Some(3.8),
        "the current value is the newest"
    );
    assert_eq!(
        stored_rows(&mut app),
        2,
        "the earlier value stays as history"
    );
}

#[test]
fn a_non_numeric_value_is_refused_and_stores_nothing() {
    let mut app = open("refuse");
    let ctx = context();
    let r1 = task(&mut app, &ctx, "round 1", None);
    for values in [
        json!({"judge": "high"}),
        json!({"judge": true}),
        json!({"judge": {"value": "4", "unit": "pts"}}),
        json!({"judge": null}),
        json!({}),
        json!([1, 2]),
    ] {
        assert!(
            record(&mut app, &ctx, &r1, "r1", 1, &values).is_err(),
            "accepted {values}"
        );
    }
    assert_eq!(stored_rows(&mut app), 0);
}

#[test]
fn the_glob_filters_metric_names() {
    let mut app = open("glob");
    let ctx = context();
    let parent = task(&mut app, &ctx, "valley", None);
    let r1 = task(&mut app, &ctx, "round 1", Some(&parent));
    record(
        &mut app,
        &ctx,
        &r1,
        "r1",
        1,
        &json!({"judge": 3.5, "gpu_ms.p50": 12, "gpu_ms.p95": 30}),
    )
    .expect("record");
    let table = series(&mut app, &ctx, &Selector::Parent(parent), Some("gpu_ms.*"));
    let names: Vec<&str> = table.rows.iter().map(|row| row.metric.as_str()).collect();
    assert_eq!(names, ["gpu_ms.p50", "gpu_ms.p95"]);
}

#[test]
fn a_selector_needs_exactly_one_form() {
    assert!(spec::selector(None, None, Vec::new()).is_err());
    assert!(spec::selector(Some("WG-1".into()), Some("x".into()), Vec::new()).is_err());
    assert_eq!(
        spec::selector(None, None, vec!["WG-2".into()]).expect("tasks"),
        Selector::Tasks(vec!["WG-2".into()])
    );
}

#[test]
fn values_parse_numbers_and_units_and_refuse_the_rest() {
    let parsed =
        spec::parse_values(&json!({"a": 1, "b": {"value": 2.5, "unit": "ms"}})).expect("parse");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[1].unit.as_deref(), Some("ms"));
    assert!(spec::parse_values(&json!({"a": {"value": 1, "scale": 2}})).is_err());
    assert!(spec::parse_values(&json!({"a": {"unit": "ms"}})).is_err());
}

#[test]
fn glob_matches_star_and_question_mark() {
    assert!(spec::glob_match("gpu_ms.*", "gpu_ms.p50"));
    assert!(!spec::glob_match("gpu_ms.*", "judge"));
    assert!(spec::glob_match("r?", "r1"));
    assert!(!spec::glob_match("r?", "r10"));
    assert!(spec::glob_match("*", ""));
}
