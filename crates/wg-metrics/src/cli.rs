//! The `task metrics` commands (`workgraph task metrics record|series`). The `task` group hands
//! them over: `record` stores one round's values against a task, `series` prints the values of
//! the selected tasks, one column per round.

use clap::ArgMatches;
use wg_iface::cli::CliFailure;
use wg_iface::cli::args::{many, one, option_text};
use wg_runtime::{CliState, human_context};

use crate::service::{self, Recording};
use crate::spec::{self, view};

/// Runs `task metrics <sub>`; `ws` is the workspace the `task` group resolved.
pub fn run(
    state: &mut CliState,
    ws: Option<&str>,
    path: &[String],
    m: &ArgMatches,
) -> Result<(), CliFailure> {
    let context = human_context(None)?;
    match path.get(2).map(String::as_str) {
        Some("record") => {
            let task = one(m, "ref").unwrap_or_default();
            let round = one(m, "--round").unwrap_or_default();
            let seq = sequence(&one(m, "--seq").unwrap_or_default())?;
            let values = values_argument(&one(m, "--values").unwrap_or_default())?;
            let source = option_text(m, "--source");
            let out = service::record(
                state.app()?,
                &context,
                ws,
                &Recording {
                    task: &task,
                    round: &round,
                    seq,
                    values: &values,
                    source: source.as_deref(),
                },
            )?;
            state.emit(&out, Some(&|_| recorded_line(&out)))
        }
        Some("series") => {
            let selector = spec::selector(
                option_text(m, "--parent"),
                option_text(m, "--tag"),
                many(m, "refs"),
            )?;
            let metric = option_text(m, "--metric");
            let series = service::series(state.app()?, &context, ws, &selector, metric.as_deref())?;
            let out = spec::series_out(&series);
            state.emit(&out, Some(&|_| view::series_text(&series)))
        }
        _ => Err(CliFailure::fail("unknown task metrics command", 2)),
    }
}

/// `--seq`: a whole number, as a usage error when it is not one.
fn sequence(text: &str) -> Result<i64, CliFailure> {
    text.trim()
        .parse::<i64>()
        .map_err(|_| CliFailure::fail("--seq must be a whole number", 2))
}

/// `--values`: JSON text, or `@PATH` to read the JSON from a file.
fn values_argument(text: &str) -> Result<serde_json::Value, CliFailure> {
    let body = match text.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(path)
            .map_err(|err| CliFailure::fail(format!("cannot read {path}: {err}"), 2))?,
        None => text.to_owned(),
    };
    serde_json::from_str(&body)
        .map_err(|err| CliFailure::fail(format!("--values must be JSON: {err}"), 2))
}

fn recorded_line(out: &wg_json::Value) -> String {
    let task = wg_iface::cli::args::s(wg_iface::cli::args::get(out, "task"));
    let round = wg_iface::cli::args::s(wg_iface::cli::args::get(out, "round"));
    let count = wg_iface::cli::args::items(wg_iface::cli::args::get(out, "metrics")).len();
    format!("recorded {count} metric(s) for {task} round {round}\n")
}
