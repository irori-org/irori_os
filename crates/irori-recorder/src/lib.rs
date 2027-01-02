//! Entity history on disk, in the home's `irori.db`.
//!
//! Each real change is appended to `state_history`, so a later start still has it. A sensor
//! that measures or counts also gets a five-minute summary, kept as long as the raw changes,
//! and an hourly summary kept for longer — forever, unless the home says otherwise. One thread
//! owns the connection. Everyone else sends it a message — save, forget, read, or stop — and
//! the messages are applied in the order they were sent, so a read sees the saves that were
//! asked for before it. A burst of saves shares one transaction. When too many saves are
//! waiting, a new change is dropped and counted rather than making the event loop wait.
//! Forgetting an entity and reading its history are not dropped, and they are not stuck behind
//! a full save queue: a missed sample is a gap, and a forgotten delete would leave rows for
//! something that has left the home.
//!
//! Automation traces are not stored here. The Automations extension keeps its own runs.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use irori_types::{ContextId, EntityId, EntityState, ExtensionId, StateClass, Timestamp};
use rusqlite::Connection;

mod stats;

pub use stats::SummaryPoint;

#[cfg(test)]
use jiff::ToSpan as _;

/// How long detailed history is kept when a home does not say otherwise. Ten days, which is
/// Home Assistant's raw window: the changes themselves, and the five-minute summaries.
pub const DEFAULT_RETAIN_DAYS: u32 = 10;

/// The most changes one read returns. The newest are kept, and they come back oldest first.
pub const MAX_RETURNED: usize = 2_000;

/// An entity's changes, and whether older ones were left out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changes {
    /// Oldest first.
    pub states: Vec<EntityState>,
    /// There were more than [`MAX_RETURNED`] since the time asked for, and the oldest of them
    /// were left out. Whoever replays or charts these needs to know the start is missing.
    pub truncated: bool,
}

/// The newest changes of one entity, and what it was before them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Newest {
    /// The change just before the oldest of `changes`, however long ago: what the first of them
    /// changed from. Absent when nothing older is kept.
    pub before: Option<EntityState>,
    pub changes: Changes,
    /// Where to go on from for the older ones, when `changes` is cut.
    pub older: Option<Place>,
}

/// A row of an entity's history. Two changes may have the same time, so the time alone doesn't
/// say which of them was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub at: Timestamp,
    pub row: i64,
}

/// Why nothing could be written or read once the writer has stopped.
const STOPPED: &str = "the recorder has stopped";

/// A command an extension sent, for the change it caused to say which flow it was. A person's
/// or a program's command is in the activity log instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationCall {
    /// The call's context: the `parent_id` of the change that answered it.
    pub context_id: ContextId,
    pub at: Timestamp,
    pub extension: ExtensionId,
    pub run_id: ContextId,
    /// What the run was called then, such as the flow's name, when the extension said.
    pub run_name: Option<String>,
    /// The call this one passes on: a person's command to a group, for the commands the group
    /// sends its members. Not what triggered a flow.
    pub parent_id: Option<ContextId>,
}

/// Saves waiting on the writer. Past this, new changes are dropped.
const QUEUE: usize = 1_024;

/// Saves written in one transaction.
const BURST: usize = 64;

/// How often rows older than the retention window are deleted while the process is up.
const PRUNE_EVERY: Duration = Duration::from_secs(60 * 60);

/// How often closed periods are summarized while the process is up.
const COMPILE_EVERY: Duration = Duration::from_secs(30);

/// Time without a sign of life after which Irori is taken not to have been running: stopped, or
/// on a computer that slept. The writer wakes every [`COMPILE_EVERY`], so it is never this late
/// on its own.
const ASLEEP_NS: i64 = 2 * stats::FIVE_MIN_NS;

/// Closed periods summarized on one ordinary turn. A restart catches up over many turns, so
/// opening the database does not wait to summarize the whole window.
const COMPILE_BUDGET: usize = 64;

/// Closed periods summarized before answering a summary read. Ten days of five-minute periods
/// is 2880, so one read finishes a sensor that is still inside the detailed window.
const SUMMARY_BUDGET: usize = 4_096;

/// How long to wait before trying a batch again after the write failed.
const RETRY_WRITE: Duration = Duration::from_secs(1);

/// How long this connection waits when another one holds the file. The same wait the rest of
/// the process uses: the timeout belongs to the waiter.
const BUSY: Duration = Duration::from_secs(5);

/// The tables entity history lives in, for whoever needs to tell history from the rest of
/// `irori.db`: a backup that leaves it out, or a restore that keeps the current one.
pub const HISTORY_TABLES: &[&str] = &[
    "state_history",
    "converted_units",
    "statistic_entities",
    "statistics_short_term",
    "statistics",
    "automation_calls",
    "recorder_runs",
];

/// The history tables as this crate's code expects them, for a file nobody has versioned: this
/// crate's own tests. Irori makes them through the migrations of `irori.db`
/// (`crates/irori/src/db/migrations.rs`), before the recorder opens the file; a change to them is
/// a new migration there, and the same change here.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS state_history (
    id INTEGER PRIMARY KEY,
    entity_id TEXT NOT NULL,
    updated_ns INTEGER NOT NULL,
    state TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS state_history_entity_time
    ON state_history (entity_id, updated_ns, id);

CREATE TABLE IF NOT EXISTS converted_units (
    entity_id TEXT PRIMARY KEY,
    unit TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS statistic_entities (
    entity_id TEXT PRIMARY KEY,
    class TEXT NOT NULL,
    compiled_until_ns INTEGER NOT NULL,
    available INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE IF NOT EXISTS statistics_short_term (
    entity_id TEXT NOT NULL,
    start_ns INTEGER NOT NULL,
    mean REAL,
    min REAL,
    max REAL,
    sum REAL,
    last REAL,
    PRIMARY KEY (entity_id, start_ns)
);
CREATE TABLE IF NOT EXISTS statistics (
    entity_id TEXT NOT NULL,
    start_ns INTEGER NOT NULL,
    mean REAL,
    min REAL,
    max REAL,
    sum REAL,
    last REAL,
    PRIMARY KEY (entity_id, start_ns)
);

CREATE TABLE IF NOT EXISTS automation_calls (
    context_id TEXT PRIMARY KEY,
    at_ns INTEGER NOT NULL,
    extension TEXT NOT NULL,
    run_id TEXT NOT NULL,
    run_name TEXT,
    parent_id TEXT
);
CREATE INDEX IF NOT EXISTS automation_calls_at ON automation_calls (at_ns);

CREATE TABLE IF NOT EXISTS recorder_runs (
    started_ns INTEGER PRIMARY KEY,
    seen_ns INTEGER NOT NULL
);
";

/// How long history is kept. `retain_days` covers the changes and the five-minute summaries.
/// `summary_days` covers the hourly summaries; `None` keeps them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    pub retain_days: u32,
    pub summary_days: Option<u32>,
}

impl Retention {
    /// `retain_days` is at least 1. `summary_days`, when set, is at least 1 and at least
    /// `retain_days`: the hourly rows are not deleted while the changes they came from are
    /// still kept. Leave `summary_days` unset to keep the hourly rows.
    pub fn new(retain_days: u32, summary_days: Option<u32>) -> Result<Self, Error> {
        if retain_days == 0 {
            return Err(Error::new("retain_days must be at least 1"));
        }
        if let Some(days) = summary_days {
            if days == 0 {
                return Err(Error::new(
                    "summary_days must be at least 1, or be left unset to keep hourly summaries",
                ));
            }
            if days < retain_days {
                return Err(Error::new(
                    "summary_days must be at least retain_days. Leave it unset to keep hourly summaries",
                ));
            }
        }
        Ok(Self {
            retain_days,
            summary_days,
        })
    }
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            retain_days: DEFAULT_RETAIN_DAYS,
            summary_days: None,
        }
    }
}

/// A change waiting to be written, and the statistic class it had when it was recorded.
struct Change {
    state: EntityState,
    class: Option<StateClass>,
}

/// Why the recorder could not be opened.
#[derive(Debug)]
pub struct Error {
    message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

enum Job {
    Append(Box<Change>),
    /// A command an extension sent. Counted with the appends, and dropped like one.
    Called(Box<AutomationCall>),
    /// The commands with these contexts, of those that were kept.
    Calls {
        contexts: Vec<ContextId>,
        reply: std::sync::mpsc::Sender<HashMap<ContextId, AutomationCall>>,
    },
    /// The newest changes of each of these entities, at most `each` of one, older than the
    /// place beside it.
    Newest {
        entities: Vec<(EntityId, Option<Place>)>,
        since: Timestamp,
        each: usize,
        reply: std::sync::mpsc::Sender<Vec<Newest>>,
    },
    Forget(EntityId),
    /// This entity is summarized. The class is recorded once; later notices do not change it.
    Notice {
        entity_id: EntityId,
        class: StateClass,
    },
    Query {
        entity_id: EntityId,
        since: Timestamp,
        reply: std::sync::mpsc::Sender<Changes>,
    },
    Summaries {
        entity_id: EntityId,
        since: Timestamp,
        reply: std::sync::mpsc::Sender<Vec<SummaryPoint>>,
    },
    /// How much each of these counters changed, hour by hour.
    Counted {
        entities: Vec<EntityId>,
        since: Timestamp,
        until: Timestamp,
        reply: std::sync::mpsc::Sender<Vec<Vec<(Timestamp, f64)>>>,
    },
    /// The newest row kept for this entity, however old.
    Last {
        entity_id: EntityId,
        reply: std::sync::mpsc::Sender<Option<EntityState>>,
    },
    /// Replace how long history is kept, summarize what a shorter window would otherwise
    /// delete, then delete.
    Configure {
        retention: Retention,
        reply: std::sync::mpsc::Sender<()>,
    },
    Check(std::sync::mpsc::Sender<bool>),
    /// When the record of this entity begins: its first change, or its first hourly summary.
    Began {
        entity_id: EntityId,
        hourly: bool,
        reply: std::sync::mpsc::Sender<Option<Timestamp>>,
    },
    /// Rewrite what is stored for this entity from the unit its device speaks to the one the
    /// model keeps, once: `value * scale + offset`, for rows before `before`.
    Convert {
        entity_id: EntityId,
        from_unit: String,
        scale: f64,
        offset: f64,
        before: Timestamp,
    },
    /// Hourly summaries read from elsewhere, kept as this entity's. An hour it has already is
    /// left as it is.
    Hours {
        entity_id: EntityId,
        class: StateClass,
        hours: Vec<SummaryPoint>,
        reply: std::sync::mpsc::Sender<Result<usize, String>>,
    },
    /// What `from` recorded between `since` (or always) and `until` becomes `to`'s, in place
    /// of what `to` recorded then.
    Move {
        from: EntityId,
        to: EntityId,
        since: Option<Timestamp>,
        until: Timestamp,
    },
}

struct Queue {
    jobs: VecDeque<Job>,
    /// `Append` and `Called` jobs in `jobs`. Other jobs do not count: a removal has to get in even when
    /// saves have filled the queue.
    appends: usize,
}

struct Mailbox {
    queue: Mutex<Queue>,
    wake: Condvar,
    /// False once the writer has stopped, so a caller does not wait for an answer that will
    /// never come.
    alive: AtomicBool,
}

/// The diary. Cloning shares the writer thread. The thread stops when the last clone is dropped.
#[derive(Clone)]
pub struct Recorder {
    shared: Arc<Shared>,
}

struct Shared {
    mailbox: Arc<Mailbox>,
    shutdown: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for Recorder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Recorder")
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Wakes a thread that is waiting. The flag is what it sees if it is inside a batch.
        self.mailbox.wake.notify_all();
        let handle = self
            .thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(handle) = handle
            && let Err(error) = handle.join()
        {
            tracing::error!("the recorder thread panicked: {error:?}");
        }
    }
}

/// Answers anyone still waiting when the writer stops, including after a panic.
struct MarkDead(Arc<Mailbox>);

impl Drop for MarkDead {
    fn drop(&mut self) {
        let mut queue = lock(&self.0.queue);
        self.0.alive.store(false, Ordering::SeqCst);
        for job in queue.jobs.drain(..) {
            abandon(job);
        }
    }
}

fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

fn abandon(job: Job) {
    match job {
        Job::Query { reply, .. } => {
            let _ = reply.send(Changes::default());
        }
        Job::Summaries { reply, .. } => {
            let _ = reply.send(Vec::new());
        }
        Job::Counted { reply, .. } => {
            let _ = reply.send(Vec::new());
        }
        Job::Last { reply, .. } => {
            let _ = reply.send(None);
        }
        Job::Check(reply) => {
            let _ = reply.send(false);
        }
        Job::Began { reply, .. } => {
            let _ = reply.send(None);
        }
        Job::Hours { reply, .. } => {
            let _ = reply.send(Err(STOPPED.to_owned()));
        }
        Job::Configure { reply, .. } => {
            let _ = reply.send(());
        }
        Job::Calls { reply, .. } => {
            let _ = reply.send(HashMap::new());
        }
        Job::Newest { reply, .. } => {
            let _ = reply.send(Vec::new());
        }
        Job::Append(_)
        | Job::Called(_)
        | Job::Forget(_)
        | Job::Notice { .. }
        | Job::Convert { .. }
        | Job::Move { .. } => {}
    }
}

impl Recorder {
    /// Opens `path` (the home's `irori.db`) and starts the writer. `retain_days` is at least 1.
    /// Hourly summaries are kept. Rows older than the detailed window are deleted before this
    /// returns, and about once an hour after, even while saves keep arriving. A sensor that is
    /// still being summarized keeps its rows until that summary has caught up.
    pub fn open(path: &Path, retain_days: u32) -> Result<Self, Error> {
        Self::open_keeping(path, Retention::new(retain_days, None)?)
    }

    /// Opens `path` and keeps history for `retention`.
    pub fn open_keeping(path: &Path, retention: Retention) -> Result<Self, Error> {
        Self::start(path, retention, PRUNE_EVERY)
    }

    /// `prune_every` is how often retention runs while the process is up. Tests pass a short one.
    #[cfg(test)]
    fn open_pruning_every(
        path: &Path,
        retain_days: u32,
        prune_every: Duration,
    ) -> Result<Self, Error> {
        Self::start(path, Retention::new(retain_days, None)?, prune_every)
    }

    fn start(path: &Path, retention: Retention, prune_every: Duration) -> Result<Self, Error> {
        let path = path.to_path_buf();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let mailbox = Arc::new(Mailbox {
            queue: Mutex::new(Queue {
                jobs: VecDeque::new(),
                appends: 0,
            }),
            wake: Condvar::new(),
            alive: AtomicBool::new(true),
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicU64::new(0));
        let mailbox_for_thread = Arc::clone(&mailbox);
        let shutdown_for_thread = Arc::clone(&shutdown);
        let handle = std::thread::Builder::new()
            .name("irori-recorder".to_owned())
            .spawn(move || {
                // Runs on the way out, including a panic, so a waiting read is not left hanging.
                let _mark_dead = MarkDead(Arc::clone(&mailbox_for_thread));
                match open_connection(&path) {
                    Ok(connection) => {
                        let mut last_write_ok = true;
                        if let Err(error) = prune(&connection, &retention) {
                            last_write_ok = false;
                            tracing::warn!(%error, "old history could not be deleted");
                        }
                        let _ = ready_tx.send(Ok(()));
                        serve(
                            connection,
                            &mailbox_for_thread,
                            &shutdown_for_thread,
                            retention,
                            prune_every,
                            last_write_ok,
                        );
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                    }
                }
            })
            .map_err(|error| Error::new(format!("could not start the recorder thread: {error}")))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                shared: Arc::new(Shared {
                    mailbox,
                    shutdown,
                    dropped,
                    thread: Mutex::new(Some(handle)),
                }),
            }),
            Ok(Err(error)) => {
                let _ = handle.join();
                Err(error)
            }
            Err(_) => {
                let _ = handle.join();
                Err(Error::new(
                    "the recorder thread stopped before the database was ready",
                ))
            }
        }
    }

    /// Remembers one change. If the writer is behind, the change is dropped and a warning is
    /// logged (the first time, and every thousand after). `class` is set for a sensor that
    /// measures or counts, and those are the sensors that get five-minute and hourly summaries.
    ///
    /// Says whether the change was taken: `false` is a change that won't be in history.
    pub fn append(&self, state: EntityState) -> bool {
        self.append_with(state, None)
    }

    /// [`Self::append`] for a sensor whose `state_class` says it is summarized.
    pub fn append_with(&self, state: EntityState, class: Option<StateClass>) -> bool {
        {
            let mut queue = lock(&self.shared.mailbox.queue);
            if !self.shared.mailbox.alive.load(Ordering::SeqCst) {
                tracing::warn!("the recorder has stopped; a state change was not saved");
                return false;
            }
            if queue.appends >= QUEUE {
                drop(queue);
                let dropped = self.shared.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                if dropped == 1 || dropped.is_multiple_of(1_000) {
                    tracing::warn!(
                        dropped,
                        "the recorder fell behind and dropped state changes"
                    );
                }
                return false;
            }
            queue
                .jobs
                .push_back(Job::Append(Box::new(Change { state, class })));
            queue.appends += 1;
        }
        self.shared.mailbox.wake.notify_one();
        true
    }

    /// Remembers a command an extension sent. Never waits. When the writer is behind it is left
    /// out: the change it caused is kept, and only can't say which flow it was.
    pub fn called(&self, call: AutomationCall) {
        {
            let mut queue = lock(&self.shared.mailbox.queue);
            if !self.shared.mailbox.alive.load(Ordering::SeqCst) || queue.appends >= QUEUE {
                return;
            }
            queue.jobs.push_back(Job::Called(Box::new(call)));
            queue.appends += 1;
        }
        self.shared.mailbox.wake.notify_one();
    }

    /// The commands extensions sent with these contexts, of those that were kept.
    pub fn calls(&self, contexts: Vec<ContextId>) -> HashMap<ContextId, AutomationCall> {
        if contexts.is_empty() {
            return HashMap::new();
        }
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if !self.enqueue_waiting(Job::Calls {
            contexts,
            reply: reply_tx,
        }) {
            return HashMap::new();
        }
        reply_rx.recv().unwrap_or_default()
    }

    /// The newest changes of each of `entities` since `since`, oldest first, in the order the
    /// entities were given. At most `each` of one entity, and never more than
    /// [`MAX_RETURNED`]: a device with many entities is read without a whole day of each. Each
    /// comes with what it was before. With a place beside an entity only its changes older than
    /// that are read, to go on from where an answer was cut ([`Newest::older`]).
    pub fn newest(
        &self,
        entities: Vec<(EntityId, Option<Place>)>,
        since: Timestamp,
        each: usize,
    ) -> Vec<Newest> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if !self.enqueue_waiting(Job::Newest {
            entities,
            since,
            each,
            reply: reply_tx,
        }) {
            tracing::warn!("the recorder has stopped; history could not be read");
            return Vec::new();
        }
        reply_rx.recv().unwrap_or_default()
    }

    /// Records that `entity_id` is summarized as `class`, even before its next change. The
    /// first class is the one that sticks.
    pub fn notice(&self, entity_id: &EntityId, class: StateClass) {
        self.enqueue(
            Job::Notice {
                entity_id: entity_id.clone(),
                class,
            },
            "a sensor was not marked for summaries",
        );
    }

    /// Changes how long history is kept, on the running writer. Summarizes what it can before
    /// a shorter window deletes the changes. Returns false when the writer has stopped.
    pub fn configure(&self, retention: Retention) -> bool {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if !self.enqueue_waiting(Job::Configure {
            retention,
            reply: reply_tx,
        }) {
            tracing::warn!("the recorder has stopped; retention was not changed");
            return false;
        }
        reply_rx.recv().is_ok()
    }

    /// Deletes every stored change for this entity. The delete is queued behind the saves
    /// already accepted, and it is not dropped when those saves have filled the queue.
    pub fn forget(&self, entity_id: &EntityId) {
        self.enqueue(
            Job::Forget(entity_id.clone()),
            "a removed entity's history was not deleted",
        );
    }

    /// Converts what is stored for `entity_id` to the unit the model keeps, the first time it
    /// is asked and never again: every reading before `before` becomes `value * scale +
    /// offset`, to a hundredth, in its changes and in its summaries. For a sensor whose
    /// readings were stored as its device says them (°F) and are now kept in °C, so its chart
    /// doesn't jump at the moment that changed. Queued like [`Self::forget`].
    pub fn convert_once(
        &self,
        entity_id: &EntityId,
        from_unit: &str,
        (scale, offset): (f64, f64),
        before: Timestamp,
    ) {
        self.enqueue(
            Job::Convert {
                entity_id: entity_id.clone(),
                from_unit: from_unit.to_owned(),
                scale,
                offset,
                before,
            },
            "a sensor's stored readings were not converted",
        );
    }

    /// Gives `to` what `from` recorded from `since` (or the start) until `until`, changes and
    /// summaries both, in place of what `to` recorded in that time. For a device that stood
    /// in for another and is now leaving for good: what it recorded is kept as the other's
    /// (`docs/specs/config.md` §3.11). Queued like [`Self::forget`].
    pub fn hand_over(
        &self,
        from: &EntityId,
        to: &EntityId,
        since: Option<Timestamp>,
        until: Timestamp,
    ) {
        self.enqueue(
            Job::Move {
                from: from.clone(),
                to: to.clone(),
                since,
                until,
            },
            "a handed-over entity's history was not kept",
        );
    }

    /// Keeps hourly summaries read from elsewhere as this entity's own: what a bridge kept
    /// from before Irori. An hour already summarized here stays as it is. `class` says which
    /// column an hour's value belongs in: a measurement's is its mean, a counter's is its sum.
    ///
    /// Waits for the write, behind the jobs already queued, and says how many hours it added.
    /// All of `hours` are kept or, on an error, none.
    pub fn keep_hours(
        &self,
        entity_id: &EntityId,
        class: StateClass,
        hours: Vec<SummaryPoint>,
    ) -> Result<usize, String> {
        if hours.is_empty() {
            return Ok(0);
        }
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if !self.enqueue_waiting(Job::Hours {
            entity_id: entity_id.clone(),
            class,
            hours,
            reply: reply_tx,
        }) {
            return Err(STOPPED.to_owned());
        }
        reply_rx.recv().unwrap_or_else(|_| Err(STOPPED.to_owned()))
    }

    fn enqueue(&self, job: Job, stopped: &str) {
        {
            let mut queue = lock(&self.shared.mailbox.queue);
            if !self.shared.mailbox.alive.load(Ordering::SeqCst) {
                tracing::warn!("the recorder has stopped; {stopped}");
                return;
            }
            queue.jobs.push_back(job);
        }
        self.shared.mailbox.wake.notify_one();
    }

    /// How many state changes were dropped, since this start, because the writer was behind.
    /// Those changes are missing from history for good (issue #97).
    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    /// Changes for `entity_id` with `last_updated >= since`, oldest first. At most
    /// [`MAX_RETURNED`], keeping the newest when there are more.
    pub fn since(&self, entity_id: &EntityId, since: Timestamp) -> Vec<EntityState> {
        self.changes_since(entity_id, since).states
    }

    /// [`Recorder::since`], saying whether older changes were left out to keep to
    /// [`MAX_RETURNED`] (issue #97).
    pub fn changes_since(&self, entity_id: &EntityId, since: Timestamp) -> Changes {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if !self.enqueue_waiting(Job::Query {
            entity_id: entity_id.clone(),
            since,
            reply: reply_tx,
        }) {
            tracing::warn!("the recorder has stopped; history could not be read");
            return Changes::default();
        }
        reply_rx.recv().unwrap_or_default()
    }

    /// The newest change kept for `entity_id`, however long ago: what it last was. `None` when
    /// nothing is kept, or the history can't be read.
    pub fn last(&self, entity_id: &EntityId) -> Option<EntityState> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if !self.enqueue_waiting(Job::Last {
            entity_id: entity_id.clone(),
            reply: reply_tx,
        }) {
            tracing::warn!("the recorder has stopped; history could not be read");
            return None;
        }
        reply_rx.recv().unwrap_or_default()
    }

    /// Hourly summaries for `entity_id` with `start >= since`, oldest first. Closed periods are
    /// summarized before the read, up to a few thousand of them, so a chart does not wait for
    /// the half-minute compile pass.
    pub fn summaries(&self, entity_id: &EntityId, since: Timestamp) -> Vec<SummaryPoint> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if !self.enqueue_waiting(Job::Summaries {
            entity_id: entity_id.clone(),
            since,
            reply: reply_tx,
        }) {
            tracing::warn!("the recorder has stopped; summaries could not be read");
            return Vec::new();
        }
        reply_rx.recv().unwrap_or_default()
    }

    /// How much each of these counters changed in each hour that starts in `[since, until)`,
    /// oldest first, in the order the counters are given. An hour in which a counter could not
    /// be read, or Irori was not running, is left out; the hour under way has what was counted
    /// so far. Empty when the writer has stopped.
    pub fn counted(
        &self,
        entities: Vec<EntityId>,
        since: Timestamp,
        until: Timestamp,
    ) -> Vec<Vec<(Timestamp, f64)>> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if !self.enqueue_waiting(Job::Counted {
            entities,
            since,
            until,
            reply: reply_tx,
        }) {
            tracing::warn!("the recorder has stopped; totals could not be read");
            return Vec::new();
        }
        reply_rx.recv().unwrap_or_default()
    }

    /// When what's kept for `entity_id` begins: its oldest change, or with `hourly` its oldest
    /// hourly summary. `None` when nothing is kept for it. A read, like [`Recorder::since`].
    pub fn began(&self, entity_id: &EntityId, hourly: bool) -> Option<Timestamp> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if !self.enqueue_waiting(Job::Began {
            entity_id: entity_id.clone(),
            hourly,
            reply: reply_tx,
        }) {
            return None;
        }
        reply_rx.recv().ok().flatten()
    }

    /// Whether a trivial read works and the last write succeeded.
    pub fn check(&self) -> bool {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if !self.enqueue_waiting(Job::Check(reply_tx)) {
            return false;
        }
        reply_rx.recv().unwrap_or(false)
    }

    /// Queues `job` unless the writer has stopped. The caller holds the reply channel.
    fn enqueue_waiting(&self, job: Job) -> bool {
        {
            let mut queue = lock(&self.shared.mailbox.queue);
            if !self.shared.mailbox.alive.load(Ordering::SeqCst) {
                return false;
            }
            queue.jobs.push_back(job);
        }
        self.shared.mailbox.wake.notify_one();
        true
    }
}

fn open_connection(path: &Path) -> Result<Connection, Error> {
    let connection = Connection::open(path)
        .map_err(|error| Error::new(format!("failed to open {}: {error}", path.display())))?;
    connection
        .busy_timeout(BUSY)
        .map_err(|error| Error::new(format!("failed to set a busy timeout: {error}")))?;
    let journal: String = connection
        .pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0))
        .map_err(|error| Error::new(format!("failed to set WAL mode: {error}")))?;
    if !journal.eq_ignore_ascii_case("wal") {
        return Err(Error::new(format!(
            "{} refused WAL mode (got {journal})",
            path.display()
        )));
    }
    connection
        .pragma_update(None, "synchronous", "NORMAL")
        .map_err(|error| Error::new(format!("failed to set synchronous mode: {error}")))?;
    // A file with a version is Irori's, which has made these tables already (`SCHEMA`).
    let version: u32 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|error| Error::new(format!("failed to read the database version: {error}")))?;
    if version == 0 {
        connection
            .execute_batch(SCHEMA)
            .map_err(|error| Error::new(format!("failed to prepare history: {error}")))?;
    }
    Ok(connection)
}

fn serve(
    mut connection: Connection,
    mailbox: &Mailbox,
    shutdown: &AtomicBool,
    mut retention: Retention,
    prune_every: Duration,
    mut last_write_ok: bool,
) {
    let mut last_prune = Instant::now();
    let mut last_compile = Instant::now();
    let mut batch = Vec::new();
    let mut run = Run::default();
    loop {
        // Said before anything is summarized, so the periods that just closed count as recorded.
        if let Some(now) = now_ns() {
            note_write(&mut last_write_ok, run.seen(&connection, now));
        }
        if shutdown.load(Ordering::SeqCst) {
            let rest = {
                let mut queue = lock(&mailbox.queue);
                queue.appends = 0;
                std::mem::take(&mut queue.jobs)
            };
            for job in rest {
                apply(
                    job,
                    &mut connection,
                    &mut batch,
                    &mut last_write_ok,
                    &mut retention,
                );
            }
            write_batch(&mut connection, &mut batch, &mut last_write_ok);
            break;
        }
        // Checked on every turn, not only after a quiet minute. A page that polls health, or
        // an entity that keeps changing, would otherwise never leave the queue idle long
        // enough for the old timeout path to delete anything.
        if last_compile.elapsed() >= COMPILE_EVERY {
            write_batch(&mut connection, &mut batch, &mut last_write_ok);
            note_compile(&mut connection, &batch, &mut last_write_ok, COMPILE_BUDGET);
            last_compile = Instant::now();
        }
        if last_prune.elapsed() >= prune_every {
            write_batch(&mut connection, &mut batch, &mut last_write_ok);
            // A prune that succeeds is a write, but it must not paint over a batch that just
            // failed and is waiting to be tried again.
            note_prune(&connection, &retention, &batch, &mut last_write_ok);
            last_prune = Instant::now();
        } else if !batch.is_empty() {
            write_batch(&mut connection, &mut batch, &mut last_write_ok);
        }
        let jobs = recv_burst(
            mailbox,
            shutdown,
            wait_for(last_prune, last_compile, prune_every, batch.is_empty()),
        );
        for job in jobs {
            apply(
                job,
                &mut connection,
                &mut batch,
                &mut last_write_ok,
                &mut retention,
            );
        }
        write_batch(&mut connection, &mut batch, &mut last_write_ok);
    }
}

/// This run of the recorder, as `recorder_runs` keeps it: what tells an hour in which Irori was
/// stopped from one in which nothing changed.
#[derive(Debug, Default)]
struct Run(Option<(i64, i64)>);

impl Run {
    /// Irori is running at `now`. Written once for each five minutes, which is as finely as it
    /// is read. After a silence, or when the clock was put back, a new run begins.
    fn seen(&mut self, connection: &Connection, now: i64) -> Result<(), String> {
        let (started, due) = match self.0 {
            Some((started, seen)) if now >= started && now - seen <= ASLEEP_NS => (
                started,
                stats::align_down(now, stats::FIVE_MIN_NS)
                    > stats::align_down(seen, stats::FIVE_MIN_NS),
            ),
            _ => (now, true),
        };
        if !due {
            return Ok(());
        }
        connection
            .execute(
                "INSERT INTO recorder_runs (started_ns, seen_ns) VALUES (?1, ?2)
                 ON CONFLICT(started_ns) DO UPDATE SET seen_ns = excluded.seen_ns",
                [started, now],
            )
            .map_err(|error| error.to_string())?;
        self.0 = Some((started, now));
        Ok(())
    }
}

fn note_compile(
    connection: &mut Connection,
    batch: &[Change],
    last_write_ok: &mut bool,
    budget: usize,
) {
    let Some(now_ns) = now_ns() else {
        return;
    };
    match stats::compile(connection, budget, None, now_ns) {
        Ok(()) if batch.is_empty() => *last_write_ok = true,
        Ok(()) => {}
        Err(error) => {
            *last_write_ok = false;
            tracing::warn!(%error, "history could not be summarized");
        }
    }
}

fn note_prune(
    connection: &Connection,
    retention: &Retention,
    batch: &[Change],
    last_write_ok: &mut bool,
) {
    match prune(connection, retention) {
        Ok(()) if batch.is_empty() => *last_write_ok = true,
        Ok(()) => {}
        Err(error) => {
            *last_write_ok = false;
            tracing::warn!(%error, "old history could not be deleted");
        }
    }
}

/// How long to sleep when nothing is queued. A failed batch is retried soon; otherwise sleep
/// until the next summary pass or the next retention pass, whichever is sooner.
fn wait_for(
    last_prune: Instant,
    last_compile: Instant,
    prune_every: Duration,
    idle: bool,
) -> Duration {
    let until_prune = prune_every.saturating_sub(last_prune.elapsed());
    let until_compile = COMPILE_EVERY.saturating_sub(last_compile.elapsed());
    let until = until_prune.min(until_compile);
    if idle { until } else { until.min(RETRY_WRITE) }
}

fn recv_burst(mailbox: &Mailbox, shutdown: &AtomicBool, wait_for: Duration) -> Vec<Job> {
    let mut queue = lock(&mailbox.queue);
    let started = Instant::now();
    while queue.jobs.is_empty() && !shutdown.load(Ordering::SeqCst) {
        let remaining = wait_for.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break;
        }
        let (guard, waited) = mailbox
            .wake
            .wait_timeout(queue, remaining)
            .unwrap_or_else(PoisonError::into_inner);
        queue = guard;
        if waited.timed_out() {
            break;
        }
    }
    let mut jobs = Vec::new();
    while jobs.len() < BURST {
        let Some(job) = queue.jobs.pop_front() else {
            break;
        };
        if matches!(job, Job::Append(_) | Job::Called(_)) {
            queue.appends = queue.appends.saturating_sub(1);
        }
        jobs.push(job);
    }
    jobs
}

fn apply(
    job: Job,
    connection: &mut Connection,
    batch: &mut Vec<Change>,
    last_write_ok: &mut bool,
    retention: &mut Retention,
) {
    match job {
        Job::Append(change) => batch.push(*change),
        Job::Called(call) => note_write(last_write_ok, keep_call(connection, &call)),
        Job::Calls { contexts, reply } => {
            let _ = reply.send(read_calls(connection, &contexts).unwrap_or_else(|error| {
                tracing::warn!(%error, "the commands of flows could not be read");
                HashMap::new()
            }));
        }
        Job::Newest {
            entities,
            since,
            each,
            reply,
        } => {
            write_batch(connection, batch, last_write_ok);
            let found = entities
                .iter()
                .map(|(entity, until)| {
                    read_newest(connection, entity, since, *until, each.min(MAX_RETURNED))
                        .unwrap_or_else(|error| {
                            tracing::warn!(%error, "history could not be read");
                            Newest::default()
                        })
                })
                .collect();
            let _ = reply.send(found);
        }
        Job::Notice { entity_id, class } => {
            let Some(now) = now_ns() else {
                return;
            };
            note_write(
                last_write_ok,
                stats::note_class(connection, &entity_id, class, now),
            );
        }
        Job::Forget(entity_id) => {
            // Drop it from the batch too. A failed write keeps the batch, and writing it later
            // would put the removed entity back.
            batch.retain(|change| change.state.entity_id != entity_id);
            write_batch(connection, batch, last_write_ok);
            note_write(last_write_ok, forget(connection, &entity_id));
        }
        Job::Convert {
            entity_id,
            from_unit,
            scale,
            offset,
            before,
        } => {
            // What was accepted before this was said in the old unit: it goes in first.
            write_batch(connection, batch, last_write_ok);
            note_write(
                last_write_ok,
                convert_once(connection, &entity_id, &from_unit, (scale, offset), before),
            );
        }
        Job::Hours {
            entity_id,
            class,
            hours,
            reply,
        } => {
            let kept = keep_hours(connection, &entity_id, class, &hours);
            note_write(
                last_write_ok,
                kept.as_ref().map(|_| ()).map_err(Clone::clone),
            );
            let _ = reply.send(kept);
        }
        Job::Move {
            from,
            to,
            since,
            until,
        } => {
            write_batch(connection, batch, last_write_ok);
            note_write(
                last_write_ok,
                move_history(connection, &from, &to, since, until),
            );
        }
        Job::Query {
            entity_id,
            since,
            reply,
        } => {
            write_batch(connection, batch, last_write_ok);
            let rows = match read(connection, &entity_id, since, None, MAX_RETURNED) {
                Ok((rows, _)) => rows,
                Err(error) => {
                    tracing::warn!(%error, "history could not be read");
                    Changes::default()
                }
            };
            let _ = reply.send(rows);
        }
        Job::Last { entity_id, reply } => {
            write_batch(connection, batch, last_write_ok);
            let row = match read_last(connection, &entity_id) {
                Ok(row) => row,
                Err(error) => {
                    tracing::warn!(%error, "history could not be read");
                    None
                }
            };
            let _ = reply.send(row);
        }
        Job::Began {
            entity_id,
            hourly,
            reply,
        } => {
            write_batch(connection, batch, last_write_ok);
            let sql = if hourly {
                "SELECT MIN(start_ns) FROM statistics WHERE entity_id = ?1"
            } else {
                "SELECT MIN(updated_ns) FROM state_history WHERE entity_id = ?1"
            };
            let first = connection
                .query_row(sql, [entity_id.as_str()], |row| {
                    row.get::<_, Option<i64>>(0)
                })
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "where history begins could not be read");
                    None
                });
            let _ = reply.send(first.and_then(|ns| {
                jiff::Timestamp::from_nanosecond(i128::from(ns))
                    .ok()
                    .map(Timestamp::from_jiff)
            }));
        }
        Job::Summaries {
            entity_id,
            since,
            reply,
        } => {
            write_batch(connection, batch, last_write_ok);
            let points = match summarize(connection, &entity_id, since, batch, last_write_ok) {
                Ok(points) => points,
                Err(error) => {
                    tracing::warn!(%error, "summaries could not be read");
                    Vec::new()
                }
            };
            let _ = reply.send(points);
        }
        Job::Counted {
            entities,
            since,
            until,
            reply,
        } => {
            write_batch(connection, batch, last_write_ok);
            let counted = entities
                .iter()
                .map(|entity| {
                    count(connection, entity, since, until, batch, last_write_ok).unwrap_or_else(
                        |error| {
                            tracing::warn!(%error, "totals could not be read");
                            Vec::new()
                        },
                    )
                })
                .collect();
            let _ = reply.send(counted);
        }
        Job::Configure {
            retention: next,
            reply,
        } => {
            *retention = next;
            write_batch(connection, batch, last_write_ok);
            // Compile before deleting, so a shorter window still turns the changes it is
            // about to drop into hourly rows.
            note_compile(connection, batch, last_write_ok, SUMMARY_BUDGET);
            note_prune(connection, retention, batch, last_write_ok);
            let _ = reply.send(());
        }
        Job::Check(reply) => {
            let readable = connection
                .query_row("SELECT 1", [], |row| row.get::<_, i64>(0))
                .is_ok();
            let _ = reply.send(*last_write_ok && readable);
        }
    }
}

fn summarize(
    connection: &mut Connection,
    entity_id: &EntityId,
    since: Timestamp,
    batch: &[Change],
    last_write_ok: &mut bool,
) -> Result<Vec<SummaryPoint>, String> {
    catch_up(connection, entity_id, batch, last_write_ok)?;
    let Some(since_ns) = nanos(since) else {
        return Ok(Vec::new());
    };
    stats::summaries(connection, entity_id, since_ns)
}

fn count(
    connection: &mut Connection,
    entity_id: &EntityId,
    since: Timestamp,
    until: Timestamp,
    batch: &[Change],
    last_write_ok: &mut bool,
) -> Result<Vec<(Timestamp, f64)>, String> {
    catch_up(connection, entity_id, batch, last_write_ok)?;
    let (Some(since), Some(until)) = (nanos(since), nanos(until)) else {
        return Ok(Vec::new());
    };
    stats::counted(connection, entity_id, since, until)
}

/// Summarizes the periods of one entity that have closed, before its summaries are read.
fn catch_up(
    connection: &mut Connection,
    entity_id: &EntityId,
    batch: &[Change],
    last_write_ok: &mut bool,
) -> Result<(), String> {
    let Some(now) = now_ns() else {
        return Ok(());
    };
    match stats::compile(connection, SUMMARY_BUDGET, Some(entity_id), now) {
        Ok(()) if batch.is_empty() => *last_write_ok = true,
        Ok(()) => {}
        Err(error) => {
            *last_write_ok = false;
            return Err(error);
        }
    }
    Ok(())
}

fn write_batch(connection: &mut Connection, batch: &mut Vec<Change>, last_write_ok: &mut bool) {
    if batch.is_empty() {
        return;
    }
    // Keep the batch when the commit fails. The next turn tries it again. Clearing here would
    // drop changes the queue had already accepted, which is not the full-queue drop policy.
    match insert_many(connection, batch) {
        Ok(()) => {
            *last_write_ok = true;
            batch.clear();
        }
        Err(error) => {
            *last_write_ok = false;
            tracing::warn!(%error, "history could not be written");
        }
    }
}

fn note_write(last_write_ok: &mut bool, result: Result<(), String>) {
    match result {
        Ok(()) => *last_write_ok = true,
        Err(error) => {
            *last_write_ok = false;
            tracing::warn!(%error, "history could not be written");
        }
    }
}

fn insert_many(connection: &mut Connection, changes: &[Change]) -> Result<(), String> {
    let transaction = connection
        .transaction()
        .map_err(|error| error.to_string())?;
    {
        let mut statement = transaction
            .prepare("INSERT INTO state_history (entity_id, updated_ns, state) VALUES (?1, ?2, ?3)")
            .map_err(|error| error.to_string())?;
        for change in changes {
            let state = &change.state;
            let Some(updated) = nanos(state.last_updated) else {
                tracing::warn!(
                    entity = %state.entity_id,
                    "a state change has a timestamp this recorder cannot store"
                );
                continue;
            };
            let json = match serde_json::to_string(state) {
                Ok(json) => json,
                Err(error) => {
                    tracing::warn!(
                        entity = %state.entity_id,
                        %error,
                        "a state change could not be stored"
                    );
                    continue;
                }
            };
            statement
                .execute(rusqlite::params![state.entity_id.as_str(), updated, json])
                .map_err(|error| error.to_string())?;
        }
    }
    let Some(now) = now_ns() else {
        return transaction.commit().map_err(|error| error.to_string());
    };
    for change in changes {
        if let Some(class) = change.class {
            stats::note_class(&transaction, &change.state.entity_id, class, now)?;
        }
    }
    transaction.commit().map_err(|error| error.to_string())
}

fn forget(connection: &Connection, entity_id: &EntityId) -> Result<(), String> {
    for table in [
        "state_history",
        "statistics_short_term",
        "statistics",
        "statistic_entities",
        "converted_units",
    ] {
        delete_entity(connection, table, entity_id)?;
    }
    Ok(())
}

/// See [`Recorder::keep_hours`]. All of them or none.
fn keep_hours(
    connection: &mut Connection,
    entity_id: &EntityId,
    class: StateClass,
    hours: &[SummaryPoint],
) -> Result<usize, String> {
    let text = |error: rusqlite::Error| error.to_string();
    let transaction = connection.transaction().map_err(text)?;
    let mut added = 0;
    for hour in hours {
        let Some(start) = nanos(hour.start) else {
            continue;
        };
        let (mean, sum) = match class {
            StateClass::Measurement => (Some(hour.value), None),
            StateClass::Total | StateClass::TotalIncreasing => (None, Some(hour.value)),
        };
        added += transaction
            .execute(
                "INSERT OR IGNORE INTO statistics (entity_id, start_ns, mean, min, max, sum)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![entity_id.as_str(), start, mean, hour.min, hour.max, sum],
            )
            .map_err(text)?;
    }
    transaction.commit().map_err(text)?;
    Ok(added)
}

/// See [`Recorder::hand_over`]. All of it or none.
fn move_history(
    connection: &mut Connection,
    from: &EntityId,
    to: &EntityId,
    since: Option<Timestamp>,
    until: Timestamp,
) -> Result<(), String> {
    let text = |error: rusqlite::Error| error.to_string();
    let since = match since {
        Some(since) => nanos(since).ok_or("a timestamp this recorder cannot store")?,
        None => i64::MIN,
    };
    let until = nanos(until).ok_or("a timestamp this recorder cannot store")?;
    let (from, to) = (from.as_str(), to.as_str());
    let transaction = connection.transaction().map_err(text)?;
    // What `to` recorded meanwhile goes; then `from`'s becomes `to`'s. Each change's state names
    // its entity too, and that is what a read gives back.
    for (table, time, rename) in [
        (
            "state_history",
            "updated_ns",
            ", state = json_set(state, '$.entity_id', ?1)",
        ),
        ("statistics_short_term", "start_ns", ""),
        ("statistics", "start_ns", ""),
    ] {
        transaction
            .execute(
                &format!(
                    "DELETE FROM {table} WHERE entity_id = ?1 AND {time} >= ?2 AND {time} < ?3"
                ),
                rusqlite::params![to, since, until],
            )
            .map_err(text)?;
        transaction
            .execute(
                &format!(
                    "UPDATE {table} SET entity_id = ?1{rename} \
                     WHERE entity_id = ?4 AND {time} >= ?2 AND {time} < ?3"
                ),
                rusqlite::params![to, since, until, from],
            )
            .map_err(text)?;
    }
    transaction.commit().map_err(text)
}

/// See [`Recorder::convert_once`]. All of it or none: a half-converted chart would be worse
/// than one that jumps.
fn convert_once(
    connection: &mut Connection,
    entity_id: &EntityId,
    from_unit: &str,
    (scale, offset): (f64, f64),
    before: Timestamp,
) -> Result<(), String> {
    let text = |error: rusqlite::Error| error.to_string();
    let before = nanos(before).ok_or("a timestamp this recorder cannot store")?;
    let transaction = connection.transaction().map_err(text)?;
    let done = transaction
        .prepare("SELECT 1 FROM converted_units WHERE entity_id = ?1")
        .and_then(|mut statement| statement.exists([entity_id.as_str()]))
        .map_err(text)?;
    if done {
        return Ok(());
    }
    let rows: Vec<(i64, String)> = transaction
        .prepare("SELECT id, state FROM state_history WHERE entity_id = ?1 AND updated_ns < ?2")
        .and_then(|mut statement| {
            statement
                .query_map(rusqlite::params![entity_id.as_str(), before], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect()
        })
        .map_err(text)?;
    for (id, state) in rows {
        // A row that doesn't parse, or holds no number, is left as it is.
        let Ok(mut state) = serde_json::from_str::<serde_json::Value>(&state) else {
            continue;
        };
        let Some(value) = state["state"]["value"].as_f64() else {
            continue;
        };
        state["state"]["value"] =
            serde_json::json!(((value * scale + offset) * 100.0).round() / 100.0);
        transaction
            .execute(
                "UPDATE state_history SET state = ?1 WHERE id = ?2",
                rusqlite::params![state.to_string(), id],
            )
            .map_err(text)?;
    }
    // A summary's mean, least, greatest and last are readings and move with them. Its sum is
    // for sensors that count, which a temperature isn't.
    for sql in [
        "UPDATE statistics_short_term SET
            mean = ROUND(mean * ?1 + ?2, 2), min = ROUND(min * ?1 + ?2, 2),
            max = ROUND(max * ?1 + ?2, 2), last = ROUND(last * ?1 + ?2, 2)
         WHERE entity_id = ?3 AND start_ns < ?4",
        "UPDATE statistics SET
            mean = ROUND(mean * ?1 + ?2, 2), min = ROUND(min * ?1 + ?2, 2),
            max = ROUND(max * ?1 + ?2, 2), last = ROUND(last * ?1 + ?2, 2)
         WHERE entity_id = ?3 AND start_ns < ?4",
    ] {
        // A cooling scale (none today) would swap least and greatest; these only grow with
        // the reading, so the two stay the right way round.
        transaction
            .execute(
                sql,
                rusqlite::params![scale, offset, entity_id.as_str(), before],
            )
            .map_err(text)?;
    }
    transaction
        .execute(
            "INSERT INTO converted_units (entity_id, unit) VALUES (?1, ?2)",
            rusqlite::params![entity_id.as_str(), from_unit],
        )
        .map_err(text)?;
    transaction.commit().map_err(text)
}

fn delete_entity(connection: &Connection, table: &str, entity_id: &EntityId) -> Result<(), String> {
    let sql = match table {
        "state_history" => "DELETE FROM state_history WHERE entity_id = ?1",
        "statistics_short_term" => "DELETE FROM statistics_short_term WHERE entity_id = ?1",
        "statistics" => "DELETE FROM statistics WHERE entity_id = ?1",
        "statistic_entities" => "DELETE FROM statistic_entities WHERE entity_id = ?1",
        "converted_units" => "DELETE FROM converted_units WHERE entity_id = ?1",
        _ => return Err(format!("unknown history table {table}")),
    };
    connection
        .execute(sql, [entity_id.as_str()])
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn keep_call(connection: &Connection, call: &AutomationCall) -> Result<(), String> {
    let Some(at_ns) = nanos(call.at) else {
        return Ok(());
    };
    connection
        .execute(
            "INSERT OR REPLACE INTO automation_calls
             (context_id, at_ns, extension, run_id, run_name, parent_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                call.context_id.as_str(),
                at_ns,
                call.extension.as_str(),
                call.run_id.as_str(),
                call.run_name,
                call.parent_id.as_ref().map(ContextId::as_str),
            ],
        )
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn read_calls(
    connection: &Connection,
    contexts: &[ContextId],
) -> Result<HashMap<ContextId, AutomationCall>, String> {
    type Row = (String, i64, String, String, Option<String>, Option<String>);
    let mut found = HashMap::new();
    for chunk in contexts.chunks(200) {
        let marks = vec!["?"; chunk.len()].join(",");
        let mut statement = connection
            .prepare(&format!(
                "SELECT context_id, at_ns, extension, run_id, run_name, parent_id
                 FROM automation_calls WHERE context_id IN ({marks})"
            ))
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map(
                rusqlite::params_from_iter(chunk.iter().map(ContextId::as_str)),
                |row| -> rusqlite::Result<Row> {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .map_err(|error| error.to_string())?;
        for row in rows {
            let (context_id, at_ns, extension, run_id, run_name, parent_id) =
                row.map_err(|error| error.to_string())?;
            // A row that can't be read is one that says nothing, not a failure of the rest.
            let (Ok(context_id), Ok(extension), Ok(run_id), Ok(at)) = (
                ContextId::try_from(context_id),
                ExtensionId::try_from(extension),
                ContextId::try_from(run_id),
                jiff::Timestamp::from_nanosecond(i128::from(at_ns)),
            ) else {
                continue;
            };
            found.insert(
                context_id.clone(),
                AutomationCall {
                    context_id,
                    at: Timestamp::from_jiff(at),
                    extension,
                    run_id,
                    run_name,
                    parent_id: parent_id.and_then(|id| ContextId::try_from(id).ok()),
                },
            );
        }
    }
    Ok(found)
}

/// The newest `most` changes since `since`, and before `until` when it is given, oldest first,
/// with the place of the oldest row that was read.
fn read(
    connection: &Connection,
    entity_id: &EntityId,
    since: Timestamp,
    until: Option<Place>,
    most: usize,
) -> Result<(Changes, Option<Place>), String> {
    let Some(since_ns) = nanos(since) else {
        return Ok((Changes::default(), None));
    };
    let (until_ns, until_row) = until
        .and_then(|place| Some((nanos(place.at)?, place.row)))
        .unwrap_or((i64::MAX, i64::MAX));
    let mut statement = connection
        .prepare(
            "SELECT state, updated_ns, id FROM state_history
             WHERE entity_id = ?1 AND updated_ns >= ?2 AND (updated_ns, id) < (?4, ?5)
             ORDER BY updated_ns DESC, id DESC
             LIMIT ?3",
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map(
            rusqlite::params![
                entity_id.as_str(),
                since_ns,
                // One past the cap, to tell a full answer from a cut one.
                i64::try_from(most + 1).map_err(|error| error.to_string())?,
                until_ns,
                until_row,
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .map_err(|error| error.to_string())?;
    let mut states = Vec::new();
    let mut oldest = None;
    let mut truncated = false;
    for (n, row) in rows.enumerate() {
        if n == most {
            truncated = true;
            break;
        }
        let (text, at_ns, row) = row.map_err(|error| error.to_string())?;
        // Of every row, also one that says nothing: reading goes on past it.
        oldest = jiff::Timestamp::from_nanosecond(i128::from(at_ns))
            .ok()
            .map(|at| Place {
                at: Timestamp::from_jiff(at),
                row,
            });
        match serde_json::from_str::<EntityState>(&text) {
            Ok(state) => states.push(state),
            Err(error) => tracing::warn!(%error, "skipped a history row that does not parse"),
        }
    }
    states.reverse();
    Ok((Changes { states, truncated }, oldest))
}

fn read_newest(
    connection: &Connection,
    entity_id: &EntityId,
    since: Timestamp,
    until: Option<Place>,
    most: usize,
) -> Result<Newest, String> {
    use rusqlite::OptionalExtension as _;
    let (changes, place) = read(connection, entity_id, since, until, most)?;
    let older = place.filter(|_| changes.truncated);
    // Without a row in the window, the one before it is the newest from before `since`.
    let oldest = place.unwrap_or(Place {
        at: since,
        row: i64::MIN,
    });
    let Some(oldest_ns) = nanos(oldest.at) else {
        return Ok(Newest {
            before: None,
            changes,
            older,
        });
    };
    let text: Option<String> = connection
        .query_row(
            "SELECT state FROM state_history
             WHERE entity_id = ?1 AND (updated_ns, id) < (?2, ?3)
             ORDER BY updated_ns DESC, id DESC LIMIT 1",
            rusqlite::params![entity_id.as_str(), oldest_ns, oldest.row],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    Ok(Newest {
        // One that doesn't parse is one that isn't known.
        before: text.and_then(|text| serde_json::from_str(&text).ok()),
        changes,
        older,
    })
}

fn read_last(connection: &Connection, entity_id: &EntityId) -> Result<Option<EntityState>, String> {
    use rusqlite::OptionalExtension as _;
    let text: Option<String> = connection
        .query_row(
            "SELECT state FROM state_history WHERE entity_id = ?1
             ORDER BY updated_ns DESC, id DESC LIMIT 1",
            [entity_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    Ok(
        text.and_then(|text| match serde_json::from_str::<EntityState>(&text) {
            Ok(state) => Some(state),
            Err(error) => {
                tracing::warn!(%error, "skipped a history row that does not parse");
                None
            }
        }),
    )
}

fn prune(connection: &Connection, retention: &Retention) -> Result<(), String> {
    let Some(cutoff) = cutoff_ns(retention.retain_days) else {
        // A span this long does not fit in a timestamp. Keeping the rows is the safe failure.
        tracing::warn!(
            retain_days = retention.retain_days,
            "history retention is too long to apply"
        );
        return Ok(());
    };
    prune_before(connection, retention, cutoff)
}

/// Deletes rows older than `cutoff` nanoseconds. `cutoff` is passed in so a test can put an
/// hour across it; [`prune`] is what the writer calls, with the cutoff taken from the clock.
fn prune_before(connection: &Connection, retention: &Retention, cutoff: i64) -> Result<(), String> {
    // A sensor that has not been summarized through the cutoff keeps its raw rows. Deleting
    // them first would leave a hole in the hourly history that nothing can fill back in.
    connection
        .execute(
            "DELETE FROM state_history
             WHERE updated_ns < ?1
               AND entity_id NOT IN (
                   SELECT entity_id FROM statistic_entities WHERE compiled_until_ns < ?1
               )",
            [cutoff],
        )
        .map_err(|error| error.to_string())?;
    // Which flow sent a command is read only beside the change it caused.
    connection
        .execute("DELETE FROM automation_calls WHERE at_ns < ?1", [cutoff])
        .map_err(|error| error.to_string())?;
    // A run is read only while a period it covers is still to be summarized. The newest stays:
    // it is the one under way, or the last thing known before this start.
    connection
        .execute(
            "DELETE FROM recorder_runs
             WHERE seen_ns < ?1
               AND seen_ns < (SELECT MAX(seen_ns) FROM recorder_runs)
               AND seen_ns < COALESCE(
                   (SELECT MIN(compiled_until_ns) FROM statistic_entities), ?1
               )",
            [cutoff],
        )
        .map_err(|error| error.to_string())?;
    // Five-minute rows of an hour that is still open have to stay. The hour is written only
    // when its last period is compiled, and compilation can already be past the cutoff while
    // that hour is unfinished. Deleting those rows would make the hour short, and it is never
    // compiled again. A finished hour starts before `compiled_until` aligned down to the hour.
    connection
        .execute(
            "DELETE FROM statistics_short_term
             WHERE start_ns < ?1
               AND (
                   entity_id NOT IN (SELECT entity_id FROM statistic_entities)
                   OR start_ns < (
                       SELECT compiled_until_ns - (compiled_until_ns % ?2)
                       FROM statistic_entities
                       WHERE statistic_entities.entity_id = statistics_short_term.entity_id
                   )
               )",
            rusqlite::params![cutoff, stats::HOUR_NS],
        )
        .map_err(|error| error.to_string())?;
    if let Some(days) = retention.summary_days {
        let Some(summary_cutoff) = cutoff_ns(days) else {
            tracing::warn!(days, "summary retention is too long to apply");
            return Ok(());
        };
        connection
            .execute(
                "DELETE FROM statistics WHERE start_ns < ?1",
                [summary_cutoff],
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn now_ns() -> Option<i64> {
    i64::try_from(jiff::Timestamp::now().as_nanosecond()).ok()
}

fn cutoff_ns(retain_days: u32) -> Option<i64> {
    // A timestamp has no calendar, so a day here is 24 hours. `Span::days` is refused on a
    // timestamp for that reason. `try_hours` instead of `hours`: a `u32` of days can ask for
    // more hours than a span can hold, and the panicking constructor would take the writer
    // thread down before the database was ready.
    let hours = i64::from(retain_days).checked_mul(24)?;
    let span = jiff::Span::new().try_hours(hours).ok()?;
    let cutoff = jiff::Timestamp::now().checked_sub(span).ok()?;
    i64::try_from(cutoff.as_nanosecond()).ok()
}

fn nanos(timestamp: Timestamp) -> Option<i64> {
    i64::try_from(timestamp.as_jiff().as_nanosecond()).ok()
}

#[cfg(test)]
mod tests {
    use irori_types::{Availability, Context, Origin, State, StateClass, SwitchState};

    use super::*;

    fn entity(name: &str) -> EntityId {
        name.parse().expect("a valid entity id")
    }

    fn at(text: &str) -> Timestamp {
        text.parse().expect("a valid timestamp")
    }

    fn now() -> Timestamp {
        Timestamp::from_jiff(jiff::Timestamp::now())
    }

    fn later(base: Timestamp, millis: i64) -> Timestamp {
        Timestamp::from_jiff(
            base.as_jiff()
                .checked_add(millis.milliseconds())
                .expect("the test timestamp stays in range"),
        )
    }

    fn sample(name: &str, on: bool, at: Timestamp) -> EntityState {
        EntityState {
            entity_id: entity(name),
            availability: Availability::Available,
            state: Some(State::Switch(SwitchState { on })),
            attributes: Default::default(),
            last_changed: at,
            last_updated: at,
            last_reported: at,
            context: Context {
                id: "01K5B2Q9A1B2C3D4E5F6G7H8J9"
                    .parse()
                    .expect("a valid context id"),
                parent_id: None,
                origin: Origin::System,
            },
        }
    }

    fn open(dir: &tempfile::TempDir) -> Recorder {
        Recorder::open(&dir.path().join("irori.db"), DEFAULT_RETAIN_DAYS)
            .expect("the recorder opens")
    }

    #[test]
    fn a_change_is_there_after_the_recorder_reopens() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("irori.db");
        let when = now();
        let plug = entity("switch.plug");
        {
            let recorder = Recorder::open(&path, DEFAULT_RETAIN_DAYS).expect("open");
            recorder.append(sample("switch.plug", true, when));
            let seen = recorder.since(&plug, at("1970-01-01T00:00:00Z"));
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].state, Some(State::Switch(SwitchState { on: true })));
            assert!(recorder.check());
        }
        let recorder = Recorder::open(&path, DEFAULT_RETAIN_DAYS).expect("reopen");
        let seen = recorder.since(&plug, at("1970-01-01T00:00:00Z"));
        assert_eq!(seen.len(), 1, "the change survived the restart");
        assert_eq!(seen[0].last_updated, when);
        assert!(recorder.check());
    }

    #[test]
    fn where_the_record_begins_is_its_oldest_change() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = open(&dir);
        let plug = entity("switch.plug");
        assert_eq!(recorder.began(&plug, false), None);
        assert_eq!(recorder.began(&plug, true), None);
        let first = now();
        recorder.append(sample("switch.plug", true, first));
        recorder.append(sample("switch.plug", false, later(first, 1)));
        recorder.append(sample("switch.other", true, later(first, -5)));
        assert_eq!(recorder.began(&plug, false), Some(first));
        // A switch isn't summarized.
        assert_eq!(recorder.began(&plug, true), None);
    }

    #[test]
    fn changes_come_back_oldest_first_and_only_for_that_entity() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = open(&dir);
        let plug = entity("switch.plug");
        let first = now();
        recorder.append(sample("switch.plug", true, first));
        recorder.append(sample("switch.plug", false, later(first, 1)));
        recorder.append(sample("switch.other", true, later(first, 2)));
        let seen = recorder.since(&plug, at("1970-01-01T00:00:00Z"));
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].state, Some(State::Switch(SwitchState { on: true })));
        assert_eq!(
            seen[1].state,
            Some(State::Switch(SwitchState { on: false }))
        );
        assert!(
            recorder
                .since(&entity("switch.nobody"), at("1970-01-01T00:00:00Z"))
                .is_empty()
        );
    }

    #[test]
    fn a_read_can_ask_for_only_the_recent_part() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = open(&dir);
        let plug = entity("switch.plug");
        let first = now();
        let second = later(first, 5_000);
        recorder.append(sample("switch.plug", true, first));
        recorder.append(sample("switch.plug", false, second));
        let seen = recorder.since(&plug, second);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].last_updated, second);
    }

    fn value(state: &EntityState) -> f64 {
        match &state.state {
            Some(State::Sensor(irori_types::SensorState {
                value: irori_types::SensorValue::Number(n),
            })) => *n,
            other => panic!("a reading, not {other:?}"),
        }
    }

    #[test]
    fn stored_readings_are_converted_once_and_only_those_from_before() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = open(&dir);
        let porch = entity("sensor.porch");
        let hall = entity("sensor.hall");
        let then = now();
        let fahrenheit = (5.0 / 9.0, -160.0 / 9.0);
        recorder.append(reading("sensor.porch", 68.0, then));
        recorder.append(reading("sensor.porch", 212.0, later(then, 1)));
        recorder.append(reading("sensor.hall", 68.0, then));
        // From here on it reports °C, and says so before its first such reading is kept.
        recorder.convert_once(&porch, "°F", fahrenheit, later(then, 2));
        recorder.append(reading("sensor.porch", 21.0, later(then, 2)));
        // Asked again (Irori restarted): nothing more happens.
        recorder.convert_once(&porch, "°F", fahrenheit, later(then, 3));

        let since = at("1970-01-01T00:00:00Z");
        let kept: Vec<f64> = recorder.since(&porch, since).iter().map(value).collect();
        assert_eq!(kept, [20.0, 100.0, 21.0]);
        let other: Vec<f64> = recorder.since(&hall, since).iter().map(value).collect();
        assert_eq!(other, [68.0]);
    }

    #[test]
    fn a_handed_over_span_becomes_the_other_entitys_history() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = open(&dir);
        let (bridged, native) = (entity("sensor.bridged"), entity("sensor.native"));
        let then = now();
        recorder.append(reading("sensor.bridged", 1.0, then));
        recorder.append(reading("sensor.native", 9.0, later(then, 1)));
        recorder.append(reading("sensor.bridged", 2.0, later(then, 1)));
        // Handed over at 2: from then on the native one is what's kept.
        recorder.append(reading("sensor.native", 3.0, later(then, 2)));
        recorder.append(reading("sensor.bridged", 8.0, later(then, 3)));
        recorder.hand_over(&bridged, &native, None, later(then, 2));

        let since = at("1970-01-01T00:00:00Z");
        let kept = recorder.since(&native, since);
        let values: Vec<f64> = kept.iter().map(value).collect();
        assert_eq!(values, [1.0, 2.0, 3.0]);
        assert!(kept.iter().all(|change| change.entity_id == native));
        // What the bridged one recorded after the span is still its own.
        let left: Vec<f64> = recorder.since(&bridged, since).iter().map(value).collect();
        assert_eq!(left, [8.0]);
    }

    #[test]
    fn hours_kept_from_elsewhere_are_read_back_and_never_replace_one() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = open(&dir);
        let power = entity("sensor.power");
        let hour = |start: &str, value: f64| SummaryPoint {
            start: at(start),
            value,
            min: Some(value - 1.0),
            max: Some(value + 1.0),
        };
        let measured = StateClass::Measurement;
        assert_eq!(
            recorder.keep_hours(&power, measured, vec![hour("2026-12-01T10:00:00Z", 5.0)]),
            Ok(1)
        );
        // Kept again, the hour already there stays as it was.
        assert_eq!(
            recorder.keep_hours(
                &power,
                measured,
                vec![
                    hour("2026-12-01T10:00:00Z", 50.0),
                    hour("2026-12-01T11:00:00Z", 7.0),
                ],
            ),
            Ok(1)
        );
        let kept: Vec<(Timestamp, f64)> = recorder
            .summaries(&power, at("2026-12-01T00:00:00Z"))
            .into_iter()
            .map(|point| (point.start, point.value))
            .collect();
        assert_eq!(
            kept,
            [
                (at("2026-12-01T10:00:00Z"), 5.0),
                (at("2026-12-01T11:00:00Z"), 7.0)
            ]
        );
    }

    /// What reads the table must be able to tell how much a counter counted from the average of
    /// a measurement, so a kept hour goes in the column one of Irori's own would.
    #[test]
    fn a_counters_kept_hours_are_sums_and_a_measurements_are_means() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = open(&dir);
        let hour = |value: f64| {
            vec![SummaryPoint {
                start: at("2020-12-01T10:00:00Z"),
                value,
                min: None,
                max: None,
            }]
        };
        for (id, class) in [
            ("sensor.energy", StateClass::TotalIncreasing),
            ("sensor.net", StateClass::Total),
            ("sensor.power", StateClass::Measurement),
        ] {
            assert_eq!(recorder.keep_hours(&entity(id), class, hour(2.0)), Ok(1));
        }
        let connection = Connection::open(dir.path().join("irori.db")).expect("the database");
        let columns = |id: &str| {
            connection
                .query_row(
                    "SELECT mean, sum FROM statistics WHERE entity_id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("a row")
        };
        assert_eq!(columns("sensor.energy"), (None, Some(2.0)));
        assert_eq!(columns("sensor.net"), (None, Some(2.0)));
        assert_eq!(columns("sensor.power"), (Some(2.0), None));
    }

    #[test]
    fn forgetting_an_entity_removes_its_rows_and_they_stay_gone() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("irori.db");
        let plug = entity("switch.plug");
        let other = entity("switch.other");
        let when = now();
        {
            let recorder = Recorder::open(&path, DEFAULT_RETAIN_DAYS).expect("open");
            recorder.append(sample("switch.plug", true, when));
            recorder.append(sample("switch.other", false, when));
            recorder.forget(&plug);
            assert!(recorder.since(&plug, at("1970-01-01T00:00:00Z")).is_empty());
            assert_eq!(recorder.since(&other, at("1970-01-01T00:00:00Z")).len(), 1);
        }
        let recorder = Recorder::open(&path, DEFAULT_RETAIN_DAYS).expect("reopen");
        assert!(recorder.since(&plug, at("1970-01-01T00:00:00Z")).is_empty());
        assert_eq!(recorder.since(&other, at("1970-01-01T00:00:00Z")).len(), 1);
    }

    /// A change that doesn't fit the queue is counted where someone can see it, not only in a
    /// log line.
    #[test]
    fn a_dropped_change_is_counted() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = open(&dir);
        assert_eq!(recorder.dropped(), 0);
        // The queue looks full: the writer isn't woken, so it stays that way for the append.
        lock(&recorder.shared.mailbox.queue).appends = QUEUE;
        assert!(
            !recorder.append(sample("switch.plug", true, now())),
            "says it was dropped"
        );
        assert_eq!(recorder.dropped(), 1);
        lock(&recorder.shared.mailbox.queue).appends = 0;
        assert!(recorder.append(sample("switch.plug", false, now())));
        assert!(recorder.check());
        assert_eq!(recorder.dropped(), 1, "one that fits is not counted");
    }

    #[test]
    fn a_read_keeps_the_newest_when_there_are_more_than_the_cap() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = open(&dir);
        let plug = entity("switch.plug");
        let start = now();
        let total = MAX_RETURNED + 10;
        for i in 0..total {
            recorder.append(sample(
                "switch.plug",
                true,
                later(start, i64::try_from(i).expect("the index fits")),
            ));
            if i % 100 == 0 {
                assert!(recorder.check(), "the writer is still accepting changes");
            }
        }
        let seen = recorder.since(&plug, at("1970-01-01T00:00:00Z"));
        assert_eq!(seen.len(), MAX_RETURNED);
        let oldest_kept = later(
            start,
            i64::try_from(total - MAX_RETURNED).expect("the index fits"),
        );
        assert_eq!(seen[0].last_updated, oldest_kept);
        assert_eq!(
            seen.last().expect("the cap is not zero").last_updated,
            later(start, i64::try_from(total - 1).expect("the index fits"))
        );
    }

    /// One past the cap is a cut answer, and says so (issue #97).
    #[test]
    fn a_read_past_the_cap_says_it_was_cut() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = open(&dir);
        let plug = entity("switch.plug");
        let start = now();
        for i in 0..=MAX_RETURNED {
            recorder.append(sample(
                "switch.plug",
                true,
                later(start, i64::try_from(i).expect("the index fits")),
            ));
            if i % 100 == 0 {
                assert!(recorder.check(), "the writer is still accepting changes");
            }
        }
        let changes = recorder.changes_since(&plug, at("1970-01-01T00:00:00Z"));
        assert_eq!(changes.states.len(), MAX_RETURNED);
        assert!(changes.truncated, "the answer says it was cut");
    }

    /// Exactly the cap is a whole answer, not a cut one.
    #[test]
    fn a_read_of_exactly_the_cap_is_not_cut() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = open(&dir);
        let plug = entity("switch.plug");
        let start = now();
        for i in 0..MAX_RETURNED {
            recorder.append(sample(
                "switch.plug",
                true,
                later(start, i64::try_from(i).expect("the index fits")),
            ));
            if i % 100 == 0 {
                assert!(recorder.check(), "the writer is still accepting changes");
            }
        }
        let changes = recorder.changes_since(&plug, at("1970-01-01T00:00:00Z"));
        assert_eq!(changes.states.len(), MAX_RETURNED);
        assert!(!changes.truncated);
    }

    #[test]
    fn rows_older_than_retention_are_gone_on_the_next_open() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("irori.db");
        let plug = entity("switch.plug");
        {
            let recorder = Recorder::open(&path, 1).expect("open");
            recorder.append(sample("switch.plug", true, at("2020-01-01T00:00:00Z")));
            recorder.append(sample("switch.plug", false, now()));
            // Both are stored. Retention is applied when the file is opened, which is the
            // restart, and once an hour while running.
            assert_eq!(recorder.since(&plug, at("1970-01-01T00:00:00Z")).len(), 2);
        }
        let recorder = Recorder::open(&path, 1).expect("reopen");
        let seen = recorder.since(&plug, at("1970-01-01T00:00:00Z"));
        assert_eq!(seen.len(), 1, "the 2020 reading was past one day");
        assert_ne!(seen[0].last_updated, at("2020-01-01T00:00:00Z"));
    }

    #[test]
    fn a_row_that_does_not_parse_is_skipped() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("irori.db");
        let recorder = Recorder::open(&path, DEFAULT_RETAIN_DAYS).expect("open");
        let when = now();
        recorder.append(sample("switch.plug", true, when));
        let planted = Connection::open(&path).expect("a second connection");
        planted
            .execute(
                "INSERT INTO state_history (entity_id, updated_ns, state) VALUES (?1, ?2, ?3)",
                (
                    "switch.plug",
                    nanos(when).expect("the timestamp fits"),
                    "not json",
                ),
            )
            .expect("the bad row is planted");
        let seen = recorder.since(&entity("switch.plug"), at("1970-01-01T00:00:00Z"));
        assert_eq!(seen.len(), 1, "the unreadable row is not a change");
        assert_eq!(seen[0].state, Some(State::Switch(SwitchState { on: true })));
    }

    #[test]
    fn zero_days_of_retention_is_refused() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let error = Recorder::open(&dir.path().join("irori.db"), 0).expect_err("refused");
        assert_eq!(error.to_string(), "retain_days must be at least 1");
    }

    #[test]
    fn retention_runs_while_saves_keep_arriving() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("irori.db");
        let recorder =
            Recorder::open_pruning_every(&path, 1, Duration::from_millis(200)).expect("open");
        let plug = entity("switch.plug");
        recorder.append(sample("switch.plug", true, at("2020-01-01T00:00:00Z")));
        recorder.append(sample("switch.plug", false, now()));
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(2) {
            // A check is a job. The old prune ran only after a minute with no jobs at all.
            assert!(recorder.check(), "the writer is still up");
            std::thread::sleep(Duration::from_millis(20));
        }
        let seen = recorder.since(&plug, at("1970-01-01T00:00:00Z"));
        assert_eq!(
            seen.len(),
            1,
            "the 2020 reading was deleted while the writer was busy"
        );
        assert_ne!(seen[0].last_updated, at("2020-01-01T00:00:00Z"));
    }

    #[test]
    fn a_retention_longer_than_a_span_keeps_the_rows() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("irori.db");
        let recorder = Recorder::open(&path, u32::MAX)
            .expect("a span that does not fit does not stop the writer");
        let when = now();
        recorder.append(sample("switch.plug", true, when));
        let seen = recorder.since(&entity("switch.plug"), at("1970-01-01T00:00:00Z"));
        assert_eq!(seen.len(), 1, "rows stay when the cutoff cannot be built");
        assert!(recorder.check());
    }

    #[test]
    fn forgetting_does_not_wait_for_a_full_save_queue() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("irori.db");
        let recorder = Recorder::open(&path, DEFAULT_RETAIN_DAYS).expect("open");
        // Holds the write lock so the writer blocks inside its first save. The save queue can
        // then fill without the writer draining it.
        let held = Connection::open(&path).expect("a second connection");
        held.execute_batch("BEGIN EXCLUSIVE")
            .expect("the file can be locked");
        let when = now();
        let plug = entity("switch.plug");
        recorder.append(sample("switch.plug", true, when));
        for index in 0..QUEUE {
            recorder.append(sample(
                "switch.plug",
                true,
                later(when, i64::try_from(index + 1).expect("the index fits")),
            ));
        }
        let started = Instant::now();
        recorder.forget(&plug);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "forget waited on the save queue: {:?}",
            started.elapsed()
        );
        drop(held);
        assert!(
            recorder.since(&plug, at("1970-01-01T00:00:00Z")).is_empty(),
            "the delete still landed after the saves that were already queued"
        );
    }

    fn at_ns(ns: i64) -> Timestamp {
        Timestamp::from_jiff(
            jiff::Timestamp::from_nanosecond(i128::from(ns)).expect("the timestamp fits"),
        )
    }

    /// A command an extension sent is found by its context, with the flow's name and what made
    /// it call, and goes with the changes of its day.
    #[test]
    fn a_flows_commands_are_found_by_context_and_pruned_by_age() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("irori.db");
        let recorder = Recorder::open(&path, 10).expect("open");
        let now = Timestamp::from_jiff(jiff::Timestamp::now());
        let old = Timestamp::from_jiff(
            jiff::Timestamp::now()
                .checked_sub(jiff::Span::new().hours(24 * 11))
                .expect("in range"),
        );
        let call = |id: &str, at| AutomationCall {
            context_id: id.parse().expect("id"),
            at,
            extension: "automations".parse().expect("id"),
            run_id: "01K5B2Q9A1B2C3D4E5F6G7H8J9".parse().expect("id"),
            run_name: Some("Hall lights".into()),
            parent_id: Some("01K5B2Q9A1B2C3D4E5F6G7H8JA".parse().expect("id")),
        };
        let recent = call("01K5B2Q9A1B2C3D4E5F6G7H8JB", now);
        let gone = call("01K5B2Q9A1B2C3D4E5F6G7H8JC", old);
        recorder.called(recent.clone());
        recorder.called(gone.clone());
        let both = vec![recent.context_id.clone(), gone.context_id.clone()];
        assert_eq!(recorder.calls(both.clone()).len(), 2);
        drop(recorder);

        // Opening it again deletes what is past the window.
        let recorder = Recorder::open(&path, 10).expect("open again");
        let found = recorder.calls(both);
        assert_eq!(found.len(), 1);
        assert_eq!(found[&recent.context_id].run_name, recent.run_name);
        assert_eq!(found[&recent.context_id].parent_id, recent.parent_id);
    }

    /// Several entities are read at once, each cut to its own newest, in the order asked.
    #[test]
    fn the_newest_of_several_entities_are_read_together() {
        let dir = tempfile::tempdir().expect("dir");
        let recorder = Recorder::open(&dir.path().join("irori.db"), 10).expect("open");
        let start = jiff::Timestamp::now();
        for n in 0..5_i32 {
            let at = Timestamp::from_jiff(start + jiff::Span::new().milliseconds(n));
            assert!(recorder.append(reading("sensor.busy", f64::from(n), at)));
        }
        assert!(recorder.append(reading("sensor.calm", 1.0, Timestamp::from_jiff(start))));
        let since = Timestamp::from_jiff(start - jiff::Span::new().hours(1));
        let found = recorder.newest(
            ["sensor.calm", "sensor.busy", "sensor.none"]
                .map(|id| (id.parse().expect("id"), None))
                .to_vec(),
            since,
            3,
        );
        let sizes: Vec<_> = found
            .iter()
            .map(|c| (c.changes.states.len(), c.changes.truncated))
            .collect();
        assert_eq!(sizes, [(1, false), (3, true), (0, false)]);
        let busy = &found[1];
        assert!(busy.changes.states[0].last_updated < busy.changes.states[2].last_updated);
        // What the first of the three changed from, and nothing before the calm one's only one.
        let before = busy.before.as_ref().expect("two are older");
        assert_eq!(
            before.last_updated,
            Timestamp::from_jiff(start + jiff::Span::new().milliseconds(1))
        );
        assert_eq!(found[0].before, None);
        // Going on from where the answer was cut gives the rest, once each.
        let cut = busy.older;
        assert!(cut.is_some());
        assert_eq!(found[0].older, None);
        let rest = recorder.newest(vec![("sensor.busy".parse().expect("id"), cut)], since, 3);
        assert_eq!(rest[0].changes.states.len(), 2);
        assert!(!rest[0].changes.truncated);
        assert_eq!(rest[0].before, None);
        // Nothing in the window: what it was before the window is still known.
        let later = Timestamp::from_jiff(start + jiff::Span::new().hours(1));
        let quiet = recorder.newest(vec![("sensor.calm".parse().expect("id"), None)], later, 3);
        assert!(quiet[0].changes.states.is_empty());
        assert!(quiet[0].before.is_some());
    }

    /// Two changes at the same instant, with the cut between them: each is read once, and the one
    /// left out is what the other changed from.
    #[test]
    fn a_cut_between_two_changes_of_the_same_time_loses_neither() {
        let dir = tempfile::tempdir().expect("dir");
        let recorder = Recorder::open(&dir.path().join("irori.db"), 10).expect("open");
        let start = jiff::Timestamp::now();
        for (value, ms) in [(1.0, 0), (2.0, 0), (3.0, 1)] {
            let at = Timestamp::from_jiff(start + jiff::Span::new().milliseconds(ms));
            assert!(recorder.append(reading("sensor.busy", value, at)));
        }
        let since = Timestamp::from_jiff(start - jiff::Span::new().hours(1));
        let values = |page: &Newest| -> Vec<Option<State>> {
            let states = page.changes.states.iter();
            states.map(|state| state.state.clone()).collect()
        };
        let said = |value| {
            Some(State::Sensor(irori_types::SensorState {
                value: irori_types::SensorValue::Number(value),
            }))
        };
        let busy: EntityId = "sensor.busy".parse().expect("id");
        let first = recorder.newest(vec![(busy.clone(), None)], since, 2);
        assert_eq!(values(&first[0]), [said(2.0), said(3.0)]);
        let before = first[0].before.as_ref().expect("one is older");
        assert_eq!(before.state, said(1.0));
        let rest = recorder.newest(vec![(busy, first[0].older)], since, 2);
        assert_eq!(values(&rest[0]), [said(1.0)]);
        assert_eq!(rest[0].older, None);
    }

    fn reading(name: &str, value: f64, at: Timestamp) -> EntityState {
        EntityState {
            entity_id: entity(name),
            availability: Availability::Available,
            state: Some(State::Sensor(irori_types::SensorState {
                value: irori_types::SensorValue::Number(value),
            })),
            attributes: Default::default(),
            last_changed: at,
            last_updated: at,
            last_reported: at,
            context: Context {
                id: "01K5B2Q9A1B2C3D4E5F6G7H8J9"
                    .parse()
                    .expect("a valid context id"),
                parent_id: None,
                origin: Origin::System,
            },
        }
    }

    /// An hour that closed three days ago, aligned to the clock.
    fn three_days_ago_hour() -> i64 {
        let now = now_ns().expect("now fits in a timestamp");
        stats::align_down(now, stats::HOUR_NS) - 3 * 24 * stats::HOUR_NS
    }

    #[test]
    fn hourly_summaries_outlive_the_detailed_history() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("irori.db");
        let recorder =
            Recorder::open_keeping(&path, Retention::new(1, None).expect("one day")).expect("open");
        let sensor = entity("sensor.temperature");
        let old = three_days_ago_hour();
        recorder.append_with(
            reading("sensor.temperature", 21.5, at_ns(old)),
            Some(irori_types::StateClass::Measurement),
        );
        recorder.append_with(
            reading("sensor.temperature", 22.0, now()),
            Some(irori_types::StateClass::Measurement),
        );
        let points = recorder.summaries(&sensor, at("1970-01-01T00:00:00Z"));
        let kept = points
            .iter()
            .find(|point| nanos(point.start) == Some(old))
            .expect("the hour from three days ago was summarized");
        let difference = (kept.value - 21.5).abs();
        assert!(
            difference < 1e-6,
            "the hour averaged 21.5, got {}",
            kept.value
        );
        assert!(
            recorder.configure(Retention::new(1, None).expect("one day")),
            "retention was applied"
        );
        let seen = recorder.since(&sensor, at("1970-01-01T00:00:00Z"));
        assert!(
            seen.iter().all(|state| state.last_updated != at_ns(old)),
            "the raw reading from three days ago was deleted"
        );
        assert!(
            !seen.is_empty(),
            "the reading from now is still inside the day"
        );
        let after = recorder.summaries(&sensor, at("1970-01-01T00:00:00Z"));
        assert!(
            after.iter().any(|point| nanos(point.start) == Some(old)),
            "the hourly row stays when summaries are kept"
        );
        let short: i64 = Connection::open(&path)
            .expect("a second connection")
            .query_row(
                "SELECT COUNT(*) FROM statistics_short_term WHERE start_ns = ?1",
                [old],
                |row| row.get(0),
            )
            .expect("the short-term table can be counted");
        assert_eq!(
            short, 0,
            "five-minute rows are deleted with the raw changes"
        );
    }

    #[test]
    fn hourly_summaries_can_be_kept_for_a_limited_number_of_days() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("irori.db");
        let recorder = Recorder::open_keeping(&path, Retention::new(1, Some(1)).expect("one day"))
            .expect("open");
        let sensor = entity("sensor.energy");
        let old = three_days_ago_hour();
        recorder.append_with(
            reading("sensor.energy", 100.0, at_ns(old)),
            Some(irori_types::StateClass::TotalIncreasing),
        );
        recorder.append_with(
            reading("sensor.energy", 110.0, now()),
            Some(irori_types::StateClass::TotalIncreasing),
        );
        let before = recorder.summaries(&sensor, at("1970-01-01T00:00:00Z"));
        assert!(
            before.iter().any(|point| nanos(point.start) == Some(old)),
            "the old hour was summarized before retention deleted it"
        );
        assert!(recorder.configure(Retention::new(1, Some(1)).expect("one day")));
        let after = recorder.summaries(&sensor, at("1970-01-01T00:00:00Z"));
        assert!(
            after.iter().all(|point| nanos(point.start) != Some(old)),
            "an hourly row older than summary_days is deleted"
        );
    }

    #[test]
    fn changing_retention_deletes_old_rows_without_a_restart() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = Recorder::open(&dir.path().join("irori.db"), 10).expect("open");
        let plug = entity("switch.plug");
        recorder.append(sample("switch.plug", true, at("2020-01-01T00:00:00Z")));
        recorder.append(sample("switch.plug", false, now()));
        assert_eq!(recorder.since(&plug, at("1970-01-01T00:00:00Z")).len(), 2);
        assert!(recorder.configure(Retention::new(1, None).expect("one day")));
        let seen = recorder.since(&plug, at("1970-01-01T00:00:00Z"));
        assert_eq!(
            seen.len(),
            1,
            "the 2020 reading was dropped when retention shrank"
        );
        assert_ne!(seen[0].last_updated, at("2020-01-01T00:00:00Z"));
    }

    #[test]
    fn a_sensor_with_no_history_yet_is_still_marked_for_summaries() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("irori.db");
        let recorder = Recorder::open(&path, 10).expect("open");
        let sensor = entity("sensor.temp");
        recorder.notice(&sensor, StateClass::Measurement);
        assert!(
            recorder.check(),
            "noting a sensor that has not reported yet is not a failed write"
        );
        let connection = rusqlite::Connection::open(&path).expect("the file opens");
        connection
            .busy_timeout(BUSY)
            .expect("the second connection can wait");
        let class: String = connection
            .query_row(
                "SELECT class FROM statistic_entities WHERE entity_id = ?1",
                [sensor.as_str()],
                |row| row.get(0),
            )
            .expect("the sensor is marked");
        assert_eq!(class, "measurement");
    }

    #[test]
    fn summary_retention_cannot_be_shorter_than_the_detailed_history() {
        assert!(Retention::new(0, None).is_err());
        assert!(Retention::new(10, Some(0)).is_err());
        assert!(Retention::new(10, Some(9)).is_err());
        assert_eq!(
            Retention::new(10, Some(10)).expect("equal windows are allowed"),
            Retention {
                retain_days: 10,
                summary_days: Some(10),
            }
        );
        assert!(
            Retention::new(10, None)
                .expect("forever")
                .summary_days
                .is_none()
        );
    }

    #[test]
    fn forgetting_a_sensor_removes_its_summaries() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let recorder = open(&dir);
        let sensor = entity("sensor.temperature");
        let old = three_days_ago_hour();
        recorder.append_with(
            reading("sensor.temperature", 21.5, at_ns(old)),
            Some(irori_types::StateClass::Measurement),
        );
        assert!(
            !recorder
                .summaries(&sensor, at("1970-01-01T00:00:00Z"))
                .is_empty()
        );
        recorder.forget(&sensor);
        assert!(
            recorder
                .summaries(&sensor, at("1970-01-01T00:00:00Z"))
                .is_empty()
        );
    }

    fn memory() -> Connection {
        let connection = Connection::open_in_memory().expect("a memory database");
        connection
            .execute_batch(SCHEMA)
            .expect("the history tables");
        connection
    }

    fn plant(connection: &Connection, state: &EntityState) {
        connection
            .execute(
                "INSERT INTO state_history (entity_id, updated_ns, state) VALUES (?1, ?2, ?3)",
                (
                    state.entity_id.as_str(),
                    nanos(state.last_updated).expect("the timestamp fits"),
                    serde_json::to_string(state).expect("the state can be stored"),
                ),
            )
            .expect("the row is planted");
    }

    fn unavailable(name: &str, value: f64, at: Timestamp) -> EntityState {
        let mut state = reading(name, value, at);
        state.availability = Availability::Unavailable;
        state
    }

    fn short_sum(connection: &Connection, entity_id: &EntityId, start: i64) -> f64 {
        connection
            .query_row(
                "SELECT sum FROM statistics_short_term WHERE entity_id = ?1 AND start_ns = ?2",
                (entity_id.as_str(), start),
                |row| row.get::<_, Option<f64>>(0),
            )
            .expect("the five-minute row was written")
            .expect("the counter's change was recorded")
    }

    #[test]
    fn a_counter_keeps_its_change_when_unavailable_crosses_a_compile() {
        let mut connection = memory();
        let sensor = entity("sensor.energy");
        plant(&connection, &reading("sensor.energy", 100.0, at_ns(1_000)));
        stats::note_class(&connection, &sensor, StateClass::TotalIncreasing, 1_000)
            .expect("the sensor is marked");
        stats::compile(&mut connection, 8, Some(&sensor), stats::FIVE_MIN_NS).expect("period 0");

        // The outage is the newest row when the next compile starts, so the baseline is not
        // the single latest raw row.
        plant(
            &connection,
            &unavailable("sensor.energy", 100.0, at_ns(stats::FIVE_MIN_NS + 1_000)),
        );
        stats::compile(&mut connection, 8, Some(&sensor), 2 * stats::FIVE_MIN_NS)
            .expect("period 1");

        plant(
            &connection,
            &reading(
                "sensor.energy",
                130.0,
                at_ns(2 * stats::FIVE_MIN_NS + 1_000),
            ),
        );
        stats::compile(&mut connection, 8, Some(&sensor), 3 * stats::FIVE_MIN_NS)
            .expect("period 2");

        let sum = short_sum(&connection, &sensor, 2 * stats::FIVE_MIN_NS);
        assert!(
            (sum - 30.0).abs() < 1e-6,
            "the change across the outage was {sum}, not 30"
        );
    }

    #[test]
    fn a_counter_uses_the_compiled_last_when_the_raw_reading_is_gone() {
        let mut connection = memory();
        let sensor = entity("sensor.energy");
        plant(&connection, &reading("sensor.energy", 100.0, at_ns(1_000)));
        stats::note_class(&connection, &sensor, StateClass::TotalIncreasing, 1_000)
            .expect("the sensor is marked");
        stats::compile(&mut connection, 8, Some(&sensor), stats::FIVE_MIN_NS).expect("period 0");
        connection
            .execute("DELETE FROM state_history", [])
            .expect("retention removed the raw rows");

        plant(
            &connection,
            &reading("sensor.energy", 140.0, at_ns(stats::FIVE_MIN_NS + 1_000)),
        );
        stats::compile(&mut connection, 8, Some(&sensor), 2 * stats::FIVE_MIN_NS)
            .expect("period 1");

        let sum = short_sum(&connection, &sensor, stats::FIVE_MIN_NS);
        assert!(
            (sum - 40.0).abs() < 1e-6,
            "the change from the stored last was {sum}, not 40"
        );
    }

    #[test]
    fn a_counter_uses_the_hourly_last_when_the_finer_rows_are_gone() {
        let mut connection = memory();
        let sensor = entity("sensor.energy");
        // The raw rows and the five-minute rows are gone. The hour still stores the last
        // reading, and the next compile starts after that hour.
        connection
            .execute(
                "INSERT INTO statistic_entities (entity_id, class, compiled_until_ns)
                 VALUES ('sensor.energy', 'total_increasing', ?1)",
                [stats::HOUR_NS],
            )
            .expect("the sensor is marked");
        connection
            .execute(
                "INSERT INTO statistics (entity_id, start_ns, mean, min, max, sum, last)
                 VALUES ('sensor.energy', 0, NULL, NULL, NULL, 50.0, 50.0)",
                [],
            )
            .expect("the hour stores the last reading");
        plant(
            &connection,
            &reading("sensor.energy", 80.0, at_ns(stats::HOUR_NS + 1_000)),
        );
        stats::compile(
            &mut connection,
            8,
            Some(&sensor),
            stats::HOUR_NS + stats::FIVE_MIN_NS,
        )
        .expect("the next five minutes");

        let sum = short_sum(&connection, &sensor, stats::HOUR_NS);
        assert!(
            (sum - 30.0).abs() < 1e-6,
            "the change from the hourly last was {sum}, not 30"
        );
    }

    #[test]
    fn prune_keeps_five_minute_rows_of_an_hour_that_is_not_finished() {
        let connection = memory();
        let hour = 10 * stats::HOUR_NS;
        // Twenty minutes into the hour: past the cutoff, still before the hour is rolled up.
        let cutoff = hour + 3 * stats::FIVE_MIN_NS;
        let compiled_until = hour + 4 * stats::FIVE_MIN_NS;
        let finished = hour + stats::HOUR_NS;
        connection
            .execute(
                "INSERT INTO statistic_entities (entity_id, class, compiled_until_ns)
                 VALUES ('sensor.open', 'total_increasing', ?1),
                        ('sensor.done', 'total_increasing', ?2)",
                (compiled_until, finished),
            )
            .expect("the sensors are marked");
        for (id, start, sum) in [
            ("sensor.open", hour - stats::FIVE_MIN_NS, 1.0),
            ("sensor.open", hour, 2.0),
            ("sensor.open", hour + 2 * stats::FIVE_MIN_NS, 3.0),
            ("sensor.open", hour + 4 * stats::FIVE_MIN_NS, 4.0),
            ("sensor.done", hour, 9.0),
        ] {
            connection
                .execute(
                    "INSERT INTO statistics_short_term
                        (entity_id, start_ns, mean, min, max, sum, last)
                     VALUES (?1, ?2, NULL, NULL, NULL, ?3, ?3)",
                    (id, start, sum),
                )
                .expect("a five-minute row");
        }

        prune_before(
            &connection,
            &Retention::new(1, None).expect("one day"),
            cutoff,
        )
        .expect("prune");

        let mut listed = connection
            .prepare(
                "SELECT start_ns FROM statistics_short_term
                 WHERE entity_id = 'sensor.open' ORDER BY start_ns",
            )
            .expect("the table can be read");
        let kept: Vec<i64> = listed
            .query_map([], |row| row.get(0))
            .expect("the rows can be listed")
            .collect::<Result<Vec<_>, _>>()
            .expect("every row parses");
        assert_eq!(
            kept,
            vec![
                hour,
                hour + 2 * stats::FIVE_MIN_NS,
                hour + 4 * stats::FIVE_MIN_NS
            ],
            "the open hour stays, including the periods already past the cutoff"
        );
        let done: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM statistics_short_term WHERE entity_id = 'sensor.done'",
                [],
                |row| row.get(0),
            )
            .expect("the finished sensor can be counted");
        assert_eq!(done, 0, "a finished hour's five-minute rows are deleted");
    }

    fn gone(name: &str, value: f64, at: Timestamp) -> EntityState {
        EntityState {
            availability: Availability::Unavailable,
            ..reading(name, value, at)
        }
    }

    /// The five-minute changes stored for `sensor`, by period.
    fn periods(connection: &Connection, sensor: &EntityId) -> Vec<(i64, Option<f64>)> {
        let mut rows = connection
            .prepare(
                "SELECT start_ns / ?2, sum FROM statistics_short_term
                 WHERE entity_id = ?1 ORDER BY start_ns",
            )
            .expect("the table can be read");
        rows.query_map(
            rusqlite::params![sensor.as_str(), stats::FIVE_MIN_NS],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("the rows can be listed")
        .collect::<Result<_, _>>()
        .expect("every row parses")
    }

    #[test]
    fn a_counter_that_is_offline_has_no_total_and_one_that_stands_still_has_zero() {
        let mut connection = memory();
        let sensor = entity("sensor.energy");
        stats::note_class(&connection, &sensor, StateClass::TotalIncreasing, 1_000)
            .expect("the sensor is marked");
        let five = stats::FIVE_MIN_NS;
        for state in [
            reading("sensor.energy", 10.0, at_ns(1_000)),
            // Offline within period 1, back within period 4.
            gone("sensor.energy", 10.0, at_ns(five + 1_000)),
            reading("sensor.energy", 13.0, at_ns(4 * five + 1_000)),
        ] {
            plant(&connection, &state);
        }
        // In two turns, as the writer does it: what it was between them is remembered.
        stats::compile(&mut connection, 8, Some(&sensor), 3 * five).expect("the first turn");
        connection
            .execute(
                "DELETE FROM state_history WHERE updated_ns < ?1",
                [3 * five],
            )
            .expect("the rows the first turn read are deleted");
        stats::compile(&mut connection, 8, Some(&sensor), 6 * five).expect("the second turn");

        assert_eq!(
            periods(&connection, &sensor),
            vec![
                (0, None),
                (1, Some(0.0)), // it was there for a second of it
                (4, Some(3.0)), // what it counted meanwhile
                (5, Some(0.0)),
            ]
        );
    }

    #[test]
    fn a_period_irori_did_not_run_in_has_no_total() {
        let mut connection = memory();
        let sensor = entity("sensor.energy");
        let five = stats::FIVE_MIN_NS;
        stats::note_class(&connection, &sensor, StateClass::TotalIncreasing, 1_000)
            .expect("the sensor is marked");
        plant(&connection, &reading("sensor.energy", 10.0, at_ns(1_000)));
        let mut run = Run::default();
        run.seen(&connection, 500).expect("started");
        run.seen(&connection, 2 * five + 1).expect("running");
        // A new process, or the same one on a computer that slept.
        run.seen(&connection, 6 * five + 1).expect("started again");
        stats::compile(&mut connection, 16, Some(&sensor), 7 * five).expect("compile");

        let seen: Vec<i64> = periods(&connection, &sensor)
            .into_iter()
            .map(|(period, _)| period)
            .collect();
        assert_eq!(seen, [0, 1, 2, 6]);
        let runs: i64 = connection
            .query_row("SELECT COUNT(*) FROM recorder_runs", [], |row| row.get(0))
            .expect("the runs can be counted");
        assert_eq!(runs, 2);
    }

    #[test]
    fn totals_have_the_hour_under_way_and_leave_out_the_ones_with_no_record() {
        let mut connection = memory();
        let sensor = entity("sensor.energy");
        let hour = stats::HOUR_NS;
        stats::note_class(&connection, &sensor, StateClass::TotalIncreasing, 1_000)
            .expect("the sensor is marked");
        for state in [
            reading("sensor.energy", 10.0, at_ns(1_000)),
            reading("sensor.energy", 12.0, at_ns(hour / 2)),
            gone("sensor.energy", 12.0, at_ns(hour - 1_000)),
            reading("sensor.energy", 17.0, at_ns(2 * hour + 1_000)),
        ] {
            plant(&connection, &state);
        }
        stats::compile(
            &mut connection,
            64,
            Some(&sensor),
            2 * hour + 2 * stats::FIVE_MIN_NS,
        )
        .expect("compile");

        let all = stats::counted(&connection, &sensor, 0, 3 * hour).expect("the hours");
        assert_eq!(all, vec![(at_ns(0), 2.0), (at_ns(2 * hour), 5.0)]);
        let first = stats::counted(&connection, &sensor, 0, hour).expect("one hour");
        assert_eq!(first, vec![(at_ns(0), 2.0)]);
    }
}
