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
    loop {
        let now = service::now_unix();
        let sample = service::sample(&tracks, &options, now).map_err(service::failure)?;
        for problem in spec::problems::new_problems(&mut seen, sample.problems) {
            if state.json {
                state.print(&format!("{}\n", problem.to_json()));
            } else {
                state.print(&format!("{}\n", view::watch_line(&problem, now)));
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(options.interval_secs));
    }
}
