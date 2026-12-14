//! The slot queue as values: tickets in arrival order, the rules that grant, expire and release
//! them, and the JSON the queue is stored and shown as. Every function takes the time as an
//! argument (milliseconds since the epoch), so the rules are tested without waiting.
//!
//! A ticket is either *waiting* or *held*. The first `capacity` tickets, in arrival order, are
//! held; the rest wait. A ticket stays alive by being touched: a waiting ticket must be touched
//! within its wait ttl and a held ticket within its hold ttl, or the next settle drops it and the
//! next waiter starts.

use serde_json::{Value, json};
use wg_types::WgError;

/// The kind a slot request names when it names none.
pub const DEFAULT_KIND: &str = "heavy";

/// How many tickets of a kind hold the slot at once when nothing else is configured.
pub const DEFAULT_CAPACITY: u32 = 1;

/// How long a holder may hold before `slot status` marks it overdue, in milliseconds. The limit
/// only marks: nothing is killed.
pub const DEFAULT_HOLD_LIMIT_MS: i64 = 30 * 60 * 1000;

/// How long a waiting ticket that is no longer polled keeps its place, in milliseconds, so a
/// waiter whose tool call was killed can rejoin by task key and keep its position.
pub const DEFAULT_GRACE_MS: i64 = 15 * 60 * 1000;

/// How long a lease without a holder process may go without a heartbeat or poll before it expires,
/// in milliseconds. It is the hold ttl of a lease taken through the `slot_acquire` tool (which has
/// no background holder) and the default for every kind; `slot capacity --idle-window` changes it
/// per kind.
pub const DEFAULT_IDLE_MS: i64 = 120 * 1000;

/// What the process that holds a lease reports about its work, so a waiter can tell a slow
/// holder from a hung one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    /// CPU time of the holder's job (every process of the command), in milliseconds.
    pub cpu_ms: Option<u64>,
    /// Bytes of output the command has written so far.
    pub out_bytes: u64,
}

/// How urgently a caller wants the slot. A waiting ticket is granted in priority order, then in
/// arrival order: an `owner` request goes ahead of every `normal` one already waiting, and a
/// `background` request goes behind them. Priority never takes a slot from a holder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Priority {
    /// The owner asked for this job now.
    Owner,
    /// The default.
    #[default]
    Normal,
    /// Work that may wait behind everything else.
    Background,
}

impl Priority {
    /// The words a caller may name, in order from most to least urgent.
    pub const NAMES: [&'static str; 3] = ["owner", "normal", "background"];

    /// The priority named by `text`; anything else is refused.
    pub fn parse(text: &str) -> Result<Self, WgError> {
        match text {
            "owner" => Ok(Self::Owner),
            "normal" => Ok(Self::Normal),
            "background" => Ok(Self::Background),
            other => Err(WgError::validation(format!(
                "priority must be one of owner, normal, background, not '{other}'"
            ))),
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Normal => "normal",
            Self::Background => "background",
        }
    }

    /// The grant rank: a lower rank is granted first.
    #[must_use]
    pub fn rank(self) -> u8 {
        match self {
            Self::Owner => 0,
            Self::Normal => 1,
            Self::Background => 2,
        }
    }
}

/// One caller's place in the queue.
#[derive(Clone, Debug, PartialEq)]
pub struct Ticket {
    /// `<kind>-<seq>`, what the caller holds and releases.
    pub lease: String,
    pub seq: u64,
    pub task: Option<String>,
    pub label: String,
    pub priority: Priority,
    pub enqueued_at: i64,
    /// When the ticket was granted the slot; `None` while it waits.
    pub granted_at: Option<i64>,
    /// The last time the caller proved it is alive (a join, a touch or the grant).
    pub heartbeat_at: i64,
    /// Milliseconds a waiting ticket may go untouched.
    pub wait_ttl: i64,
    /// Milliseconds a held ticket may go untouched.
    pub hold_ttl: i64,
    /// Milliseconds a waiting ticket keeps its place after it stops being polled.
    pub grace: i64,
    /// The latest activity the holder reported, with when the CPU time last changed and when
    /// output last grew.
    pub activity: Activity,
    pub cpu_changed_at: Option<i64>,
    pub out_at: Option<i64>,
    /// The executable the holder's command was resolved to (its full path), once it has started.
    pub program: Option<String>,
}

/// The queue of one kind.
#[derive(Clone, Debug, PartialEq)]
pub struct Queue {
    pub kind: String,
    pub capacity: u32,
    /// Milliseconds a holder may hold before it is marked overdue; `None` marks nothing.
    pub hold_limit: Option<i64>,
    /// Milliseconds a lease may go without a heartbeat or poll before it expires: the default hold
    /// ttl of a lease taken through the `slot_acquire` tool.
    pub idle_window: i64,
    pub next_seq: u64,
    /// In arrival order: this order is the FIFO.
    pub tickets: Vec<Ticket>,
}

/// How a ticket left the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The caller released it (or cancelled it while it waited).
    Released,
    /// A held ticket was not touched within its hold ttl.
    Expired,
    /// A waiting ticket was not touched within its wait ttl: the waiter died.
    Abandoned,
}

impl Outcome {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Released => "released",
            Self::Expired => "expired",
            Self::Abandoned => "abandoned",
        }
    }
}

/// A ticket that left the queue, with the time it waited and the time it held the slot.
#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    pub kind: String,
    pub lease: String,
    pub seq: u64,
    pub task: Option<String>,
    pub label: String,
    pub priority: Priority,
    pub outcome: Outcome,
    pub enqueued_at: i64,
    pub left_at: i64,
    pub wait_ms: i64,
    pub hold_ms: i64,
}

/// Where a lease stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// The caller holds the slot.
    Held,
    /// The caller waits; `position` counts from 1 (the next to be granted).
    Waiting { position: usize },
    /// The lease is not in the queue: released, expired or never issued.
    Gone,
}

/// A kind name: lower-case letters, digits, `-` and `_`, up to 32 characters, starting with a
/// letter or digit. It names a file, so nothing else is let through.
pub fn check_kind(kind: &str) -> Result<String, WgError> {
    let ok = !kind.is_empty()
        && kind.chars().count() <= 32
        && kind
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && !kind.starts_with(['-', '_']);
    if ok {
        Ok(kind.to_owned())
    } else {
        Err(WgError::validation(format!(
            "slot kind '{kind}' must be 1 to 32 characters of a-z, 0-9, '-' and '_', starting with a letter or digit"
        )))
    }
}

/// The kind a lease belongs to: everything before its last `-`.
pub fn kind_of_lease(lease: &str) -> Result<String, WgError> {
    match lease.rsplit_once('-') {
        Some((kind, seq)) if !seq.is_empty() && seq.chars().all(|c| c.is_ascii_digit()) => {
            check_kind(kind)
        }
        _ => Err(WgError::validation(format!(
            "'{lease}' is not a slot lease id (expected <kind>-<number>, such as heavy-12)"
        ))),
    }
}

impl Queue {
    /// An empty queue of `kind`.
    #[must_use]
    pub fn empty(kind: &str, capacity: u32) -> Self {
        Self {
            kind: kind.to_owned(),
            capacity: capacity.max(1),
            hold_limit: Some(DEFAULT_HOLD_LIMIT_MS),
            idle_window: DEFAULT_IDLE_MS,
            next_seq: 1,
            tickets: Vec::new(),
        }
    }

    fn held_count(&self) -> usize {
        self.tickets
            .iter()
            .filter(|ticket| ticket.granted_at.is_some())
            .count()
    }
}

/// What a caller asks for when it joins.
#[derive(Clone, Debug, PartialEq)]
pub struct Join {
    pub task: Option<String>,
    pub label: String,
    pub priority: Priority,
    pub wait_ttl_ms: i64,
    pub hold_ttl_ms: i64,
    pub grace_ms: i64,
}

/// The queue with a new ticket at its end, and the ticket's lease. Nothing is granted here; call
/// [`settle`] to grant and to drop what expired.
///
/// A request that names a task first looks for a *dormant* ticket of that task: a waiting ticket
/// its caller stopped polling (the agent's tool call was killed) that is still within its grace.
/// That ticket is taken over, so the caller keeps its position instead of going to the back.
#[must_use]
pub fn join(queue: &Queue, request: &Join, now: i64) -> (Queue, String) {
    if let Some(task) = request.task.as_deref()
        && let Some(found) = queue.tickets.iter().find(|ticket| {
            ticket.granted_at.is_none()
                && !alive(ticket, now)
                && ticket.task.as_deref() == Some(task)
        })
    {
        let lease = found.lease.clone();
        let mut next = queue.clone();
        if let Some(ticket) = next.tickets.iter_mut().find(|ticket| ticket.lease == lease) {
            ticket.heartbeat_at = now;
            ticket.label.clone_from(&request.label);
            ticket.priority = request.priority;
            ticket.wait_ttl = request.wait_ttl_ms.max(1);
            ticket.hold_ttl = request.hold_ttl_ms.max(1);
            ticket.grace = request.grace_ms.max(0);
        }
        return (next, lease);
    }
    let seq = queue.next_seq;
    let lease = format!("{}-{seq}", queue.kind);
    let mut next = queue.clone();
    next.next_seq = seq + 1;
    next.tickets.push(Ticket {
        lease: lease.clone(),
        seq,
        task: request.task.clone(),
        label: request.label.clone(),
        priority: request.priority,
        enqueued_at: now,
        granted_at: None,
        heartbeat_at: now,
        wait_ttl: request.wait_ttl_ms.max(1),
        hold_ttl: request.hold_ttl_ms.max(1),
        grace: request.grace_ms.max(0),
        activity: Activity::default(),
        cpu_changed_at: None,
        out_at: None,
        program: None,
    });
    (next, lease)
}

/// Whether the caller of `ticket` is still polling or heartbeating: its last touch is within the
/// ttl of its state. A waiting ticket that is not alive is dormant; a dormant ticket keeps its
/// place for its grace but is never granted the slot.
fn alive(ticket: &Ticket, now: i64) -> bool {
    ticket.heartbeat_at
        + if ticket.granted_at.is_some() {
            ticket.hold_ttl
        } else {
            ticket.wait_ttl
        }
        >= now
}

fn finished(queue: &Queue, ticket: &Ticket, outcome: Outcome, left_at: i64) -> Finished {
    Finished {
        kind: queue.kind.clone(),
        lease: ticket.lease.clone(),
        seq: ticket.seq,
        task: ticket.task.clone(),
        label: ticket.label.clone(),
        priority: ticket.priority,
        outcome,
        enqueued_at: ticket.enqueued_at,
        left_at,
        wait_ms: ticket.granted_at.unwrap_or(left_at) - ticket.enqueued_at,
        hold_ms: ticket.granted_at.map_or(0, |granted| left_at - granted),
    }
}

/// When a ticket leaves the queue: its last touch plus the ttl of its state, and for a waiting
/// ticket the grace as well.
fn expires_at(ticket: &Ticket) -> i64 {
    ticket.heartbeat_at
        + if ticket.granted_at.is_some() {
            ticket.hold_ttl
        } else {
            ticket.wait_ttl + ticket.grace
        }
}

/// The indices of the waiting tickets in the order they are granted: by priority, then by arrival.
fn grant_order(tickets: &[Ticket]) -> Vec<usize> {
    let mut waiting: Vec<usize> = (0..tickets.len())
        .filter(|&index| tickets[index].granted_at.is_none())
        .collect();
    waiting.sort_by_key(|&index| (tickets[index].priority.rank(), tickets[index].seq));
    waiting
}

/// Drops the tickets that were not touched in time, then grants the slot to the first waiters in
/// arrival order while there is capacity. Returns the new queue and the tickets that left.
#[must_use]
pub fn settle(queue: &Queue, now: i64) -> (Queue, Vec<Finished>) {
    let mut gone = Vec::new();
    let mut kept = Vec::new();
    for ticket in &queue.tickets {
        if expires_at(ticket) < now {
            let outcome = if ticket.granted_at.is_some() {
                Outcome::Expired
            } else {
                Outcome::Abandoned
            };
            gone.push(finished(queue, ticket, outcome, expires_at(ticket)));
        } else {
            kept.push(ticket.clone());
        }
    }
    let mut next = queue.clone();
    next.tickets = kept;
    let mut free = (next.capacity as usize).saturating_sub(next.held_count());
    for index in grant_order(&next.tickets) {
        if free == 0 {
            break;
        }
        let ticket = &mut next.tickets[index];
        if alive(ticket, now) {
            ticket.granted_at = Some(now);
            ticket.heartbeat_at = now;
            free -= 1;
        }
    }
    (next, gone)
}

/// Records the executable a held lease's command was resolved to, so `slot status` can show it.
/// Refused when the lease is not in the queue.
pub fn with_program(queue: &Queue, lease: &str, program: &str) -> Result<Queue, WgError> {
    let mut next = queue.clone();
    match next.tickets.iter_mut().find(|ticket| ticket.lease == lease) {
        Some(ticket) => {
            ticket.program = Some(program.to_owned());
            Ok(next)
        }
        None => Err(gone(lease)),
    }
}

/// Marks the lease alive: a waiting ticket gets a fresh wait ttl, a held one a fresh hold ttl.
/// Refused when the lease is not in the queue (it expired, was released or never existed).
pub fn touch(queue: &Queue, lease: &str, now: i64) -> Result<Queue, WgError> {
    touch_with(queue, lease, now, None)
}

/// [`touch`], also recording what the holder reports it has done: when its CPU time last changed
/// and when its output last grew are kept so `slot status` can show how long each has been still.
pub fn touch_with(
    queue: &Queue,
    lease: &str,
    now: i64,
    activity: Option<&Activity>,
) -> Result<Queue, WgError> {
    let mut next = queue.clone();
    match next.tickets.iter_mut().find(|ticket| ticket.lease == lease) {
        Some(ticket) => {
            ticket.heartbeat_at = now;
            if let Some(seen) = activity {
                if seen.cpu_ms != ticket.activity.cpu_ms || ticket.cpu_changed_at.is_none() {
                    ticket.cpu_changed_at = Some(now);
                }
                if seen.out_bytes != ticket.activity.out_bytes || ticket.out_at.is_none() {
                    ticket.out_at = Some(now);
                }
                ticket.activity = *seen;
            }
            Ok(next)
        }
        None => Err(gone(lease)),
    }
}

fn gone(lease: &str) -> WgError {
    WgError::not_found(format!(
        "lease {lease} is not in the queue: it was released, it expired without a heartbeat, or it was never issued"
    ))
}

/// Takes the lease out of the queue (a held lease gives the slot back, a waiting one cancels), then
/// settles so the next waiter starts at once. Refused when the lease is not in the queue.
pub fn release(queue: &Queue, lease: &str, now: i64) -> Result<(Queue, Vec<Finished>), WgError> {
    let Some(ticket) = queue.tickets.iter().find(|ticket| ticket.lease == lease) else {
        return Err(gone(lease));
    };
    let left = finished(queue, ticket, Outcome::Released, now);
    let mut next = queue.clone();
    next.tickets.retain(|ticket| ticket.lease != lease);
    let (next, mut others) = settle(&next, now);
    others.insert(0, left);
    Ok((next, others))
}

/// The queue with a new capacity (at least 1). Holders are never evicted by lowering it.
#[must_use]
pub fn with_capacity(queue: &Queue, capacity: u32) -> Queue {
    let mut next = queue.clone();
    next.capacity = capacity.max(1);
    next
}

/// The queue with a new hold limit in milliseconds (`None` turns the overdue mark off).
#[must_use]
pub fn with_hold_limit(queue: &Queue, limit_ms: Option<i64>) -> Queue {
    let mut next = queue.clone();
    next.hold_limit = limit_ms;
    next
}

/// The queue with a new idle window in milliseconds (at least 1).
#[must_use]
pub fn with_idle_window(queue: &Queue, idle_ms: i64) -> Queue {
    let mut next = queue.clone();
    next.idle_window = idle_ms.max(1);
    next
}

/// Whether a held ticket has gone so long without a heartbeat that it is stale: its idle time is at
/// least half its hold ttl. A stale holder is about to expire unless something polls it.
fn is_stale(ticket: &Ticket, now: i64) -> bool {
    ticket.granted_at.is_some() && 2 * (now - ticket.heartbeat_at) >= ticket.hold_ttl
}

/// Where `lease` stands in `queue`. The position counts the waiting tickets ahead whose callers
/// are still polling, so dormant tickets do not hold anyone back.
#[must_use]
pub fn standing(queue: &Queue, lease: &str, now: i64) -> Standing {
    let Some(mine) = queue.tickets.iter().find(|ticket| ticket.lease == lease) else {
        return Standing::Gone;
    };
    if mine.granted_at.is_some() {
        return Standing::Held;
    }
    let mut position = 0;
    for index in grant_order(&queue.tickets) {
        let ticket = &queue.tickets[index];
        if alive(ticket, now) || ticket.lease == lease {
            position += 1;
        }
        if ticket.lease == lease {
            return Standing::Waiting { position };
        }
    }
    Standing::Gone
}

fn secs(ms: i64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let value = ms as f64 / 1000.0;
    (value * 10.0).round() / 10.0
}

/// The queue as the status document: holders first, then the waiting tickets in order, with how
/// long each has waited and held. A holder past the hold limit is marked `overdue`, and a holder
/// that reported activity shows its CPU time and how long its CPU time and its output have been
/// still, which tells a slow job from a hung one.
#[must_use]
pub fn status_json(queue: &Queue, now: i64) -> Value {
    let row = |ticket: &Ticket, position: Option<usize>| {
        let held = ticket.granted_at.is_some();
        let hold_ms = ticket.granted_at.map(|granted| now - granted);
        let reported = held && ticket.cpu_changed_at.is_some();
        json!({
            "lease": ticket.lease,
            "task": ticket.task,
            "label": ticket.label,
            "priority": ticket.priority.as_str(),
            "state": if held { "held" } else if alive(ticket, now) { "waiting" } else { "dormant" },
            "position": position,
            "wait_secs": secs(ticket.granted_at.unwrap_or(now) - ticket.enqueued_at),
            "hold_secs": hold_ms.map(secs),
            "overdue": held && queue.hold_limit.zip(hold_ms).is_some_and(|(limit, held_for)| held_for > limit),
            "idle_secs": secs(now - ticket.heartbeat_at),
            "stale": is_stale(ticket, now),
            "expires_in_secs": secs(expires_at(ticket) - now),
            "cpu_secs": if reported { ticket.activity.cpu_ms.map(|ms| secs(i64::try_from(ms).unwrap_or(i64::MAX))) } else { None },
            "cpu_still_secs": if reported { ticket.cpu_changed_at.map(|at| secs(now - at)) } else { None },
            "output_bytes": if reported { Some(ticket.activity.out_bytes) } else { None },
            "output_still_secs": if reported { ticket.out_at.map(|at| secs(now - at)) } else { None },
            "program": ticket.program,
        })
    };
    let holders: Vec<Value> = queue
        .tickets
        .iter()
        .filter(|ticket| ticket.granted_at.is_some())
        .map(|ticket| row(ticket, None))
        .collect();
    // A waiter that stopped polling is not listed: it is no longer in line, and its ticket is kept
    // only so a rejoin by task key within its grace takes the place back. It is never granted.
    let mut position = 0;
    let waiting: Vec<Value> = grant_order(&queue.tickets)
        .into_iter()
        .map(|index| &queue.tickets[index])
        .filter(|ticket| alive(ticket, now))
        .map(|ticket| {
            position += 1;
            row(ticket, Some(position))
        })
        .collect();
    json!({
        "kind": queue.kind,
        "capacity": queue.capacity,
        "hold_limit_secs": queue.hold_limit.map(secs),
        "idle_window_secs": secs(queue.idle_window),
        "free":(queue.capacity as usize).saturating_sub(holders.len()),
        "holders": holders,
        "queue": waiting,
    })
}

/// A finished ticket as a JSON object (one line of the history file).
#[must_use]
pub fn finished_json(done: &Finished) -> Value {
    json!({
        "kind": done.kind,
        "lease": done.lease,
        "seq": done.seq,
        "task": done.task,
        "label": done.label,
        "priority": done.priority.as_str(),
        "outcome": done.outcome.as_str(),
        "enqueued_at": done.enqueued_at,
        "left_at": done.left_at,
        "wait_ms": done.wait_ms,
        "hold_ms": done.hold_ms,
    })
}

/// A finished ticket read back from [`finished_json`]; `None` for a row that does not parse.
#[must_use]
pub fn finished_from_json(value: &Value) -> Option<Finished> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let number = |key: &str| value.get(key).and_then(Value::as_i64);
    Some(Finished {
        kind: text("kind")?,
        lease: text("lease")?,
        seq: value.get("seq").and_then(Value::as_u64)?,
        task: text("task"),
        label: text("label").unwrap_or_default(),
        priority: text("priority")
            .and_then(|name| Priority::parse(&name).ok())
            .unwrap_or_default(),
        outcome: match text("outcome")?.as_str() {
            "released" => Outcome::Released,
            "expired" => Outcome::Expired,
            "abandoned" => Outcome::Abandoned,
            _ => return None,
        },
        enqueued_at: number("enqueued_at")?,
        left_at: number("left_at")?,
        wait_ms: number("wait_ms")?,
        hold_ms: number("hold_ms")?,
    })
}

/// The queue as stored.
#[must_use]
pub fn queue_json(queue: &Queue) -> Value {
    let tickets: Vec<Value> = queue
        .tickets
        .iter()
        .map(|ticket| {
            json!({
                "lease": ticket.lease,
                "seq": ticket.seq,
                "task": ticket.task,
                "label": ticket.label,
                "priority": ticket.priority.as_str(),
                "enqueued_at": ticket.enqueued_at,
                "granted_at": ticket.granted_at,
                "heartbeat_at": ticket.heartbeat_at,
                "wait_ttl": ticket.wait_ttl,
                "hold_ttl": ticket.hold_ttl,
                "grace": ticket.grace,
                "cpu_ms": ticket.activity.cpu_ms,
                "out_bytes": ticket.activity.out_bytes,
                "cpu_changed_at": ticket.cpu_changed_at,
                "out_at": ticket.out_at,
                "program": ticket.program,
            })
        })
        .collect();
    json!({
        "kind": queue.kind,
        "capacity": queue.capacity,
        "hold_limit": queue.hold_limit,
        "idle_window": queue.idle_window,
        "next_seq": queue.next_seq,
        "tickets": tickets,
    })
}

/// The queue read back from [`queue_json`]. A file that does not parse is an error rather than an
/// empty queue, so a damaged file is never mistaken for a free slot.
pub fn queue_from_json(kind: &str, value: &Value) -> Result<Queue, WgError> {
    let bad = |what: &str| WgError::workgraph(format!("slot queue '{kind}' is damaged: {what}"));
    let mut queue = Queue::empty(
        kind,
        u32::try_from(value.get("capacity").and_then(Value::as_u64).unwrap_or(1)).unwrap_or(1),
    );
    if let Some(limit) = value.get("hold_limit") {
        queue.hold_limit = limit.as_i64();
    }
    if let Some(idle) = value.get("idle_window").and_then(Value::as_i64) {
        queue.idle_window = idle.max(1);
    }
    queue.next_seq = value
        .get("next_seq")
        .and_then(Value::as_u64)
        .ok_or_else(|| bad("next_seq"))?;
    for item in value
        .get("tickets")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("tickets"))?
    {
        let number = |key: &str| {
            item.get(key)
                .and_then(Value::as_i64)
                .ok_or_else(|| bad(key))
        };
        queue.tickets.push(Ticket {
            lease: item
                .get("lease")
                .and_then(Value::as_str)
                .ok_or_else(|| bad("lease"))?
                .to_owned(),
            seq: item
                .get("seq")
                .and_then(Value::as_u64)
                .ok_or_else(|| bad("seq"))?,
            task: item.get("task").and_then(Value::as_str).map(str::to_owned),
            label: item
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            priority: item
                .get("priority")
                .and_then(Value::as_str)
                .and_then(|name| Priority::parse(name).ok())
                .unwrap_or_default(),
            enqueued_at: number("enqueued_at")?,
            granted_at: item.get("granted_at").and_then(Value::as_i64),
            heartbeat_at: number("heartbeat_at")?,
            wait_ttl: number("wait_ttl")?,
            hold_ttl: number("hold_ttl")?,
            grace: item.get("grace").and_then(Value::as_i64).unwrap_or(0),
            activity: Activity {
                cpu_ms: item.get("cpu_ms").and_then(Value::as_u64),
                out_bytes: item.get("out_bytes").and_then(Value::as_u64).unwrap_or(0),
            },
            cpu_changed_at: item.get("cpu_changed_at").and_then(Value::as_i64),
            out_at: item.get("out_at").and_then(Value::as_i64),
            program: item
                .get("program")
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
    }
    Ok(queue)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standing(queue: &Queue, lease: &str) -> Standing {
        super::standing(queue, lease, 0)
    }

    fn request(task: &str) -> Join {
        Join {
            task: Some(task.to_owned()),
            label: String::new(),
            priority: Priority::Normal,
            wait_ttl_ms: 30_000,
            hold_ttl_ms: 60_000,
            grace_ms: 0,
        }
    }

    fn with_grace(task: &str, grace_ms: i64) -> Join {
        Join {
            grace_ms,
            ..request(task)
        }
    }

    fn leased(queue: &Queue, task: &str, now: i64) -> (Queue, String) {
        let (queue, lease) = join(queue, &request(task), now);
        let (queue, _) = settle(&queue, now);
        (queue, lease)
    }

    #[test]
    fn the_first_caller_holds_and_the_rest_wait_in_arrival_order() {
        let queue = Queue::empty("heavy", 1);
        let (queue, a) = leased(&queue, "WG-1", 0);
        let (queue, b) = leased(&queue, "WG-2", 10);
        let (queue, c) = leased(&queue, "WG-3", 20);
        assert_eq!(standing(&queue, &a), Standing::Held);
        assert_eq!(standing(&queue, &b), Standing::Waiting { position: 1 });
        assert_eq!(standing(&queue, &c), Standing::Waiting { position: 2 });
        let (queue, done) = release(&queue, &a, 100).expect("release");
        assert_eq!(done[0].outcome, Outcome::Released);
        assert_eq!(done[0].hold_ms, 100);
        assert_eq!(standing(&queue, &b), Standing::Held);
        assert_eq!(standing(&queue, &c), Standing::Waiting { position: 1 });
    }

    #[test]
    fn capacity_lets_that_many_hold_at_once() {
        let queue = Queue::empty("heavy", 2);
        let (queue, a) = leased(&queue, "WG-1", 0);
        let (queue, b) = leased(&queue, "WG-2", 1);
        let (queue, c) = leased(&queue, "WG-3", 2);
        assert_eq!(standing(&queue, &a), Standing::Held);
        assert_eq!(standing(&queue, &b), Standing::Held);
        assert_eq!(standing(&queue, &c), Standing::Waiting { position: 1 });
    }

    #[test]
    fn a_holder_that_stops_heartbeating_loses_the_slot_to_the_next_waiter() {
        let queue = Queue::empty("heavy", 1);
        let (queue, a) = leased(&queue, "WG-1", 0);
        let (queue, b) = leased(&queue, "WG-2", 5_000);
        let queue = touch(&queue, &b, 50_000).expect("the waiter heartbeats");
        // The holder's ttl is 60 s and it has not been touched since 0.
        let (queue, done) = settle(&queue, 61_000);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].lease, a);
        assert_eq!(done[0].outcome, Outcome::Expired);
        assert_eq!(done[0].hold_ms, 60_000);
        assert_eq!(standing(&queue, &b), Standing::Held);
        assert_eq!(standing(&queue, &a), Standing::Gone);
    }

    #[test]
    fn a_heartbeat_keeps_a_holder_alive_past_its_ttl() {
        let queue = Queue::empty("heavy", 1);
        let (queue, a) = leased(&queue, "WG-1", 0);
        let queue = touch(&queue, &a, 50_000).expect("touch");
        let (queue, done) = settle(&queue, 100_000);
        assert!(done.is_empty());
        assert_eq!(standing(&queue, &a), Standing::Held);
    }

    #[test]
    fn a_waiter_that_stops_polling_is_dropped_and_does_not_block_those_behind_it() {
        let queue = Queue::empty("heavy", 1);
        let (queue, a) = leased(&queue, "WG-1", 0);
        let (queue, b) = leased(&queue, "WG-2", 1_000);
        let (queue, c) = leased(&queue, "WG-3", 2_000);
        let queue = touch(&queue, &a, 40_000).expect("touch a");
        let queue = touch(&queue, &c, 40_000).expect("touch c");
        let (queue, done) = settle(&queue, 40_000);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].lease, b);
        assert_eq!(done[0].outcome, Outcome::Abandoned);
        let (queue, _) = release(&queue, &a, 41_000).expect("release");
        assert_eq!(standing(&queue, &c), Standing::Held);
    }

    #[test]
    fn a_lease_that_is_not_in_the_queue_is_refused() {
        let queue = Queue::empty("heavy", 1);
        assert!(touch(&queue, "heavy-9", 0).is_err());
        assert!(release(&queue, "heavy-9", 0).is_err());
    }

    #[test]
    fn lowering_the_capacity_keeps_the_holders() {
        let queue = Queue::empty("heavy", 2);
        let (queue, a) = leased(&queue, "WG-1", 0);
        let (queue, b) = leased(&queue, "WG-2", 0);
        let queue = with_capacity(&queue, 1);
        let (queue, _) = settle(&queue, 1);
        assert_eq!(standing(&queue, &a), Standing::Held);
        assert_eq!(standing(&queue, &b), Standing::Held);
        let (queue, c) = leased(&queue, "WG-3", 2);
        assert_eq!(standing(&queue, &c), Standing::Waiting { position: 1 });
    }

    #[test]
    fn the_stored_form_reads_back_the_same_queue() {
        let queue = Queue::empty("heavy", 2);
        let (queue, _) = leased(&queue, "WG-1", 0);
        let (queue, _) = leased(&queue, "WG-2", 7);
        let back = queue_from_json("heavy", &queue_json(&queue)).expect("parses");
        assert_eq!(back, queue);
        assert!(queue_from_json("heavy", &json!({"capacity": 1})).is_err());
    }

    #[test]
    fn kinds_and_leases_are_checked() {
        assert!(check_kind("heavy").is_ok());
        assert!(check_kind("gpu-2").is_ok());
        assert!(check_kind("../x").is_err());
        assert!(check_kind("").is_err());
        assert_eq!(kind_of_lease("gpu-2-17").expect("kind"), "gpu-2");
        assert!(kind_of_lease("heavy").is_err());
        assert!(kind_of_lease("heavy-x").is_err());
    }

    #[test]
    fn status_lists_holders_then_the_queue_with_times() {
        let queue = Queue::empty("heavy", 1);
        let (queue, _) = leased(&queue, "WG-1", 0);
        let (queue, _) = leased(&queue, "WG-2", 2_000);
        let status = status_json(&queue, 5_000);
        assert_eq!(status["holders"][0]["task"], "WG-1");
        assert_eq!(status["holders"][0]["hold_secs"], 5.0);
        assert_eq!(status["queue"][0]["task"], "WG-2");
        assert_eq!(status["queue"][0]["position"], 1);
        assert_eq!(status["queue"][0]["wait_secs"], 3.0);
        assert_eq!(status["free"], 0);
    }

    #[test]
    fn a_waiter_killed_while_queued_leaves_the_status_within_its_ttl_and_is_never_granted() {
        let queue = Queue::empty("heavy", 1);
        let (queue, a) = leased(&queue, "WG-1", 0);
        // WG-2 is killed while queued and never polls again; WG-3 keeps polling behind it.
        let (queue, dead) = leased(&queue, "WG-2", 1_000);
        let (queue, live) = leased(&queue, "WG-3", 2_000);
        let queue = touch(&queue, &live, 25_000).expect("touch live waiter");
        let queue = touch(&queue, &a, 25_000).expect("touch holder");
        // Within its wait ttl (30 s) the dead waiter is still listed; after it, it is not.
        assert_eq!(
            status_json(&queue, 25_000)["queue"]
                .as_array()
                .map(Vec::len),
            Some(2)
        );
        let status = status_json(&queue, 40_000);
        let listed = status["queue"].as_array().expect("queue");
        assert_eq!(listed.len(), 1, "only the live waiter is listed");
        assert_eq!(listed[0]["lease"], live.as_str());
        assert_eq!(listed[0]["position"], 1);
        // The holder ends: the dead waiter at the head is skipped and the live one is granted.
        let (queue, done) = release(&queue, &a, 41_000).expect("release holder");
        assert_eq!(standing(&queue, &live), Standing::Held);
        assert!(
            done.iter()
                .any(|d| d.lease == dead && d.outcome == Outcome::Abandoned),
            "the dead waiter left as abandoned"
        );
        assert!(done.iter().all(|d| d.lease != live));
    }

    #[test]
    fn a_waiter_that_rejoins_by_task_within_its_grace_keeps_its_place() {
        let queue = Queue::empty("heavy", 1);
        let (queue, a) = leased(&queue, "WG-1", 0);
        let (queue, b) = join(&queue, &with_grace("WG-2", 600_000), 1_000);
        let (queue, c) = join(&queue, &with_grace("WG-3", 600_000), 2_000);
        // The tool call that polled for WG-2 was killed at ~1 s; WG-3 keeps polling.
        let queue = touch(&queue, &c, 100_000).expect("c polls");
        let queue = touch(&queue, &a, 100_000).expect("a heartbeats");
        let (queue, done) = settle(&queue, 100_000);
        assert!(
            done.is_empty(),
            "the dormant ticket is kept within its grace"
        );
        assert_eq!(
            super::standing(&queue, &c, 100_000),
            Standing::Waiting { position: 1 }
        );

        // The holder ends: the dormant ticket is not granted, WG-3 behind it is.
        let (queue, _) = release(&queue, &a, 101_000).expect("release");
        assert_eq!(super::standing(&queue, &c, 101_000), Standing::Held);

        // WG-2 starts again with the same task key and takes its old ticket back.
        let (queue, again) = join(&queue, &with_grace("WG-2", 600_000), 102_000);
        assert_eq!(again, b, "the same lease, not a new ticket at the back");
        assert_eq!(queue.tickets.len(), 2);
        assert_eq!(
            super::standing(&queue, &again, 102_000),
            Standing::Waiting { position: 1 }
        );
    }

    #[test]
    fn a_dormant_ticket_is_dropped_after_its_grace_and_a_live_waiter_is_never_adopted() {
        let queue = Queue::empty("heavy", 1);
        let (queue, _a) = leased(&queue, "WG-1", 0);
        let (queue, b) = join(&queue, &with_grace("WG-2", 60_000), 1_000);
        // Still polling (alive): a second caller with the same task gets its own ticket.
        let (queue, other) = join(&queue, &with_grace("WG-2", 60_000), 2_000);
        assert_ne!(other, b);
        let queue = touch(&queue, "heavy-1", 200_000).expect("holder");
        let (queue, done) = settle(&queue, 200_000);
        assert_eq!(done.len(), 2, "both waiters went past ttl + grace");
        assert!(done.iter().all(|d| d.outcome == Outcome::Abandoned));
        let (_, fresh) = join(&queue, &with_grace("WG-2", 60_000), 200_001);
        assert_ne!(fresh, b, "an expired ticket is not adopted");
    }

    #[test]
    fn a_holder_past_the_hold_limit_is_overdue_and_shows_whether_it_still_works() {
        let queue = with_hold_limit(&Queue::empty("heavy", 1), Some(10_000));
        let (queue, a) = leased(&queue, "WG-1", 0);
        let busy = Activity {
            cpu_ms: Some(5_000),
            out_bytes: 100,
        };
        let queue = touch_with(&queue, &a, 4_000, Some(&busy)).expect("report");
        let busy_later = Activity {
            cpu_ms: Some(9_000),
            out_bytes: 100,
        };
        let queue = touch_with(&queue, &a, 12_000, Some(&busy_later)).expect("report");
        let status = status_json(&queue, 14_000);
        let holder = &status["holders"][0];
        assert_eq!(holder["overdue"], true);
        assert_eq!(holder["cpu_secs"], 9.0);
        assert_eq!(holder["cpu_still_secs"], 2.0, "cpu moved at 12 s");
        assert_eq!(holder["output_still_secs"], 10.0, "no output since 4 s");
        let calm = status_json(&queue, 9_000);
        assert_eq!(calm["holders"][0]["overdue"], false);
        let unlimited = with_hold_limit(&queue, None);
        assert_eq!(
            status_json(&unlimited, 99_000)["holders"][0]["overdue"],
            false
        );
    }

    #[test]
    fn a_tool_lease_with_no_heartbeat_expires_after_the_idle_window_and_the_next_waiter_starts() {
        // The slot_acquire tool joins with the kind's idle window as its hold ttl.
        let idle = DEFAULT_IDLE_MS;
        let request = Join {
            task: Some(String::from("WG-1")),
            label: String::new(),
            priority: Priority::Normal,
            wait_ttl_ms: 300_000,
            hold_ttl_ms: idle,
            grace_ms: 0,
        };
        let queue = Queue::empty("heavy", 1);
        let (queue, a) = join(&queue, &request, 0);
        let (queue, _) = settle(&queue, 0);
        let (queue, b) = join(&queue, &request_for("WG-2", idle), 1_000);
        // The waiter polls; the tool holder never does.
        let queue = touch(&queue, &b, idle).expect("waiter polls");
        let (queue, done) = settle(&queue, idle + 1);
        assert_eq!(done.len(), 1, "only the idle holder expires");
        assert_eq!(done[0].lease, a);
        assert_eq!(done[0].outcome, Outcome::Expired);
        assert_eq!(super::standing(&queue, &b, idle + 1), Standing::Held);
    }

    #[test]
    fn a_tool_lease_that_is_polled_keeps_its_slot_and_is_flagged_stale_before_it_expires() {
        let idle = DEFAULT_IDLE_MS;
        let request = Join {
            task: None,
            label: String::new(),
            priority: Priority::Normal,
            wait_ttl_ms: 300_000,
            hold_ttl_ms: idle,
            grace_ms: 0,
        };
        let queue = Queue::empty("heavy", 1);
        let (queue, a) = join(&queue, &request, 0);
        let (queue, _) = settle(&queue, 0);
        // Half the idle window without a poll: stale, still held.
        let status = status_json(&queue, idle / 2);
        assert_eq!(status["holders"][0]["stale"], true);
        assert_eq!(status["holders"][0]["idle_secs"], 60.0);
        assert_eq!(status["holders"][0]["expires_in_secs"], 60.0);
        assert_eq!(status["idle_window_secs"], 120.0);
        // A poll before the window ends renews the lease and clears the flag.
        let queue = touch(&queue, &a, idle / 2).expect("poll");
        let status = status_json(&queue, idle / 2 + 1_000);
        assert_eq!(status["holders"][0]["stale"], false);
        let (_, done) = settle(&queue, idle / 2 + idle - 1);
        assert!(done.is_empty());
    }

    fn with_priority(task: &str, priority: Priority) -> Join {
        Join {
            priority,
            ..request(task)
        }
    }

    #[test]
    fn an_owner_waiter_goes_ahead_of_earlier_normal_and_background_waiters_and_never_takes_a_holder_slot()
     {
        let queue = Queue::empty("heavy", 1);
        let (queue, holder) = leased(&queue, "WG-1", 0);
        let (queue, normal) = leased(&queue, "WG-2", 10);
        let (queue, background) = join(&queue, &with_priority("WG-3", Priority::Background), 20);
        let (queue, _) = settle(&queue, 20);
        let (queue, owner) = join(&queue, &with_priority("WG-4", Priority::Owner), 30);
        let (queue, _) = settle(&queue, 30);
        assert_eq!(standing(&queue, &holder), Standing::Held);
        assert_eq!(standing(&queue, &owner), Standing::Waiting { position: 1 });
        assert_eq!(standing(&queue, &normal), Standing::Waiting { position: 2 });
        assert_eq!(
            standing(&queue, &background),
            Standing::Waiting { position: 3 }
        );
        let listed = status_json(&queue, 40);
        assert_eq!(listed["queue"][0]["priority"], "owner");
        assert_eq!(listed["queue"][1]["priority"], "normal");
        assert_eq!(listed["queue"][2]["priority"], "background");
        let (queue, _) = release(&queue, &holder, 100).expect("release");
        assert_eq!(standing(&queue, &owner), Standing::Held);
        assert_eq!(standing(&queue, &normal), Standing::Waiting { position: 1 });
        assert_eq!(
            standing(&queue, &background),
            Standing::Waiting { position: 2 }
        );
        let (queue, done) = release(&queue, &owner, 200).expect("release");
        assert_eq!(done[0].priority, Priority::Owner);
        assert_eq!(standing(&queue, &normal), Standing::Held);
    }

    #[test]
    fn the_priority_is_one_of_three_names_and_survives_the_stored_form() {
        assert_eq!(Priority::parse("owner"), Ok(Priority::Owner));
        assert!(Priority::parse("urgent").is_err());
        let queue = Queue::empty("heavy", 1);
        let (queue, _) = join(&queue, &with_priority("WG-9", Priority::Background), 0);
        let back = queue_from_json("heavy", &queue_json(&queue)).expect("read back");
        assert_eq!(back.tickets[0].priority, Priority::Background);
    }

    fn request_for(task: &str, hold_ttl_ms: i64) -> Join {
        Join {
            task: Some(task.to_owned()),
            label: String::new(),
            priority: Priority::Normal,
            wait_ttl_ms: 300_000,
            hold_ttl_ms,
            grace_ms: 0,
        }
    }
}
