//! The metrics feature as pure functions: the parsing and validation of the values a task records,
//! the glob filter on metric names, the series table a set of samples makes and its JSON form.
//!
//! No database and no clap here. [`sql`] builds the statements and decodes their rows, [`view`]
//! prints the series for people.

pub mod sql;
pub mod view;

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value as Json;
use wg_json::{Value, dict};
use wg_types::{Id, WgError};

/// The longest round label and metric name, in characters.
pub const NAME_MAX_CHARS: usize = 200;

/// The longest unit, in characters.
pub const UNIT_MAX_CHARS: usize = 64;

/// The longest source note, in characters.
pub const SOURCE_MAX_CHARS: usize = 500;

/// One metric of a recording: its name, its value and its unit when one was given.
#[derive(Debug, Clone, PartialEq)]
pub struct Metric {
    pub name: String,
    pub value: f64,
    pub unit: Option<String>,
}

/// A recording's values: a flat object from metric id to a number, or to `{"value": n, "unit": u}`.
/// Anything else (a string, a boolean, a list, a null) is refused, naming the metric.
pub fn parse_values(values: &Json) -> Result<Vec<Metric>, WgError> {
    let fields = values.as_object().ok_or_else(|| {
        WgError::validation(
            "values must be a JSON object mapping metric ids to numbers or {\"value\", \"unit\"}",
        )
    })?;
    if fields.is_empty() {
        return Err(WgError::validation("values must name at least one metric"));
    }
    fields
        .iter()
        .map(|(name, entry)| {
            let name = checked_name("metric", name)?;
            match entry {
                Json::Number(number) => Ok(Metric {
                    value: finite(&name, number.as_f64())?,
                    name,
                    unit: None,
                }),
                Json::Object(object) => {
                    if let Some(key) = object.keys().find(|key| *key != "value" && *key != "unit") {
                        return Err(WgError::validation(format!(
                            "metric '{name}' has an unknown field '{key}' (only value and unit are allowed)"
                        )));
                    }
                    let value = match object.get("value") {
                        Some(Json::Number(number)) => finite(&name, number.as_f64())?,
                        _ => {
                            return Err(WgError::validation(format!(
                                "metric '{name}' must have a numeric value"
                            )));
                        }
                    };
                    let unit = match object.get("unit") {
                        None | Some(Json::Null) => None,
                        Some(Json::String(unit)) => Some(checked_text(
                            &format!("unit of metric '{name}'"),
                            unit,
                            UNIT_MAX_CHARS,
                        )?),
                        Some(_) => {
                            return Err(WgError::validation(format!(
                                "unit of metric '{name}' must be text"
                            )));
                        }
                    };
                    Ok(Metric { name, value, unit })
                }
                other => Err(WgError::validation(format!(
                    "metric '{name}' must be a number or {{\"value\", \"unit\"}}, not {}",
                    json_kind(other)
                ))),
            }
        })
        .collect()
}

/// The round label, trimmed, non-empty and at most [`NAME_MAX_CHARS`] characters.
pub fn round_label(text: &str) -> Result<String, WgError> {
    checked_name("round", text)
}

/// The sequence number of a round: a non-negative integer, the order the series prints rounds in.
pub fn check_seq(seq: i64) -> Result<i64, WgError> {
    if seq < 0 {
        return Err(WgError::validation("seq must be zero or more"));
    }
    Ok(seq)
}

/// The optional source note, trimmed; an empty note is no note.
pub fn source_note(text: Option<&str>) -> Result<Option<String>, WgError> {
    match text.map(str::trim).filter(|text| !text.is_empty()) {
        None => Ok(None),
        Some(text) => checked_text("source", text, SOURCE_MAX_CHARS).map(Some),
    }
}

/// Which tasks a series reads: the children of a parent, the tasks with a tag, or named tasks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    Parent(String),
    Tag(String),
    Tasks(Vec<String>),
}

/// The one selector the options name. Exactly one of `--parent`, `--tag` or task references is
/// required.
pub fn selector(
    parent: Option<String>,
    tag: Option<String>,
    tasks: Vec<String>,
) -> Result<Selector, WgError> {
    let given =
        usize::from(parent.is_some()) + usize::from(tag.is_some()) + usize::from(!tasks.is_empty());
    match (parent, tag, tasks) {
        _ if given > 1 => Err(WgError::validation(
            "give one of --parent, --tag or task references, not several",
        )),
        (Some(parent), None, _) => Ok(Selector::Parent(parent)),
        (None, Some(tag), _) => Ok(Selector::Tag(tag)),
        (None, None, tasks) if !tasks.is_empty() => Ok(Selector::Tasks(tasks)),
        _ => Err(WgError::validation(
            "name the tasks to read: --parent KEY, --tag TAG or one or more task references",
        )),
    }
}

/// Whether `text` matches the glob `pattern`, where `*` is any run of characters and `?` is one.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// One stored value, as the statements read it back.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub task_id: Id,
    pub round: String,
    pub seq: i64,
    pub metric: String,
    pub value: f64,
    pub unit: Option<String>,
    pub source: Option<String>,
    pub recorded_at: String,
}

/// A round's column: its label and its sequence number.
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub round: String,
    pub seq: i64,
}

/// The value a cell shows, with the task it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub task: String,
    pub value: f64,
    pub source: Option<String>,
    pub recorded_at: String,
}

/// One metric's row: its unit, one cell per column (`None` where the round did not record it) and
/// the change from the previous round that has a value.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub metric: String,
    pub unit: Option<String>,
    pub cells: Vec<Option<Cell>>,
    pub delta: Option<f64>,
}

/// The series table: columns ordered by sequence number, one row per metric.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Series {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
}

/// Builds the series of the samples of the `selected` tasks whose metric name matches `glob`.
///
/// Samples are read in the order they were recorded, so a later sample of the same (round, metric)
/// replaces an earlier one, and the earlier value stays only in the table. `task_key` names a task
/// for the cell that shows it.
pub fn build_series(
    samples: &[Sample],
    selected: &BTreeSet<Id>,
    glob: Option<&str>,
    task_key: &dyn Fn(Id) -> String,
) -> Series {
    let mut round_seq: BTreeMap<String, i64> = BTreeMap::new();
    let mut current: BTreeMap<(String, String), &Sample> = BTreeMap::new();
    let mut units: BTreeMap<String, Option<String>> = BTreeMap::new();
    for sample in samples {
        if !selected.contains(&sample.task_id) {
            continue;
        }
        if glob.is_some_and(|pattern| !glob_match(pattern, &sample.metric)) {
            continue;
        }
        round_seq.insert(sample.round.clone(), sample.seq);
        current.insert((sample.metric.clone(), sample.round.clone()), sample);
        units.insert(sample.metric.clone(), sample.unit.clone());
    }
    let mut columns: Vec<Column> = round_seq
        .into_iter()
        .map(|(round, seq)| Column { round, seq })
        .collect();
    columns.sort_by(|a, b| (a.seq, &a.round).cmp(&(b.seq, &b.round)));
    let rows = units
        .into_iter()
        .map(|(metric, unit)| {
            let cells: Vec<Option<Cell>> = columns
                .iter()
                .map(|column| {
                    current
                        .get(&(metric.clone(), column.round.clone()))
                        .map(|sample| Cell {
                            task: task_key(sample.task_id),
                            value: sample.value,
                            source: sample.source.clone(),
                            recorded_at: sample.recorded_at.clone(),
                        })
                })
                .collect();
            let present: Vec<f64> = cells.iter().flatten().map(|cell| cell.value).collect();
            let delta = match present.as_slice() {
                [.., previous, last] => Some(last - previous),
                _ => None,
            };
            Row {
                metric,
                unit,
                cells,
                delta,
            }
        })
        .collect();
    Series { columns, rows }
}

/// The series as the JSON document both the CLI `--json` output and the MCP tool return.
pub fn series_out(series: &Series) -> Value {
    dict(vec![
        (
            "columns",
            Value::List(
                series
                    .columns
                    .iter()
                    .map(|column| {
                        dict(vec![
                            ("round", Value::Str(column.round.as_str().into())),
                            ("seq", Value::Int(i128::from(column.seq))),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "metrics",
            Value::List(series.rows.iter().map(row_out).collect()),
        ),
    ])
}

fn row_out(row: &Row) -> Value {
    dict(vec![
        ("metric", Value::Str(row.metric.as_str().into())),
        ("unit", opt_str(row.unit.as_deref())),
        ("delta", row.delta.map_or(Value::Null, Value::Float)),
        (
            "cells",
            Value::List(
                row.cells
                    .iter()
                    .map(|cell| match cell {
                        None => Value::Null,
                        Some(cell) => dict(vec![
                            ("value", Value::Float(cell.value)),
                            ("task", Value::Str(cell.task.as_str().into())),
                            ("source", opt_str(cell.source.as_deref())),
                            ("recorded_at", Value::Str(cell.recorded_at.as_str().into())),
                        ]),
                    })
                    .collect(),
            ),
        ),
    ])
}

/// The document `task_metrics_record` and `task metrics record` return.
pub fn recorded_out(
    task_key: &str,
    round: &str,
    seq: i64,
    source: Option<&str>,
    metrics: &[Metric],
) -> Value {
    dict(vec![
        ("task", Value::Str(task_key.into())),
        ("round", Value::Str(round.into())),
        ("seq", Value::Int(i128::from(seq))),
        ("source", opt_str(source)),
        (
            "metrics",
            Value::List(
                metrics
                    .iter()
                    .map(|metric| {
                        dict(vec![
                            ("metric", Value::Str(metric.name.as_str().into())),
                            ("value", Value::Float(metric.value)),
                            ("unit", opt_str(metric.unit.as_deref())),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

fn opt_str(text: Option<&str>) -> Value {
    text.map_or(Value::Null, |text| Value::Str(text.into()))
}

fn json_kind(value: &Json) -> &'static str {
    match value {
        Json::Null => "null",
        Json::Bool(_) => "a boolean",
        Json::Number(_) => "a number",
        Json::String(_) => "text",
        Json::Array(_) => "a list",
        Json::Object(_) => "an object",
    }
}

fn finite(name: &str, value: Option<f64>) -> Result<f64, WgError> {
    value
        .filter(|value| value.is_finite())
        .ok_or_else(|| WgError::validation(format!("metric '{name}' must be a finite number")))
}

fn checked_name(what: &str, text: &str) -> Result<String, WgError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(WgError::validation(format!("{what} must not be empty")));
    }
    checked_text(what, trimmed, NAME_MAX_CHARS)
}

fn checked_text(what: &str, text: &str, max: usize) -> Result<String, WgError> {
    if text.chars().count() > max {
        return Err(WgError::validation(format!(
            "{what} must be at most {max} characters"
        )));
    }
    Ok(text.to_owned())
}
