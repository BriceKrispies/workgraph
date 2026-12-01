//! The human view of a series: one row per metric, one column per round in sequence order, and the
//! change from the previous round as the last column. Pure: it returns the text to print.

use super::{Cell, Series};

/// The text of a series table, or a line saying nothing was recorded.
pub fn series_text(series: &Series) -> String {
    if series.rows.is_empty() {
        return "no metrics recorded for these tasks\n".to_owned();
    }
    let mut header = vec!["metric".to_owned(), "unit".to_owned()];
    header.extend(series.columns.iter().map(|column| column.round.clone()));
    header.push("delta".to_owned());
    let mut table: Vec<Vec<String>> = vec![header];
    for row in &series.rows {
        let mut line = vec![row.metric.clone(), row.unit.clone().unwrap_or_default()];
        line.extend(
            row.cells
                .iter()
                .map(|cell| cell.as_ref().map(cell_text).unwrap_or_default()),
        );
        line.push(
            row.delta
                .map(format_number)
                .map(|text| signed(&text))
                .unwrap_or_default(),
        );
        table.push(line);
    }
    let widths: Vec<usize> = (0..table[0].len())
        .map(|column| {
            table
                .iter()
                .map(|line| line[column].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut out = String::new();
    for line in &table {
        let cells: Vec<String> = line
            .iter()
            .enumerate()
            .map(|(column, text)| format!("{text:<width$}", width = widths[column]))
            .collect();
        out.push_str(cells.join("  ").trim_end());
        out.push('\n');
    }
    out
}

fn cell_text(cell: &Cell) -> String {
    format_number(cell.value)
}

/// A number without a trailing `.0` when it is whole.
pub fn format_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

fn signed(text: &str) -> String {
    if text.starts_with('-') {
        text.to_owned()
    } else {
        format!("+{text}")
    }
}
