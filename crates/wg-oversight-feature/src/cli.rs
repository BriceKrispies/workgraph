//! `workgraph ps` (`--watch`, the thresholds and the roots): the clap group comes from the
//! snapshot, so help and parameters match `contracts/cli.json`.

use clap::ArgMatches;
use wg_iface::cli::{CliFailure, not_implemented_message};
use wg_runtime::{CliGroup, CliState};

use crate::service;
use crate::spec;
use crate::spec::view;

/// The `ps` command.
pub const GROUP: CliGroup = CliGroup {
    name: "ps",
    command: spec::command,
    run,
};

fn run(state: &mut CliState, path: &[String], m: &ArgMatches) -> Result<(), CliFailure> {
    if path.len() != 1 {
        return Err(CliFailure::fail(not_implemented_message(path), 1));
    }
    let options = spec::options(m);
    let data_dir = state.app()?.paths.data_dir().as_str().to_owned();
    let tracks = service::tracks_path(&data_dir);
    if !options.watch {
        let sample =
            service::sample(&tracks, &options, service::now_unix()).map_err(service::failure)?;
        let document = sample.document;
        let value = wg_json::to_value(&document);
        return state.emit(
            &value,
            Some(&|_| view::text(&document).trim_end().to_owned()),
        );
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut errors = WatchErrors::default();
    loop {
        let now = service::now_unix();
        match service::sample(&tracks, &options, now) {
            Ok(sample) => {
                errors.note(None);
                for problem in spec::problems::new_problems(&mut seen, sample.problems) {
                    if state.json {
                        state.print(&format!("{}\n", problem.to_json()));
                    } else {
                        state.print(&format!("{}\n", view::watch_line(&problem, now)));
                    }
                }
            }
            Err(error) => {
                let message = error.to_string();
                if let Some(line) = errors.note(Some(&message)) {
                    state.eprint(&format!("{line}\n"));
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(options.interval_secs));
    }
}

/// What `--watch` reports when a sample fails. A failed sample is logged once, then the watch
/// retries at the next interval; the same failure is not logged again until a sample succeeds or
/// the message changes.
#[derive(Default)]
pub struct WatchErrors {
    last: Option<String>,
}

impl WatchErrors {
    /// Records one sample's outcome (`None` for success) and returns the line to log, if any.
    pub fn note(&mut self, failure: Option<&str>) -> Option<String> {
        match failure {
            None => {
                self.last = None;
                None
            }
            Some(message) if self.last.as_deref() == Some(message) => None,
            Some(message) => {
                self.last = Some(message.to_owned());
                Some(format!(
                    "oversight: sample failed, retrying at the next interval: {message}"
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::WatchErrors;

    #[test]
    fn a_failing_sample_is_logged_once_and_logged_again_after_recovery() {
        let mut errors = WatchErrors::default();
        assert!(errors.note(Some("not JSON")).is_some());
        assert!(errors.note(Some("not JSON")).is_none());
        assert!(errors.note(None).is_none());
        assert!(errors.note(Some("not JSON")).is_some());
    }

    #[test]
    fn a_different_failure_is_logged_even_without_recovery() {
        let mut errors = WatchErrors::default();
        assert!(errors.note(Some("a")).is_some());
        assert!(errors.note(Some("b")).is_some());
    }
}
