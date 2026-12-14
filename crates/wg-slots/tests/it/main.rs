//! Slot queue checks against the real files: two concurrent callers run one after the other in
//! arrival order; a holder that stops heartbeating loses its lease after the ttl and the next
//! waiter starts; capacity lets that many hold at once; a released lease writes its wait and hold
//! time to its task as metrics and shows in the status document.
//!
//! Every check runs in a fresh directory under the target directory.

#![allow(clippy::expect_used)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use wg_iface::cli::args::{get, s};
use wg_runtime::{App, human_context};
use wg_slots::service::record::record_finished;
use wg_slots::service::{self, KeptUntil, Store};
use wg_slots::spec::queue::{Join, Priority, Standing};
use wg_slots::spec::view::status_document;

fn scratch(name: &str) -> PathBuf {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("slots")
        .join(name);
    if home.exists() {
        std::fs::remove_dir_all(&home).expect("clear scratch");
    }
    std::fs::create_dir_all(&home).expect("create scratch");
    home
}

fn store(name: &str) -> Store {
    Store::in_data_dir(scratch(name).to_str().expect("utf8 path"))
}

fn request(task: &str, hold_ttl_ms: i64) -> Join {
    Join {
        task: Some(task.to_owned()),
        label: format!("work of {task}"),
        priority: Priority::Normal,
        wait_ttl_ms: 30_000,
        hold_ttl_ms,
        grace_ms: 0,
    }
}

#[test]
fn concurrent_callers_hold_the_slot_one_after_the_other_in_arrival_order() {
    let store = store("fifo");
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mut callers = Vec::new();
    for (name, delay_ms) in [("a", 0), ("b", 400), ("c", 800)] {
        let (store, events) = (store.clone(), Arc::clone(&events));
        callers.push(std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay_ms));
            let got = service::acquire(
                &store,
                "heavy",
                &request(name, 60_000),
                None,
                &|_, _, _| {},
                &|| false,
            )
            .expect("acquire");
            events.lock().expect("lock").push(format!("start {name}"));
            std::thread::sleep(Duration::from_millis(600));
            service::leave(&store, &got.lease, service::now_ms()).expect("release");
            events.lock().expect("lock").push(format!("end {name}"));
        }));
    }
    for caller in callers {
        caller.join().expect("caller");
    }
    let order = events.lock().expect("lock").clone();
    assert_eq!(
        order,
        ["start a", "end a", "start b", "end b", "start c", "end c"],
        "each caller ran alone, in the order they joined"
    );
    let queues = service::queues(&store, None, service::now_ms()).expect("queues");
    assert!(queues[0].tickets.is_empty(), "every lease was released");
}

#[test]
fn a_holder_that_stops_heartbeating_loses_its_lease_and_the_next_waiter_starts() {
    let store = store("expiry");
    let now = service::now_ms();
    let (lease_a, standing_a) = service::enter(&store, "heavy", &request("WG-1", 2_000), now)
        .expect("enter a")
        .value;
    let (lease_b, standing_b) = service::enter(&store, "heavy", &request("WG-2", 2_000), now + 1)
        .expect("enter b")
        .value;
    assert_eq!(standing_a, Standing::Held);
    assert_eq!(standing_b, Standing::Waiting { position: 1 });

    // The waiter keeps polling; the holder went silent. Before its ttl nothing changes.
    let early = service::poll(&store, &lease_b, now + 1_500, None).expect("poll early");
    assert_eq!(early.value, Standing::Waiting { position: 1 });

    let late = service::poll(&store, &lease_b, now + 2_500, None).expect("poll late");
    assert_eq!(late.value, Standing::Held, "the next waiter started");
    assert_eq!(late.finished.len(), 1);
    assert_eq!(late.finished[0].lease, lease_a);
    assert_eq!(late.finished[0].outcome.as_str(), "expired");

    let gone = service::poll(&store, &lease_a, now + 2_600, None).expect_err("a's lease is gone");
    assert!(
        gone.message.contains("is not in the queue"),
        "{}",
        gone.message
    );
    let history = store.history(&["heavy".to_owned()]).expect("history");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].task.as_deref(), Some("WG-1"));
}

#[test]
fn a_background_holder_keeps_a_long_busy_lease_alive_and_its_death_frees_it() {
    let store = store("holder");
    let got = service::acquire(
        &store,
        "heavy",
        &request("WG-1", 2_000),
        None,
        &|_, _, _| {},
        &|| false,
    )
    .expect("acquire");
    let stop = Arc::new(AtomicBool::new(false));
    let holder = {
        let (store, lease, stop) = (store.clone(), got.lease.clone(), Arc::clone(&stop));
        std::thread::spawn(move || {
            service::keep_alive(&store, &lease, 2_000, None, &|| true, &stop).expect("keep alive")
        })
    };
    // The job runs well past the 2 s ttl; a second caller still waits behind the live holder.
    std::thread::sleep(Duration::from_millis(3_300));
    let (_, standing) = service::enter(&store, "heavy", &request("WG-2", 2_000), service::now_ms())
        .expect("enter")
        .value;
    assert_eq!(standing, Standing::Waiting { position: 1 });

    // The holder is told to stop (the owner released): the lease is given back, WG-2 starts.
    stop.store(true, Ordering::SeqCst);
    let (until, _) = holder.join().expect("holder");
    assert_eq!(until, KeptUntil::Stopped);
    let queues = service::queues(&store, None, service::now_ms()).expect("queues");
    assert_eq!(queues[0].tickets.len(), 1, "only WG-2 is left");
    assert!(queues[0].tickets[0].granted_at.is_some(), "WG-2 holds now");
}

#[test]
fn a_holder_whose_owner_process_is_gone_releases_the_lease() {
    let store = store("owner");
    let got = service::acquire(
        &store,
        "heavy",
        &request("WG-1", 4_000),
        None,
        &|_, _, _| {},
        &|| false,
    )
    .expect("acquire");
    let stop = AtomicBool::new(false);
    let (until, finished) =
        service::keep_alive(&store, &got.lease, 4_000, None, &|| false, &stop).expect("keep alive");
    assert_eq!(until, KeptUntil::OwnerGone);
    assert_eq!(finished[0].outcome.as_str(), "released");
    let queues = service::queues(&store, None, service::now_ms()).expect("queues");
    assert!(queues[0].tickets.is_empty());
}

#[test]
fn an_inner_call_with_the_outer_lease_in_its_token_runs_at_once() {
    let store = store("nested");
    let now = service::now_ms();
    let (outer, _) = service::enter(&store, "heavy", &request("WG-1", 60_000), now)
        .expect("enter")
        .value;
    let named = |kind: &str, token: &str| {
        service::nested_lease(&store, kind, Some(token), now).expect("nested")
    };
    assert_eq!(
        named("heavy", &outer),
        Some(outer.clone()),
        "the held lease's token is honoured"
    );
    assert_eq!(named("gpu", &outer), None, "a token of another kind is not");
    assert_eq!(
        service::nested_lease(&store, "heavy", None, now).expect("none"),
        None
    );
    assert_eq!(
        named("heavy", "heavy-99"),
        None,
        "a lease that was never issued is not"
    );
    let (waiting, _) = service::enter(&store, "heavy", &request("WG-2", 60_000), now + 1)
        .expect("enter")
        .value;
    assert_eq!(
        named("heavy", &waiting),
        None,
        "a waiting ticket does not hold the slot"
    );
    service::leave(&store, &outer, now + 2).expect("release");
    assert_eq!(named("heavy", &outer), None, "a released lease is not");
}

#[test]
fn a_waiter_whose_call_was_killed_rejoins_by_task_and_keeps_its_place() {
    let store = store("rejoin");
    let now = service::now_ms();
    let join = |task: &str| Join {
        grace_ms: 600_000,
        ..request(task, 60_000)
    };
    let (holder, _) = service::enter(&store, "heavy", &join("WG-1"), now)
        .expect("holder")
        .value;
    let (killed, _) = service::enter(&store, "heavy", &join("WG-2"), now + 1)
        .expect("w2")
        .value;
    let (steady, _) = service::enter(&store, "heavy", &join("WG-3"), now + 2)
        .expect("w3")
        .value;
    // WG-2's tool call died; WG-3 keeps polling. Two minutes on, WG-2 asks again by task key.
    for at in [55_000, 110_000] {
        service::poll(&store, &holder, now + at, None).expect("holder heartbeats");
    }
    service::poll(&store, &steady, now + 120_000, None).expect("steady polls");
    let again = service::enter(&store, "heavy", &join("WG-2"), now + 120_001).expect("rejoin");
    assert_eq!(
        again.value.0, killed,
        "the same ticket, not a new one at the back"
    );
    assert_eq!(again.queue.tickets.len(), 3);
    assert_eq!(
        again.value.1,
        Standing::Waiting { position: 1 },
        "ahead of WG-3"
    );
}

#[test]
fn capacity_lets_that_many_callers_hold_at_once() {
    let store = store("capacity");
    let now = service::now_ms();
    service::configure(&store, "heavy", Some(2), None, None, now).expect("capacity");
    let mut standings = Vec::new();
    for task in ["WG-1", "WG-2", "WG-3"] {
        let entered = service::enter(&store, "heavy", &request(task, 60_000), now).expect("enter");
        standings.push(entered.value.1);
    }
    assert_eq!(
        standings,
        [
            Standing::Held,
            Standing::Held,
            Standing::Waiting { position: 1 }
        ]
    );
}

#[test]
fn a_wait_that_times_out_cancels_its_ticket_and_fails_as_busy() {
    let store = store("timeout");
    let now = service::now_ms();
    service::enter(&store, "heavy", &request("WG-1", 60_000), now).expect("holder");
    let err = service::acquire(
        &store,
        "heavy",
        &request("WG-2", 60_000),
        Some(Duration::from_millis(1)),
        &|_, _, _| {},
        &|| false,
    )
    .err()
    .expect("times out");
    assert_eq!(err.code.to_string(), "resource_busy");
    let queues = service::queues(&store, None, service::now_ms()).expect("queues");
    assert_eq!(queues[0].tickets.len(), 1, "only the holder is left");
}

#[test]
fn a_released_lease_records_its_wait_and_hold_on_the_task_and_shows_in_status() {
    let home = scratch("metrics-app");
    let mut app = App::open(Some(&home)).expect("open app");
    let ctx = human_context(Some("slots-test")).expect("context");
    wg_registry_feature::service::workspace_create(
        &mut app,
        &ctx,
        &wg_registry_feature::spec::registry::workspace_create_body("t", Some("T"), "WG", ""),
        true,
    )
    .expect("workspace");
    let created = wg_tasks_feature::service::task_create(
        &mut app,
        &ctx,
        None,
        &json!({"title": "slow build"}),
    )
    .expect("task");
    let key = s(get(&created, "key"));

    let store = Store::in_data_dir(app.paths.data_dir().as_str());
    let now = service::now_ms();
    let (lease, _) = service::enter(&store, "heavy", &request(&key, 60_000), now)
        .expect("enter")
        .value;
    let (waiter, _) = service::enter(&store, "heavy", &request(&key, 60_000), now + 500)
        .expect("enter waiter")
        .value;

    let status = status_document(
        &service::queues(&store, None, now + 4_000).expect("queues"),
        &[],
        now + 4_000,
    );
    assert_eq!(status["slots"][0]["holders"][0]["task"], key.as_str());
    assert_eq!(status["slots"][0]["holders"][0]["hold_secs"], 4.0);
    assert_eq!(status["slots"][0]["queue"][0]["lease"], waiter.as_str());

    let left = service::leave(&store, &lease, now + 4_000).expect("leave");
    let warnings = record_finished(&mut app, &ctx, None, &left.finished);
    assert!(warnings.is_empty(), "{warnings:?}");

    let selector = wg_metrics::spec::Selector::Tasks(vec![key.clone()]);
    let series = wg_metrics::service::series(&mut app, &ctx, None, &selector, Some("slot_*"))
        .expect("series");
    let document = wg_json::cli_json(&wg_metrics::spec::series_out(&series)).expect("json");
    assert!(document.contains("slot_hold_secs"), "{document}");
    assert!(document.contains("slot_wait_secs"), "{document}");
    assert!(
        document.contains(&lease),
        "the round is the lease: {document}"
    );

    let history = store.history(&["heavy".to_owned()]).expect("history");
    let stats = wg_slots::spec::view::stats_json(&history);
    assert_eq!(stats[0]["task"], key.as_str());
    assert_eq!(stats[0]["hold_total_secs"], 4.0);
}

#[test]
fn a_workgraph_job_waits_behind_an_agents_holder_and_runs_alone_after_it() {
    let home = scratch("job-slot");
    let app = App::open(Some(&home)).expect("open app");
    let store = Store::in_data_dir(app.paths.data_dir().as_str());
    let (agent, _) = service::enter(&store, "heavy", &request("WG-1", 60_000), service::now_ms())
        .expect("agent holds")
        .value;

    let entered = Arc::new(AtomicBool::new(false));
    let job = {
        let (entered, home) = (Arc::clone(&entered), home.clone());
        std::thread::spawn(move || {
            let app = App::open(Some(&home)).expect("open app in the job");
            let slot =
                wg_slots::service::job::JobSlot::enter(&app, None, "verification run", &|| false)
                    .expect("job slot");
            entered.store(true, Ordering::SeqCst);
            drop(slot);
        })
    };
    std::thread::sleep(Duration::from_millis(1_800));
    assert!(
        !entered.load(Ordering::SeqCst),
        "the job overlapped the agent's holder"
    );
    service::leave(&store, &agent, service::now_ms()).expect("agent releases");
    job.join().expect("job");
    assert!(
        entered.load(Ordering::SeqCst),
        "the job started once the agent released"
    );
    let queues = service::queues(&store, None, service::now_ms()).expect("queues");
    assert!(queues[0].tickets.is_empty(), "the job gave the slot back");
}

#[test]
fn the_hold_limit_is_set_per_kind_and_marks_a_long_holder_overdue_in_status() {
    let store = store("limit");
    let now = service::now_ms();
    service::configure(&store, "heavy", None, Some(Some(1_000)), None, now).expect("limit");
    service::enter(&store, "heavy", &request("WG-1", 60_000), now).expect("holder");
    let later = now + 5_000;
    let queues = service::queues(&store, None, later).expect("queues");
    let status = status_document(&queues, &[], later);
    assert_eq!(status["slots"][0]["hold_limit_secs"], 1.0);
    assert_eq!(status["slots"][0]["holders"][0]["overdue"], true);
}

/// Writes an executable named `file` into `dir`, the way a tool on `PATH` would be found.
fn make_tool(dir: &Path, file: &str) -> PathBuf {
    let path = dir.join(file);
    std::fs::write(&path, b"x").expect("write tool");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    path
}

#[test]
fn a_bare_program_resolves_to_the_first_match_on_the_callers_path_and_shows_in_status() {
    let first = scratch("resolve-first");
    let second = scratch("resolve-second");
    let tool = if cfg!(windows) {
        "wgtool.cmd"
    } else {
        "wgtool"
    };
    let in_first = make_tool(&first, tool);
    let in_second = make_tool(&second, tool);
    // The caller's PATH lists `second` first, so that copy must win, whatever the OS would search first.
    let path = std::env::join_paths([&second, &first]).expect("join PATH");
    let found = service::resolve_program_in(
        "wgtool",
        Some(path.as_os_str()),
        Some(OsStr::new(".EXE;.CMD")),
    )
    .expect("resolve");
    assert!(
        found
            .to_string_lossy()
            .eq_ignore_ascii_case(&in_second.to_string_lossy()),
        "{found:?}"
    );
    assert_ne!(found, in_first);

    let missing = service::resolve_program_in("no-such-tool", Some(path.as_os_str()), None);
    assert!(
        missing.is_err(),
        "a missing program is refused before anything starts"
    );

    let store = store("resolve-status");
    let now = service::now_ms();
    let (lease, _) = service::enter(&store, "heavy", &request("WG-1", 60_000), now)
        .expect("enter")
        .value;
    service::record_program(&store, &lease, &found.display().to_string()).expect("record");
    let status = status_document(
        &service::queues(&store, None, now).expect("queues"),
        &[],
        now,
    );
    let shown = status["slots"][0]["holders"][0]["program"]
        .as_str()
        .expect("program shown");
    assert!(
        shown.eq_ignore_ascii_case(&found.display().to_string()),
        "{shown}"
    );
    let text = wg_slots::spec::view::status_text(&status);
    assert!(text.contains("runs "), "{text}");
}
