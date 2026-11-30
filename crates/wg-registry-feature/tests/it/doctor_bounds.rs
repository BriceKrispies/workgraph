//! `doctor` finishes within its bound when an endpoint never answers, and reports the check that
//! ran out of time as a warning naming it (WG-5980).

#![allow(clippy::expect_used)]

use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use wg_registry_feature::service::setup::doctor_within;
use wg_runtime::App;

/// A scratch home for one test: the directory is cleared first.
fn scratch(name: &str) -> PathBuf {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("doctor_bounds")
        .join(name);
    if home.exists() {
        std::fs::remove_dir_all(&home).expect("clear scratch");
    }
    std::fs::create_dir_all(&home).expect("create scratch");
    home
}

/// The row of `doctor` named `name`, as JSON.
fn check<'a>(result: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    result["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|row| row["check"] == name)
        .unwrap_or_else(|| panic!("no check named {name}"))
}

#[test]
fn doctor_finishes_within_its_bound_when_ollama_never_answers() {
    let home = scratch("silent-ollama");
    // The endpoint accepts the connection and never answers: the request waits until the bound.
    let silent = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = silent.local_addr().expect("addr").port();
    let mut app = App::open(Some(&home)).expect("open app");
    std::fs::write(
        home.join("config.toml"),
        format!(
            "schema_version = 2\n\
             default_workspace = \"default\"\n\
             [llm.providers.ollama]\n\
             type = \"ollama\"\n\
             base_url = \"http://127.0.0.1:{port}\"\n\
             [llm.summarization]\n\
             provider = \"ollama\"\n\
             model = \"qwen2.5:7b-instruct\"\n"
        ),
    )
    .expect("write config");
    let bound = Duration::from_millis(300);

    let started = Instant::now();
    let diagnosis = doctor_within(&mut app, Vec::new(), false, bound).expect("doctor");
    let elapsed = started.elapsed();
    drop(silent);

    // The bound is 300 ms; the generous ceiling only absorbs scheduling noise on a busy machine.
    assert!(
        elapsed < Duration::from_secs(5),
        "doctor took {elapsed:?} against a {bound:?} bound"
    );
    let result = serde_json::to_value(&diagnosis.result).expect("json");
    let row = check(&result, "llm provider ollama");
    assert_eq!(row["ok"], false, "{row}");
    assert_eq!(row["level"], "warning", "{row}");
    assert!(
        row["detail"]
            .as_str()
            .is_some_and(|d| d.contains("timed out")),
        "{row}"
    );
    assert!(
        diagnosis.healthy,
        "a timed-out probe is a warning, not an error"
    );
}
