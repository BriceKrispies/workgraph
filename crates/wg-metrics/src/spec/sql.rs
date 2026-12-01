//! The statements of `task_metrics`, as values, and the decoding of the rows they return. The
//! service runs them through the session.

use wg_model::stamp::Stamp;
use wg_rows::{Raw, Statement};
use wg_types::{Id, WgError};

use super::{Metric, Sample};

/// One insert per metric of a recording: the row's id is derived from the decision's stamp, so a
/// replay of the same decision writes the same ids.
pub fn record_statements(
    stamp: &Stamp,
    workspace_id: Id,
    task_id: Id,
    round: &str,
    seq: i64,
    source: Option<&str>,
    metrics: &[Metric],
) -> Vec<Statement> {
    metrics
        .iter()
        .enumerate()
        .map(|(slot, metric)| Statement {
            sql: "INSERT INTO task_metrics (id, workspace_id, task_id, round, seq, metric, value, unit, source, recorded_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)".to_owned(),
            params: vec![
                Raw::Text(stamp.id(slot as u32).to_string()),
                Raw::Text(workspace_id.to_string()),
                Raw::Text(task_id.to_string()),
                Raw::Text(round.to_owned()),
                Raw::Int(seq),
                Raw::Text(metric.name.clone()),
                Raw::Real(metric.value),
                metric.unit.clone().map_or(Raw::Null, Raw::Text),
                source.map_or(Raw::Null, |text| Raw::Text(text.to_owned())),
                Raw::Text(stamp.at.format_db()),
            ],
        })
        .collect()
}

/// Every stored value of a workspace, oldest first (ties keep insertion order).
pub fn samples_of(workspace_id: Id) -> Statement {
    Statement {
        sql: "SELECT task_id, round, seq, metric, value, unit, source, recorded_at FROM task_metrics WHERE workspace_id = ?1 ORDER BY recorded_at ASC, rowid ASC".to_owned(),
        params: vec![Raw::Text(workspace_id.to_string())],
    }
}

/// Decodes the rows [`samples_of`] returns.
pub fn decode_samples(rows: &[Vec<Raw>]) -> Result<Vec<Sample>, WgError> {
    rows.iter().map(|row| decode_sample(row)).collect()
}

fn decode_sample(row: &[Raw]) -> Result<Sample, WgError> {
    let [task, round, seq, metric, value, unit, source, recorded_at] = row else {
        return Err(WgError::workgraph("task_metrics row has the wrong width"));
    };
    Ok(Sample {
        task_id: wg_types::parse_id(&text(task)?)?,
        round: text(round)?,
        seq: int(seq)?,
        metric: text(metric)?,
        value: real(value)?,
        unit: opt_text(unit)?,
        source: opt_text(source)?,
        recorded_at: text(recorded_at)?,
    })
}

fn text(value: &Raw) -> Result<String, WgError> {
    match value {
        Raw::Text(text) => Ok(text.clone()),
        _ => Err(WgError::workgraph("task_metrics: expected text")),
    }
}

fn opt_text(value: &Raw) -> Result<Option<String>, WgError> {
    match value {
        Raw::Null => Ok(None),
        other => text(other).map(Some),
    }
}

fn int(value: &Raw) -> Result<i64, WgError> {
    match value {
        Raw::Int(number) => Ok(*number),
        _ => Err(WgError::workgraph("task_metrics: expected an integer")),
    }
}

fn real(value: &Raw) -> Result<f64, WgError> {
    match value {
        Raw::Real(number) => Ok(*number),
        Raw::Int(number) => Ok(*number as f64),
        _ => Err(WgError::workgraph("task_metrics: expected a number")),
    }
}
