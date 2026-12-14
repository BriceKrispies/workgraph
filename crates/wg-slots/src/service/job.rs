//! The heavy slot for Workgraph's own heavy jobs (verification runs, stack integration and stack
//! verification), so they queue behind the agents' holders and never overlap them. A job takes
//! the slot with [`JobSlot::enter`] before it starts its work, keeps it alive from a heartbeat
//! thread, and gives it back with [`JobSlot::finish`] (or by dropping it) when the work is done.
//! A job that runs inside another job's slot on the same thread (an agent run that verifies)
//! takes no second ticket, so nesting never deadlocks.

use std::cell::Cell;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use wg_runtime::{App, RequestContext};
use wg_types::WgError;

use super::record::record_finished;
use super::{Store, acquire, beat_every, leave, now_ms, poll};
use crate::spec::queue::{DEFAULT_KIND, Finished, Join, Priority};

/// How long a job's lease survives without a heartbeat; the heartbeat thread beats several times
/// within it.
const JOB_TTL_MS: i64 = 60_000;

thread_local! {
    /// Whether this thread already runs inside a job slot.
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

/// A job's hold on the heavy slot.
pub struct JobSlot {
    store: Store,
    lease: Option<String>,
    beat: Option<(mpsc::Sender<()>, JoinHandle<Vec<Finished>>)>,
    finished: Vec<Finished>,
    owns_inside: bool,
}

impl JobSlot {
    /// Waits for the heavy slot and returns the hold on it. `task` (a key or id) and `label` show
    /// in `slot status`; `cancelled` is polled while waiting and ends the wait with an error.
    /// A thread that is already inside a job slot gets a hold that does nothing.
    pub fn enter(
        app: &App,
        task: Option<&str>,
        label: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, WgError> {
        let store = Store::in_data_dir(app.paths.data_dir().as_str());
        if INSIDE.with(Cell::get) {
            return Ok(Self {
                store,
                lease: None,
                beat: None,
                finished: Vec::new(),
                owns_inside: false,
            });
        }
        let request = Join {
            task: task.map(str::to_owned),
            label: label.to_owned(),
            priority: Priority::Normal,
            wait_ttl_ms: 30_000,
            hold_ttl_ms: JOB_TTL_MS,
            grace_ms: 0,
        };
        let got = acquire(
            &store,
            DEFAULT_KIND,
            &request,
            None,
            &|_, _, _| {},
            cancelled,
        )?;
        let (stop, stopped) = mpsc::channel::<()>();
        let beat = {
            let (store, lease) = (store.clone(), got.lease.clone());
            std::thread::spawn(move || {
                let mut finished = Vec::new();
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    stopped.recv_timeout(beat_every(JOB_TTL_MS))
                {
                    if let Ok(polled) = poll(&store, &lease, now_ms(), None) {
                        finished.extend(polled.finished);
                    }
                }
                finished
            })
        };
        INSIDE.with(|inside| inside.set(true));
        Ok(Self {
            store,
            lease: Some(got.lease),
            beat: Some((stop, beat)),
            finished: got.finished,
            owns_inside: true,
        })
    }

    /// Gives the slot back and records the wait and hold time on the task. A task that cannot be
    /// written to is not an error.
    pub fn finish(mut self, app: &mut App, context: &RequestContext) {
        self.release();
        let finished = std::mem::take(&mut self.finished);
        let _ = record_finished(app, context, None, &finished);
    }

    fn release(&mut self) {
        if let Some((stop, beat)) = self.beat.take() {
            let _ = stop.send(());
            self.finished.extend(beat.join().unwrap_or_default());
        }
        if let Some(lease) = self.lease.take()
            && let Ok(left) = leave(&self.store, &lease, now_ms())
        {
            self.finished.extend(left.finished);
        }
        if self.owns_inside {
            INSIDE.with(|inside| inside.set(false));
            self.owns_inside = false;
        }
    }
}

impl Drop for JobSlot {
    fn drop(&mut self) {
        self.release();
    }
}

/// How long a cancelled wait takes to notice, in the worst case.
pub const CANCEL_LATENCY: Duration = super::POLL;
