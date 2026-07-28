//! **Data sources** — the console's second ingress path, and the one that does
//! not need a server.
//!
//! The console began as a client of `quant serve`: [`fetch`](super::fetch) polls
//! routes on a timer and folds JSON into the [`Snapshot`](super::widget::Snapshot).
//! That makes the engine a prerequisite for looking at anything. A data source
//! is the other half — a driver that reads a database, an HTTP endpoint or a
//! stream **directly**, so an operator can point a grid at real data with
//! nothing else running.
//!
//! A source is a long-running **service**, not a function call: it holds a
//! connection, it retries, and it runs for days. So the shape is a trait plus a
//! supervisor rather than a `fetch()`:
//!
//! - [`DataSource`] is what a plugin author writes — [`describe`](DataSource::describe)
//!   for the columns, [`run`](DataSource::run) to pump rows until cancelled.
//!   Two rhythms, one trait: a polling driver is a `run` loop with a sleep, a
//!   streaming driver is a `run` loop with a socket.
//! - [`Supervisor`] owns every service's lifecycle — spawn, bounded sink,
//!   drain-on-tick, backoff with jitter, cancellation — and its *truth*: a
//!   source that died at 3am and a source with nothing to say look identical
//!   unless something makes the difference visible ([`State`]).
//!
//! **The snapshot keeps ONE writer.** A service never touches it. Each owns a
//! bounded channel; the run loop drains it on tick, exactly as
//! [`Fetcher::drain`](super::fetch::Fetcher::drain) does. So the render path
//! stays single-threaded and lock-free, a slow driver applies backpressure to
//! itself instead of to the UI, and a wedged one cannot stall a frame. A full
//! sink is a *reportable state* ([`State::Lagging`]) carrying a dropped count,
//! never a silent discard.
//!
//! Drivers live in the submodules and register in [`build`]. They are compiled
//! in, on purpose: a `.so` in a config directory is arbitrary code with none of
//! the ceiling a compiled-in driver has. "Easy to write one" is served by the
//! trait being small and the supervisor doing the hard part — an author writes
//! `describe` and `run` and gets retries, backoff, cancellation, backpressure
//! and a status row for free.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use super::grid::{Column, GridRow};

pub mod http;
pub mod surreal;
#[cfg(feature = "sqlite")]
pub mod sqlite;
pub mod sse;

mod supervisor;

pub use supervisor::{Service, Supervisor};

/// How many rows a service buffers before the sink is full and it starts
/// reporting [`State::Lagging`]. Batches, not rows: a streaming driver sends
/// one batch per frame, a poller one per interval.
pub const SINK_CAPACITY: usize = 64;

/// How many rows a streaming source keeps. An [`Batch::Append`] source left
/// running for a day would otherwise grow without bound — the grid can only
/// show a screenful, and an operator scrolling back through a week of ticks is
/// not a use case the console serves.
pub const WINDOW: usize = 5_000;

/// What a source is and what it returns.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceInfo {
    /// The name it is configured under — what a widget's `source` names.
    pub name: String,
    /// The columns its rows have. Authoritative: the grid takes alignment and
    /// headers from here rather than guessing from the first row, so an empty
    /// result still draws a correct header.
    pub columns: Vec<Column>,
}

/// A delivery of rows, and what it means about the ones already shown.
///
/// The distinction is the difference between the two rhythms. A poller's result
/// IS the table — the previous one is stale and must go, or a deleted row would
/// live forever. A stream's messages ADD to what is there.
#[derive(Debug, Clone, PartialEq)]
pub enum Batch {
    /// These rows are the table now. Replaces everything.
    Replace(Vec<GridRow>),
    /// Append to the rolling window, oldest dropped past [`WINDOW`].
    Append(Vec<GridRow>),
}

impl Batch {
    /// The rows carried, whatever the disposition.
    pub fn rows(&self) -> &[GridRow] {
        match self {
            Batch::Replace(r) | Batch::Append(r) => r,
        }
    }
}

/// Why a source stopped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    /// The source could not be reached, or the query failed. Retryable: the
    /// supervisor backs off and tries again.
    #[error("{0}")]
    Transient(String),
    /// The configuration is wrong — a missing DSN, an unresolved `$VAR`, a
    /// query that cannot parse. Retrying cannot fix it, so the supervisor does
    /// not: it goes straight to [`State::Failed`] and waits for the operator.
    #[error("{0}")]
    Config(String),
}

impl SourceError {
    /// A transient failure from anything that renders.
    pub fn transient(e: impl std::fmt::Display) -> SourceError {
        SourceError::Transient(e.to_string())
    }
    /// A configuration failure from anything that renders.
    pub fn config(e: impl std::fmt::Display) -> SourceError {
        SourceError::Config(e.to_string())
    }
    /// Whether retrying this could ever succeed.
    pub fn retryable(&self) -> bool {
        matches!(self, SourceError::Transient(_))
    }
}

/// What a service is currently doing. This is the whole reason the supervisor
/// exists rather than `tokio::spawn` and hope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Spawned, connecting.
    Starting,
    /// Rows are arriving.
    Running,
    /// The sink is full and rows are being dropped. Carries how many.
    Lagging { dropped: u64 },
    /// It broke and is backing off. Carries the error and the attempt number.
    Retrying { error: String, attempt: u32 },
    /// Retries exhausted, or a configuration error retrying cannot fix. Needs
    /// the operator.
    Failed { error: String },
    /// The driver returned `Ok` — the stream ended on purpose — or the operator
    /// stopped it.
    Stopped,
}

impl State {
    /// The one-word label the `sources` widget shows.
    pub fn label(&self) -> &'static str {
        match self {
            State::Starting => "starting",
            State::Running => "running",
            State::Lagging { .. } => "lagging",
            State::Retrying { .. } => "retrying",
            State::Failed { .. } => "failed",
            State::Stopped => "stopped",
        }
    }

    /// Whether this state is one an operator should be looking at.
    pub fn is_bad(&self) -> bool {
        matches!(self, State::Failed { .. } | State::Retrying { .. })
    }

    /// The error text, if this state carries one.
    pub fn error(&self) -> Option<&str> {
        match self {
            State::Retrying { error, .. } | State::Failed { error } => Some(error),
            _ => None,
        }
    }
}

/// What a driver hands back to the supervisor. Rows and notes share one channel
/// so a note can never overtake the rows it describes — "failed" arriving before
/// the last good batch would show an error over stale data with no way to tell.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Event {
    /// The columns, sent once on connect (and again if a driver reshapes).
    Columns(Vec<Column>),
    /// Rows.
    Rows(Batch),
    /// A lifecycle transition the driver's own loop knows about.
    Note(Note),
}

/// A lifecycle transition reported by the service loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Note {
    /// `run` was entered — connecting.
    Starting,
    /// `run` returned `Err` and a retry is scheduled.
    Retrying { error: String, attempt: u32 },
    /// Retries are exhausted, or the error was not retryable.
    Failed { error: String },
    /// `run` returned `Ok` — the source is done and will not be restarted.
    Ended,
    /// **Something the driver wants ON THE RECORD, without changing its state.**
    ///
    /// Every other note is a transition, and the supervisor folds it into the
    /// one `State` a service has. That is the right model for "what is this
    /// source doing now" and the wrong one for "what did it just say": a
    /// database that answers three statements, two of them fine and one an
    /// error, is one `State` and three things worth reading.
    ///
    /// These go to [`crate::console::activity`] — the SOURCE tab's log — and
    /// nowhere near `State`, so a driver cannot talk its way into looking
    /// healthy or broken. Saying is not being.
    Said {
        severity: crate::console::theme::Severity,
        text: String,
    },
}

/// The end of the bounded channel a driver writes rows to.
///
/// [`send`](Sink::send) never blocks and never awaits: a driver that outruns the
/// UI increments a dropped count and keeps going, rather than parking on a full
/// channel and turning its own backpressure into a stalled socket. The count is
/// what [`State::Lagging`] reports, so the loss is visible instead of silent.
#[derive(Clone)]
pub struct Sink {
    tx: mpsc::Sender<Event>,
    dropped: Arc<AtomicU64>,
    /// Batches accepted since the attempt began — the evidence that a
    /// connection actually WORKED before it broke.
    delivered: Arc<AtomicU64>,
    /// The columns the consumer has, as far as this sink knows: what makes
    /// [`declare`](Sink::declare) idempotent, and what a dropped declaration
    /// deliberately leaves unset so the next call retries.
    declared: Arc<std::sync::Mutex<Option<Vec<Column>>>>,
}

impl Sink {
    pub(crate) fn new(tx: mpsc::Sender<Event>, dropped: Arc<AtomicU64>) -> Sink {
        Sink {
            tx,
            dropped,
            delivered: Arc::new(AtomicU64::new(0)),
            declared: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// Declare the columns, unless the consumer already has exactly these.
    ///
    /// Call before the first batch; a driver whose shape depends on the data (a
    /// SQL query) calls it once it knows, and again whenever the shape changes.
    /// Re-declaring the SAME columns is suppressed here rather than by each
    /// driver, because resending them every poll would reset the operator's
    /// column widths and hidden set on every tick.
    ///
    /// Returns whether the consumer now HAS them — true when the declaration
    /// landed or was already in force, false when the channel was full. Every
    /// driver used to keep its own `declared` copy and update it whether or not
    /// the offer got through: one dropped declaration during a lag burst and
    /// the shape was never sent again, after which `Table::new` truncated every
    /// row to the columns the consumer still had. For SSE, which declares once
    /// on connect, that meant every cell of every row blank for the life of the
    /// process.
    pub fn declare(&self, columns: Vec<Column>) -> bool {
        let mut last = self
            .declared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if last.as_ref() == Some(&columns) {
            return true;
        }
        // A shape derived from REAL records is never replaced by the nameless
        // placeholder a payload with no records shapes to.
        //
        // Here rather than in each driver: the sse driver learned this and
        // carries a `!rows.is_empty()` guard with a paragraph explaining it,
        // while the http poller — the one that hits it most, because
        // `{"orders": []}` is what a flat account returns — did not. Its header
        // collapsed to one blank column on every empty poll and came back on the
        // next non-empty one, so the columns flickered with the data. The sink
        // is the one place every driver goes through.
        //
        // `true`, because the question is "does the consumer have a shape" and
        // it does — just not this one. The driver goes on to send the rows,
        // which for an empty payload is an empty batch: the grid empties and
        // keeps its header, which is what the placeholder was for.
        if super::table::json::is_placeholder(&columns)
            && last
                .as_ref()
                .is_some_and(|c| !super::table::json::is_placeholder(c))
        {
            return true;
        }
        if self.offer(Event::Columns(columns.clone())) {
            *last = Some(columns);
            true
        } else {
            false
        }
    }

    /// Deliver rows. Returns whether they were accepted — a driver that cares
    /// can slow itself down, but none is required to.
    pub fn send(&self, batch: Batch) -> bool {
        self.offer(Event::Rows(batch))
    }

    fn offer(&self, ev: Event) -> bool {
        match self.tx.try_send(ev) {
            Ok(()) => {
                self.delivered.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
            // The supervisor is gone — the console is shutting down, or this
            // service was stopped. Not an error; `cancel` will be set too.
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// How many batches have been dropped for a full sink.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Whether this attempt has delivered anything at all.
    pub(crate) fn delivered(&self) -> u64 {
        self.delivered.load(Ordering::Relaxed)
    }

    /// Forget the drop count, at the start of a fresh attempt.
    ///
    /// Reset HERE, in the producer's timeline, rather than when the supervisor
    /// applies the `Starting` note: the note is drained long after the drops it
    /// is supposed to precede, so resetting on receipt discards losses that
    /// have already happened on the new connection.
    pub(crate) fn reset_dropped(&self) {
        self.dropped.store(0, Ordering::Relaxed);
        self.delivered.store(0, Ordering::Relaxed);
    }

    /// Try to report a lifecycle transition without counting a failure as data
    /// loss — a note that does not fit is retried by the caller, not dropped.
    pub(crate) fn try_note(&self, note: Note) -> bool {
        self.tx.try_send(Event::Note(note)).is_ok()
    }

    /// A clone of the raw sender, for the one case that must not give up.
    pub(crate) fn sender(&self) -> mpsc::Sender<Event> {
        self.tx.clone()
    }
}

/// The stop signal handed to a running driver.
///
/// A driver must treat this as a *deadline*, not a suggestion: a `run` loop
/// selects on it alongside its socket, and a poller checks it around its sleep.
/// The supervisor does not abort the task — a driver holding a database handle
/// should close it — so a loop that ignores `cancel` never stops.
#[derive(Clone)]
pub struct Cancel {
    rx: watch::Receiver<bool>,
}

impl Cancel {
    pub(crate) fn new(rx: watch::Receiver<bool>) -> Cancel {
        Cancel { rx }
    }

    /// Whether stop has been asked for. Cheap; call it in a loop condition.
    ///
    /// A CLOSED channel counts, exactly as it does in
    /// [`cancelled`](Self::cancelled): the sender lives on the `Service`, so it
    /// is gone precisely when the supervisor has dropped or replaced this
    /// service. The two used to disagree — `cancelled()` returned, while
    /// `is_cancelled()` answered `false` forever — so a driver that polls the
    /// flag instead of awaiting it would run on after the supervisor had let
    /// go of it, with nowhere to send its rows.
    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow() || self.rx.has_changed().is_err()
    }

    /// Resolves when stop is asked for. `select!` this against the driver's own
    /// work so a cancelled source stops now rather than at the end of its
    /// interval.
    pub async fn cancelled(&mut self) {
        // Already set: return immediately rather than waiting for a *change*
        // that has already happened.
        if self.is_cancelled() {
            return;
        }
        while self.rx.changed().await.is_ok() {
            if *self.rx.borrow() {
                return;
            }
        }
        // The sender is gone, which only happens when the supervisor drops the
        // service. That is a stop.
    }

    /// Sleep for `d`, or return early if cancelled. The shape every polling
    /// driver needs between two queries; returns whether it slept the whole way
    /// (`true`) or was cut short (`false`).
    /// **Run `work` to completion, or give up the moment stop is asked for.**
    ///
    /// `None` means cancelled — the driver should return `Ok(())` and let go of
    /// whatever it is holding.
    ///
    /// Every driver awaits something it does not control: a socket, a query, a
    /// file. A bare `.await` on any of them cannot see the cancel flag, so
    /// closing a pane drops the `Service` while its task stays parked holding
    /// the connection — open and close the pane N times inside one timeout and
    /// the process holds N stuck tasks, each of which will still go on to run
    /// its query when it wakes.
    ///
    /// `sse` hit that, documented it, and fixed it inline with a `select!`.
    /// `http` and `surrealdb` were then written with the same bare await,
    /// because a fix inside one driver is not a fix any other driver can
    /// inherit. This is that `select!`, once, where a new driver gets it by
    /// asking for it — and `no_driver_awaits_a_request_without_the_cancel`
    /// fails the build when one does not.
    pub async fn race<F, T>(&mut self, work: F) -> Option<T>
    where
        F: std::future::Future<Output = T>,
    {
        tokio::select! {
            biased;
            () = self.cancelled() => None,
            v = work => Some(v),
        }
    }

    pub async fn sleep(&mut self, d: Duration) -> bool {
        tokio::select! {
            biased;
            () = self.cancelled() => false,
            () = tokio::time::sleep(d) => true,
        }
    }
}

/// A source the console runs. One instance per configured entry.
///
/// Implement this and register the kind in [`build`] to add a data source. The
/// supervisor handles everything around it: it will call `run` again after a
/// [`SourceError::Transient`], backing off; it will never call `run`
/// concurrently on the same instance; and it will set `cancel` and wait rather
/// than aborting the task.
#[async_trait::async_trait]
pub trait DataSource: Send {
    /// The columns and the name, for the grid header and the `sources` widget.
    /// Called off the run loop, so it must not block.
    fn describe(&self) -> SourceInfo;

    /// Pump rows into `sink` until `cancel` fires.
    ///
    /// Returning `Ok` means the source is **done on purpose** — a finite query,
    /// a stream that closed cleanly, a cancellation — and it will not be
    /// restarted. Returning `Err` means it broke; a
    /// [`Transient`](SourceError::Transient) is retried with backoff, a
    /// [`Config`](SourceError::Config) is not.
    async fn run(&mut self, sink: Sink, cancel: Cancel) -> Result<(), SourceError>;
}

/// The configuration one source is built from — a row of `sources.json`, plus
/// whatever the widget asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// The configured name; also [`SourceInfo::name`].
    pub name: String,
    /// Which driver runs it.
    pub kind: String,
    /// Where it lives — a file path, a URL, a connection string.
    pub dsn: String,
    /// The query, for the drivers that take one.
    pub query: String,
    /// A bearer credential, for the drivers that need one. Should NAME an
    /// environment variable (`$QUANT_INFLUX_TOKEN`) rather than hold a secret —
    /// see [`Config::resolve`].
    pub token: String,
    /// How often a polling driver re-runs. Streaming drivers ignore it.
    pub every: Duration,
    /// The SurrealDB namespace. Not a secret; plain config.
    pub namespace: String,
    /// The SurrealDB database. Not a secret; plain config.
    pub database: String,
    /// A username, for drivers that authenticate with a pair rather than a
    /// token. A username is not a secret — [`Config::pass`] is, and goes
    /// through [`Config::resolve`] like [`Config::token`].
    pub user: String,
    /// A password. Should NAME an environment variable (`"$SURREAL_PASS"`)
    /// exactly as [`Config::token`] should; see [`Config::resolve`].
    pub pass: String,
}

impl Config {
    /// A named, kinded source with the default interval.
    pub fn new(name: impl Into<String>, kind: impl Into<String>) -> Config {
        Config {
            name: name.into(),
            kind: kind.into(),
            dsn: String::new(),
            query: String::new(),
            every: Duration::from_secs(1),
            ..Config::default()
        }
    }

    /// Resolve a `$VAR` reference against the environment.
    ///
    /// A config file in a user config directory is exactly where a database
    /// password would otherwise sit, at whatever mode the umask gave it. So a
    /// value may NAME an environment variable instead of holding a secret, and
    /// an unresolved one is a *visible* [`SourceError::Config`] naming the
    /// variable — never an empty string quietly used as a password.
    pub fn resolve(value: &str) -> Result<String, SourceError> {
        let Some(var) = value.strip_prefix('$') else {
            return Ok(value.to_string());
        };
        // `$$` escapes a literal leading dollar.
        if let Some(rest) = var.strip_prefix('$') {
            return Ok(format!("${rest}"));
        }
        if var.is_empty() {
            return Err(SourceError::config(
                "`$` is not an environment variable name",
            ));
        }
        std::env::var(var)
            .map_err(|_| SourceError::config(format!("{var} is not set in the environment")))
    }
}

/// Build a driver for a configured source. Returns `None` for an unknown kind —
/// the supervisor reports that as [`State::Failed`] naming the kind, rather than
/// leaving a configured source silently absent.
pub fn build(cfg: &Config) -> Option<Box<dyn DataSource>> {
    match cfg.kind.as_str() {
        "http" => Some(Box::new(http::HttpSource::new(cfg))),
        "surrealdb" => Some(Box::new(surreal::SurrealSource::new(cfg))),
        "sse" => Some(Box::new(sse::SseSource::new(cfg))),
        #[cfg(feature = "sqlite")]
        "sqlite" => Some(Box::new(sqlite::SqliteSource::new(cfg))),
        _ => None,
    }
}

/// The kinds this build can run, for the SOURCE dropdown and `:sources`.
///
/// Compiled from the same `cfg`s as [`build`], so a kind cannot appear in the
/// dropdown that the binary cannot actually construct — the two lists being
/// written separately is how "select a source, get a silent failure" happens.
pub fn kinds() -> &'static [&'static str] {
    &[
        "http",
        "surrealdb",
        "sse",
        #[cfg(feature = "sqlite")]
        "sqlite",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_sink_counts_the_loss_instead_of_blocking() {
        let (tx, _rx) = mpsc::channel(1);
        let sink = Sink::new(tx, Arc::new(AtomicU64::new(0)));
        assert!(sink.send(Batch::Replace(vec![])), "the first fits");
        // The second has nowhere to go. It must not block the driver, and the
        // loss must be counted rather than swallowed.
        assert!(!sink.send(Batch::Replace(vec![])));
        assert_eq!(sink.dropped(), 1);
    }

    /// The nameless placeholder never replaces a shape derived from real
    /// records — for EVERY driver, because the sink is where they all go.
    ///
    /// Regression: `Table::from_json` invents one nameless column for a payload
    /// with no records, so an empty result still draws a header. The sse driver
    /// learned not to adopt it and carries a `!rows.is_empty()` guard; the http
    /// poller — which hits it most, since `{"orders": []}` is what a flat
    /// account returns — did not. Its header collapsed to one blank column on
    /// every empty poll and came back on the next non-empty one, so the columns
    /// flickered with the data. A widget whose config names real column keys
    /// rendered nothing at all while it was collapsed.
    #[tokio::test]
    async fn an_empty_payload_does_not_collapse_a_shape_the_source_already_has() {
        let real = super::super::table::Table::from_json(&serde_json::json!([
            {"symbol": "BTC-USD", "px": 1}
        ]))
        .columns;
        let placeholder = super::super::table::Table::from_json(&serde_json::json!([])).columns;
        assert!(
            super::super::table::json::is_placeholder(&placeholder),
            "the shape an empty payload makes: {placeholder:?}"
        );

        let (tx, mut rx) = mpsc::channel(8);
        let sink = Sink::new(tx, Arc::new(AtomicU64::new(0)));

        assert!(sink.declare(real.clone()), "the real shape lands");
        assert!(sink.declare(placeholder.clone()), "and the empty poll is fine");
        // …but it did not go out, so the consumer keeps the header it has.
        assert_eq!(rx.recv().await, Some(Event::Columns(real.clone())));
        assert!(
            rx.try_recv().is_err(),
            "the placeholder was not sent over the top of it"
        );
        // The real shape is still what is in force, so it is not resent either.
        assert!(sink.declare(real));
        assert!(rx.try_recv().is_err(), "and no needless re-declaration");

        // With NO shape yet, the placeholder IS adopted — that is what draws a
        // header over an empty first result instead of a bare box.
        let (tx, mut rx) = mpsc::channel(8);
        let sink = Sink::new(tx, Arc::new(AtomicU64::new(0)));
        assert!(sink.declare(placeholder.clone()));
        assert_eq!(rx.recv().await, Some(Event::Columns(placeholder)));
    }

    /// A dropped column declaration is offered again; an accepted one is not.
    ///
    /// Regression: each driver kept its own "already declared" flag and set it
    /// whether or not the offer landed. One full channel during a lag burst and
    /// the shape was never sent again — after which every row was truncated to
    /// the columns the consumer still had, silently and for good.
    #[tokio::test]
    async fn a_dropped_column_declaration_is_retried() {
        let cols = vec![crate::console::table::column(
            "px",
            crate::console::widget::Align::Left,
        )];
        let (tx, mut rx) = mpsc::channel(1);
        let sink = Sink::new(tx, Arc::new(AtomicU64::new(0)));
        assert!(sink.send(Batch::Replace(vec![])), "fills the channel");
        assert!(
            !sink.declare(cols.clone()),
            "the consumer does NOT have them"
        );

        rx.recv().await;
        assert!(sink.declare(cols.clone()), "retried once there is room");
        assert!(matches!(rx.try_recv(), Ok(Event::Columns(_))));

        // The same shape again is suppressed — resending would reset the
        // operator's column widths and hidden set every poll.
        assert!(sink.declare(cols), "already in force");
        assert!(rx.try_recv().is_err(), "nothing was resent");
    }

    #[test]
    fn a_closed_sink_is_not_counted_as_lag() {
        let (tx, rx) = mpsc::channel(4);
        let sink = Sink::new(tx, Arc::new(AtomicU64::new(0)));
        drop(rx);
        assert!(!sink.send(Batch::Replace(vec![])));
        assert_eq!(
            sink.dropped(),
            0,
            "a stopped service is not a lagging one — that would show every \
             shutdown as data loss"
        );
    }

    /// A dropped sender is a stop, whichever way the driver asks.
    ///
    /// Regression: `cancelled()` returned on a closed channel and
    /// `is_cancelled()` did not, so a driver polling the flag — the shape the
    /// trait docs invite for a loop condition — ran on forever after the
    /// supervisor dropped or replaced its service.
    #[tokio::test]
    async fn a_dropped_supervisor_reads_as_cancelled_both_ways() {
        let (tx, rx) = watch::channel(false);
        let mut cancel = Cancel::new(rx);
        assert!(!cancel.is_cancelled(), "running while the sender lives");
        drop(tx);
        assert!(cancel.is_cancelled(), "the flag agrees with the future");
        cancel.cancelled().await; // and does not hang
    }

    #[tokio::test]
    async fn cancel_already_set_resolves_immediately() {
        let (tx, rx) = watch::channel(false);
        tx.send(true).expect("receiver alive");
        let mut cancel = Cancel::new(rx);
        assert!(cancel.is_cancelled());
        // Would hang if `cancelled` waited for a *change*: the change already
        // happened before anyone awaited.
        cancel.cancelled().await;
    }

    #[tokio::test(start_paused = true)]
    async fn sleep_returns_early_when_cancelled() {
        let (tx, rx) = watch::channel(false);
        let mut cancel = Cancel::new(rx);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let _ = tx.send(true);
        });
        assert!(
            !cancel.sleep(Duration::from_secs(3600)).await,
            "an hour-long poll interval does not delay shutdown by an hour"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn sleep_that_is_not_cancelled_sleeps_the_whole_way() {
        let (_tx, rx) = watch::channel(false);
        let mut cancel = Cancel::new(rx);
        assert!(cancel.sleep(Duration::from_millis(50)).await);
    }

    #[tokio::test]
    async fn a_dropped_supervisor_reads_as_cancelled() {
        let (tx, rx) = watch::channel(false);
        let mut cancel = Cancel::new(rx);
        drop(tx);
        // Not `is_cancelled` — the last value stays false — but a driver
        // awaiting the deadline must still be released, or it leaks.
        cancel.cancelled().await;
    }

    #[test]
    fn an_env_reference_resolves_and_a_missing_one_is_a_named_failure() {
        assert_eq!(Config::resolve("plain").expect("literal"), "plain");
        // Note: no secret is written here — the test sets a variable to a
        // non-secret marker and asserts the plumbing, which is the whole point
        // of the indirection.
        std::env::set_var("QUANTUI_TEST_DSN", "sqlite:///tmp/x.db");
        assert_eq!(
            Config::resolve("$QUANTUI_TEST_DSN").expect("set"),
            "sqlite:///tmp/x.db"
        );
        let err = Config::resolve("$QUANTUI_TEST_ABSENT").expect_err("unset");
        assert!(!err.retryable(), "a missing variable is not retryable");
        assert!(
            err.to_string().contains("QUANTUI_TEST_ABSENT"),
            "the failure names the variable the operator has to set: {err}"
        );
        std::env::remove_var("QUANTUI_TEST_DSN");
    }

    #[test]
    fn a_literal_dollar_can_be_written() {
        assert_eq!(Config::resolve("$$5").expect("escaped"), "$5");
        assert!(Config::resolve("$").is_err());
    }

    #[test]
    fn every_offered_kind_can_actually_be_built() {
        // The dropdown and the registry drifting apart is how "select a source,
        // get nothing, with no error" happens.
        for kind in kinds() {
            let cfg = Config::new("t", *kind);
            assert!(build(&cfg).is_some(), "{kind} is offered but not built");
        }
        assert!(build(&Config::new("t", "nonesuch")).is_none());
    }

    #[test]
    fn state_labels_and_severity() {
        assert_eq!(State::Running.label(), "running");
        assert!(State::Failed { error: "x".into() }.is_bad());
        assert!(
            !State::Lagging { dropped: 9 }.is_bad(),
            "lagging is data, not a fault"
        );
        assert_eq!(
            State::Retrying {
                error: "boom".into(),
                attempt: 2
            }
            .error(),
            Some("boom")
        );
        assert_eq!(State::Starting.error(), None);
    }
}
