//! The service supervisor: spawn, drain, back off, stop — and report.
//!
//! Every configured source runs as a task the console owns. The supervisor is
//! the only thing that knows a task exists, and the only thing that knows what
//! it is doing; a source that died at 3am and a source with nothing to say are
//! the same picture unless someone keeps the difference. That is why the state
//! machine is here and not inside the drivers.
//!
//! The retry loop lives in the spawned task rather than here, so the supervisor
//! stays a *mirror* — it drains events and updates rows and state, it never
//! awaits. Anything else would put a sleep on the render thread's tick.

use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};

use super::{build, Batch, Cancel, Config, Event, Note, Sink, State, SINK_CAPACITY, WINDOW};
use crate::console::grid::{Column, GridRow};

/// How many CONSECUTIVE failures before a source is left [`State::Failed`] for
/// the operator.
///
/// Consecutive is the important word: the count resets as soon as an attempt
/// delivers anything, so a source that blips once an hour and recovers each
/// time never exhausts it. Counting failures over the whole process lifetime
/// meant a healthy source that had survived six unrelated hiccups was retired
/// permanently.
///
/// Eight attempts at the backoff below spans about a minute
/// (0.5 + 1 + 2 + 4 + 8 + 16 + 30), which rides out a database restart. Six
/// spanned ~15s despite the comment here claiming two minutes, and never
/// reached [`BACKOFF_CAP`] at all — the cap was unreachable code.
pub const MAX_ATTEMPTS: u32 = 8;

/// First retry delay; doubles per attempt up to [`BACKOFF_CAP`].
/// How many driver messages are queued for the activity log before the oldest
/// are dropped. A driver saying something every poll must not grow without
/// bound while the UI is slow to drain.
const SAID_CAP: usize = 64;

const BACKOFF_BASE: Duration = Duration::from_millis(500);
/// The ceiling. A source that fails at 3am must not hammer a venue until
/// morning.
const BACKOFF_CAP: Duration = Duration::from_secs(30);

/// One supervised source: what it is, what it is doing, and what it has said.
pub struct Service {
    cfg: Config,
    state: State,
    /// The service's rows AS A TABLE, not as two fields that must be kept in
    /// step.
    ///
    /// `Table` holds the invariants — one cell per column, unique row keys — and
    /// its own doc says the constructors enforce them. Held as a separate
    /// `columns` and `rows`, an `Event::Columns` replaced the header while the
    /// rows still had the old shape, so between that event and the next batch the
    /// pair described nothing. The consumer papered over it by rebuilding a
    /// `Table` from clones of both on EVERY FRAME; normalising once per batch
    /// instead is both correct at rest and less work.
    table: super::super::table::Table,
    /// Rows delivered since the service started — the denominator behind a
    /// "running but empty" diagnosis.
    received: u64,
    dropped: Arc<AtomicU64>,
    /// The drop count as of the previous drain, so `drain` can tell a FRESH
    /// loss from an old one it has already reported.
    dropped_seen: u64,
    last_row_at: Option<Instant>,
    /// When this service was spawned — the observable that says whether `sync`
    /// RESTARTED it or left it alone.
    ///
    /// `#[cfg(test)]` because that is the whole truth: nothing in production
    /// reads it, and a field carried for a test should say so rather than be
    /// silenced with an allow. `uptime()` used to read it and was itself
    /// unused; both went when the widget that displayed it did.
    #[cfg(test)]
    started_at: Instant,
    /// What the driver has SAID since the UI last drained it — see
    /// [`Note::Said`]. Bounded at [`SAID_CAP`].
    said: std::collections::VecDeque<(crate::console::theme::Severity, String)>,
    rx: mpsc::Receiver<Event>,
    /// Dropping this sets the watch channel's sender away, which
    /// [`Cancel::cancelled`] treats as a stop — so a service is cancelled by
    /// being forgotten, with no way to leak a task by forgetting to signal.
    cancel: watch::Sender<bool>,
}

impl Service {
    /// The configuration it was started from.
    pub fn config(&self) -> &Config {
        &self.cfg
    }
    /// Take what the driver has SAID since the last call — see `Note::Said`.
    ///
    /// Draining rather than borrowing, because these are events and not state:
    /// read once, recorded once. Left readable, the UI would append the same
    /// line to the log on every tick.
    pub fn take_said(&mut self) -> Vec<(crate::console::theme::Severity, String)> {
        self.said.drain(..).collect()
    }

    pub fn state(&self) -> &State {
        &self.state
    }
    pub fn columns(&self) -> &[Column] {
        &self.table.columns
    }
    pub fn rows(&self) -> &[GridRow] {
        &self.table.rows
    }
    /// The whole table, for a consumer that wants it — already normalised, so it
    /// need not rebuild one.
    pub fn table(&self) -> &super::super::table::Table {
        &self.table
    }
    /// Rows delivered since it started.
    pub fn received(&self) -> u64 {
        self.received
    }
    /// Batches dropped for a full sink.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// How long since the last row arrived — `None` if none ever has.
    pub fn quiet_for(&self) -> Option<Duration> {
        self.last_row_at.map(|t| t.elapsed())
    }
    /// Ask it to stop. The driver sees `cancel` and returns; the service stays
    /// in the table showing [`State::Stopped`] with its last rows, because a
    /// stopped source that vanishes from the list looks like one that was never
    /// configured.
    fn stop(&mut self) {
        let _ = self.cancel.send(true);
        self.state = State::Stopped;
    }
}

/// Owns every running source.
///
/// The lifecycle is driven by [`sync`](Supervisor::sync) rather than by explicit
/// start/stop calls: the caller says which sources are *wanted* this frame, and
/// the supervisor makes reality match. That is the subscription rule from the
/// Elm plan applied early — a source stops when the last widget reading it
/// closes, with no `stop` written anywhere that could be forgotten.
#[derive(Default)]
pub struct Supervisor {
    services: BTreeMap<String, Service>,
    /// Sources the operator has explicitly stopped. Held so that `sync` does
    /// not immediately restart what `:sources stop` just killed.
    halted: BTreeMap<String, ()>,
}

impl Supervisor {
    pub fn new() -> Supervisor {
        Supervisor::default()
    }

    /// Every service, in configured-name order.
    pub fn services(&self) -> impl Iterator<Item = (&str, &Service)> {
        self.services.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// The services, mutably — for [`Service::take_said`], which drains.
    pub fn services_mut(&mut self) -> impl Iterator<Item = (&str, &mut Service)> {
        self.services.iter_mut().map(|(k, v)| (k.as_str(), v))
    }

    pub fn get(&self, name: &str) -> Option<&Service> {
        self.services.get(name)
    }

    pub fn is_running(&self, name: &str) -> bool {
        self.services.contains_key(name)
    }

    /// Make the running set match `wanted`. Returns the names `wanted` asked
    /// for TWICE with different settings — see below.
    ///
    /// Starts a service for every wanted config that is not running and has not
    /// been halted; stops and forgets every running one no longer wanted.
    /// Idempotent — call it every tick.
    ///
    /// **One name, one service.** `services` is keyed by name, and it used to
    /// be only a convention that `wanted` held one config per name — the caller
    /// builds it from the visible panes, and two panes reading the same source
    /// with different `sql` or `refresh` produce two configs under one name.
    /// The loop below then matched the running service against the first
    /// (mismatch → start), and against the second (mismatch → start again),
    /// every tick: with the console's 200 ms poll that is five to ten driver
    /// spawns and cancels a SECOND, forever, each `start` rebuilding the
    /// service with empty rows — so both panes showed a permanently blank grid
    /// and an `http`/`sse` source reconnected several times a second.
    ///
    /// Now the first config for a name wins and the rest are REPORTED. A
    /// deterministic winner with a warning beats an arbitrary one in silence:
    /// the operator has two panes that disagree about what they are asking for,
    /// and only they can say which is right.
    pub fn sync(&mut self, wanted: &[Config]) -> Vec<String> {
        // Collapse to one config per name FIRST, so the rest of this function
        // works in the same keyspace as `services` does.
        let mut first: Vec<&Config> = Vec::new();
        let mut conflicts: Vec<String> = Vec::new();
        for cfg in wanted {
            match first.iter().find(|k| k.name == cfg.name) {
                // The same pane's config asked for twice is not a conflict —
                // two panes reading a source identically is the normal case.
                Some(kept) if *kept == cfg => {}
                Some(_) => {
                    if !conflicts.contains(&cfg.name) {
                        conflicts.push(cfg.name.clone());
                    }
                }
                None => first.push(cfg),
            }
        }
        for cfg in first {
            if self.halted.contains_key(&cfg.name) {
                continue;
            }
            match self.services.get(&cfg.name) {
                // Already running the SAME thing.
                Some(svc) if svc.cfg == *cfg => continue,
                // Running something else under that name. Matching on the name
                // alone meant an operator could edit the SQL on the SOURCE tab,
                // save, watch the new query on screen, and have the driver keep
                // running the old one until the pane was closed and reopened.
                Some(_) => self.start(cfg.clone()),
                None => self.start(cfg.clone()),
            }
        }
        let keep: Vec<String> = wanted.iter().map(|c| c.name.clone()).collect();
        self.services.retain(|name, svc| {
            let wanted = keep.iter().any(|k| k == name);
            if !wanted {
                // Dropping the Service drops its watch sender, which releases
                // the driver. Signal anyway so a driver polling `is_cancelled`
                // sees `true` rather than merely a closed channel.
                let _ = svc.cancel.send(true);
            }
            wanted
        });
        // A source that is no longer configured cannot stay "halted" forever;
        // otherwise re-adding it to the config would silently never start.
        self.halted
            .retain(|name, ()| keep.iter().any(|k| k == name));
        conflicts
    }

    /// Start one source now, replacing any service already under that name.
    pub fn start(&mut self, cfg: Config) {
        self.halted.remove(&cfg.name);
        let name = cfg.name.clone();
        // Tell the one being replaced, the same way `sync` tells one it drops.
        // Its `Service` — and with it the only cancel sender — is about to be
        // overwritten, and a driver holding the socket must learn that from the
        // flag it polls, not from a channel silently closing under it.
        if let Some(old) = self.services.get(&name) {
            let _ = old.cancel.send(true);
        }
        let (tx, rx) = mpsc::channel(SINK_CAPACITY);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let dropped = Arc::new(AtomicU64::new(0));

        let mut svc = Service {
            table: super::super::table::Table::empty(),
            received: 0,
            dropped: Arc::clone(&dropped),
            dropped_seen: 0,
            last_row_at: None,
            #[cfg(test)]
            started_at: Instant::now(),
            said: std::collections::VecDeque::new(),
            rx,
            cancel: cancel_tx,
            state: State::Starting,
            cfg: cfg.clone(),
        };

        match build(&cfg) {
            Some(driver) => {
                // `describe` gives the header before a single row arrives, so an
                // empty result still draws a correct, aligned table.
                let info = driver.describe();
                svc.table = super::super::table::Table::new(
                    info.columns,
                    std::mem::take(&mut svc.table.rows),
                );
                let sink = Sink::new(tx, dropped);
                let cancel = Cancel::new(cancel_rx);
                tokio::spawn(service_loop(driver, cfg, sink, cancel));
            }
            None => {
                // A kind this build cannot run is a configuration error, not a
                // missing service: it is listed, failed, and says why. Leaving
                // it absent is how a typo in `kind` becomes an empty grid with
                // no explanation.
                svc.state = State::Failed {
                    error: format!("unknown source kind `{}`", cfg.kind),
                };
            }
        }
        self.services.insert(name, svc);
    }

    /// Stop one source, keeping its last rows on screen.
    ///
    /// The halt is recorded only when there was something to stop, so the
    /// return value and the state agree.
    ///
    /// It used to be recorded FIRST, before the service was looked up — and
    /// `sync` skips any name it finds halted. So `:sources stop <typo>`
    /// answered "no data source named `typo`", telling the operator nothing had
    /// happened, while permanently poisoning that name: configure a source
    /// called `typo` later, point a widget at it, and `sync` would decline to
    /// start it forever. The symptom is an empty grid with no error, which is
    /// the failure this module works hardest to avoid, and the cause is a typo
    /// — the most common way to reach anything.
    pub fn stop(&mut self, name: &str) -> bool {
        match self.services.get_mut(name) {
            Some(svc) => {
                svc.stop();
                self.halted.insert(name.to_string(), ());
                true
            }
            None => false,
        }
    }

    /// Stop and start one source. The way out of [`State::Failed`], and what
    /// the config editor's RUN button does.
    ///
    /// Unconditional, which is the point: `sync` restarts a service whose
    /// CONFIG changed and skips one already running the same thing — right for
    /// a diff on every tick, and exactly wrong for a button whose job is to
    /// re-run the query in front of the operator. Pressing it twice runs it
    /// twice.
    pub fn restart(&mut self, name: &str) -> bool {
        let Some(cfg) = self.services.get(name).map(|s| s.cfg.clone()) else {
            return false;
        };
        self.stop(name);
        self.start(cfg);
        true
    }

    /// Fold everything the services have said into their own state. Returns
    /// whether anything changed, so the caller can mark the frame dirty.
    ///
    /// Never awaits: this runs on the render tick.
    pub fn drain(&mut self) -> bool {
        let mut changed = false;
        for svc in self.services.values_mut() {
            // Bounded per call as well as per channel: a source that produces
            // faster than the UI redraws must not let one service's backlog
            // starve the frame.
            for _ in 0..SINK_CAPACITY {
                let Ok(ev) = svc.rx.try_recv() else { break };
                changed = true;
                apply(svc, ev);
            }
            // Lag is observed here rather than reported by the driver: the
            // driver knows it dropped a batch, but only the supervisor knows
            // whether that is still true after a drain.
            //
            // Keyed on FRESH drops, not on the running total. A one-off burst
            // used to pin a service at `lagging` for the life of the
            // connection: the total never fell, and `apply` refused to restore
            // `Running` while lagging, so a feed that dropped five batches at
            // connect and then ran cleanly for eight hours still read `lagging`
            // — the state word lying in the other direction.
            let dropped = svc.dropped();
            let fresh = dropped > svc.dropped_seen;
            svc.dropped_seen = dropped;
            match (&svc.state, fresh) {
                (State::Running | State::Starting, true) => {
                    svc.state = State::Lagging { dropped };
                    changed = true;
                }
                (State::Lagging { .. }, true) => {
                    svc.state = State::Lagging { dropped };
                    changed = true;
                }
                // Caught up: no new losses this drain, so stop saying so.
                (State::Lagging { .. }, false) => {
                    svc.state = State::Running;
                    changed = true;
                }
                _ => {}
            }
        }
        changed
    }
}

/// Apply one event to a service.
fn apply(svc: &mut Service, ev: Event) {
    match ev {
        // Through the constructor, so the rows are reshaped to the new header
        // rather than left describing the old one.
        Event::Columns(cols) => {
            svc.table = super::super::table::Table::new(cols, std::mem::take(&mut svc.table.rows));
        }
        Event::Rows(batch) => {
            let n = batch.rows().len();
            svc.received += n as u64;
            svc.last_row_at = Some(Instant::now());
            match batch {
                // A poll result IS the table: the previous one is stale, and a
                // deleted row would otherwise live forever.
                Batch::Replace(rows) => {
                    svc.table = super::super::table::Table::new(svc.table.columns.clone(), rows);
                }
                // `Table::append`, NOT `Table::new` over the accumulated
                // window: the rows already here are normalized, and re-running
                // the dedup over them re-disambiguates the disambiguation. See
                // the method — it cost 13 MB of key strings and rehashed all of
                // them on the UI thread every frame.
                //
                // `received` was just advanced by `n`, so the count BEFORE this
                // batch is what numbers its first row.
                Batch::Append(rows) => {
                    svc.table.append(rows, WINDOW, svc.received - n as u64);
                }
            }
            // Rows arriving is what "running" means. It also clears a stale
            // `Retrying` — a reconnect that starts delivering has recovered,
            // whatever the last error said.
            if !matches!(svc.state, State::Stopped) {
                svc.state = State::Running;
            }
        }
        Event::Note(Note::Said { severity, text }) => {
            // NOT a state change — see `Note::Said`. Queued for the activity
            // log and bounded, because a driver saying something per poll would
            // otherwise grow without limit whenever the UI is slow to drain.
            svc.said.push_back((severity, text));
            while svc.said.len() > SAID_CAP {
                svc.said.pop_front();
            }
        }
        Event::Note(note) => {
            svc.state = match note {
                Note::Starting => State::Starting,
                Note::Retrying { error, attempt } => State::Retrying { error, attempt },
                Note::Failed { error } => State::Failed { error },
                Note::Ended => State::Stopped,
                // Handled above; matched here so adding a variant is a compile
                // error rather than a silent state reset.
                Note::Said { .. } => return,
            };
        }
    }
}

/// The retry loop around one driver.
///
/// Lives in the spawned task so the supervisor never awaits. A `Config` error
/// skips retries entirely — backing off six times over two minutes to rediscover
/// that a DSN is still misspelled is time the operator spends looking at
/// "retrying" instead of at the actual problem.
async fn service_loop(
    mut driver: Box<dyn super::DataSource>,
    cfg: Config,
    sink: Sink,
    mut cancel: Cancel,
) {
    let mut attempt: u32 = 0;
    loop {
        if cancel.is_cancelled() {
            return;
        }
        // Before the attempt, not when the note lands: see `Sink::reset_dropped`.
        sink.reset_dropped();
        sink.offer_note(Note::Starting);
        match driver.run(sink.clone(), cancel.clone()).await {
            Ok(()) => {
                sink.offer_note(Note::Ended);
                return;
            }
            Err(e) => {
                if cancel.is_cancelled() {
                    // Cancellation often surfaces as a broken read. Reporting it
                    // as a failure would make every shutdown look like a fault.
                    return;
                }
                // An attempt that delivered rows was a WORKING connection. What
                // follows is a fresh failure, not the next step of an old one:
                // a polling driver only returns on error, so without this every
                // blip over the process lifetime accumulated and a source that
                // was up 99.9% of the day retired itself by evening.
                if sink.delivered() > 0 {
                    attempt = 0;
                }
                attempt += 1;
                let fatal = !e.retryable() || attempt >= MAX_ATTEMPTS;
                if fatal {
                    sink.offer_note(Note::Failed {
                        error: e.to_string(),
                    });
                    return;
                }
                let delay = backoff(&cfg.name, attempt);
                sink.offer_note(Note::Retrying {
                    error: e.to_string(),
                    attempt,
                });
                if !cancel.sleep(delay).await {
                    return;
                }
            }
        }
    }
}

/// Exponential backoff with per-source jitter.
///
/// The jitter is derived from the source's NAME, not from a clock or a random
/// number: ten sources that fail together must not retry in lockstep, and the
/// same source must back off the same way every run so a test can assert it.
fn backoff(name: &str, attempt: u32) -> Duration {
    let base = BACKOFF_BASE.saturating_mul(1u32 << attempt.min(16).saturating_sub(1));
    let base = base.min(BACKOFF_CAP);
    // FNV-1a over the name and the attempt: cheap, stable, and spread enough
    // that adjacent names do not land on the same offset.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.as_bytes().iter().chain(&attempt.to_le_bytes()) {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    // Up to ±25%, so the spread grows with the delay instead of being a fixed
    // few milliseconds that vanishes at the cap. Capped AGAIN afterwards:
    // jitter applied to a delay already at the ceiling would push it past.
    let span = base.as_millis() as u64 / 2;
    let jitter = if span == 0 { 0 } else { h % span };
    base.saturating_sub(Duration::from_millis(span / 2))
        .saturating_add(Duration::from_millis(jitter))
        .min(BACKOFF_CAP)
}

impl Sink {
    /// Report a lifecycle transition. Unlike rows, a note must not be dropped
    /// for a full sink — losing "failed" leaves a dead source reading as
    /// healthy, which is the exact failure this module exists to prevent. So it
    /// falls back to a blocking send once the try fails.
    pub(crate) fn offer_note(&self, note: Note) {
        if self.try_note(note.clone()) {
            return;
        }
        // The channel is full of rows the UI has not drained yet. Spawn the
        // wait rather than parking the service loop: the note lands as soon as
        // there is room, and the driver's retry timing is unaffected.
        let tx = self.sender();
        tokio::spawn(async move {
            let _ = tx.send(Event::Note(note)).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::grid::GridCell;
    use crate::console::source::{DataSource, SourceError, SourceInfo};

    fn row(key: &str) -> GridRow {
        GridRow {
            key: key.to_string(),
            cells: vec![GridCell::text(key)],
        }
    }

    fn col(k: &str) -> Column {
        Column {
            key: k.into(),
            title: k.into(),
            align: crate::console::widget::Align::Left,
        }
    }

    /// What one `run` call does. A driver that could only send-and-return
    /// could not be observed in any state but `Stopped`: the clean end
    /// overwrites `Running` and `Lagging` before a test can look.
    #[derive(Clone)]
    enum Step {
        /// Send these, then hold the connection open — the steady state.
        Send(Vec<Batch>),
        /// Send these, then break — a stream that dies mid-flight.
        SendThenFail(Vec<Batch>),
        /// Finish on purpose.
        End,
        /// Fail without sending anything.
        Fail(SourceError),
    }

    /// A driver whose whole behaviour is a script, so a test can say exactly
    /// what the supervisor is supposed to see.
    struct Scripted {
        /// One entry per `run` call.
        runs: Vec<Step>,
        calls: Arc<AtomicU64>,
    }

    #[async_trait::async_trait]
    impl DataSource for Scripted {
        fn describe(&self) -> SourceInfo {
            SourceInfo {
                name: "scripted".into(),
                columns: vec![col("a")],
            }
        }
        async fn run(&mut self, sink: Sink, _cancel: Cancel) -> Result<(), SourceError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) as usize;
            // Past the end of the script, park until cancelled rather than
            // spinning, so a test that over-runs hangs visibly instead of
            // burning a core.
            let step = self.runs.get(n).cloned().unwrap_or(Step::Send(Vec::new()));
            match step {
                Step::Send(batches) => {
                    for b in batches {
                        sink.send(b);
                    }
                    std::future::pending::<()>().await;
                    Ok(())
                }
                Step::SendThenFail(batches) => {
                    for b in batches {
                        sink.send(b);
                    }
                    Err(SourceError::transient("the connection dropped"))
                }
                Step::End => Ok(()),
                Step::Fail(e) => Err(e),
            }
        }
    }

    fn scripted(sup: &mut Supervisor, name: &str, runs: Vec<Step>) {
        install(
            sup,
            name,
            Box::new(Scripted {
                runs,
                calls: Arc::new(AtomicU64::new(0)),
            }),
        );
    }

    /// Wire a test driver into a Service by hand — `Supervisor::start` goes
    /// through `build`, which only knows the real kinds.
    fn install(sup: &mut Supervisor, name: &str, driver: Box<dyn DataSource + Send>) {
        let cfg = Config::new(name, "scripted");
        let (tx, rx) = mpsc::channel(SINK_CAPACITY);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let dropped = Arc::new(AtomicU64::new(0));
        let info = driver.describe();
        sup.services.insert(
            name.to_string(),
            Service {
                said: std::collections::VecDeque::new(),
                started_at: Instant::now(),
                cfg: cfg.clone(),
                state: State::Starting,
                table: crate::console::table::Table::new(info.columns, Vec::new()),
                received: 0,
                dropped: Arc::clone(&dropped),
                dropped_seen: 0,
                last_row_at: None,
                rx,
                cancel: cancel_tx,
            },
        );
        tokio::spawn(service_loop(
            driver,
            cfg,
            Sink::new(tx, dropped),
            Cancel::new(cancel_rx),
        ));
    }

    /// A driver that only ever POLLS for cancellation — the shape the trait
    /// docs invite for a loop condition — and records that it saw one.
    struct Poller {
        started: Arc<std::sync::atomic::AtomicBool>,
        stopped: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait::async_trait]
    impl DataSource for Poller {
        fn describe(&self) -> SourceInfo {
            SourceInfo {
                name: "poller".into(),
                columns: vec![col("a")],
            }
        }
        async fn run(&mut self, _sink: Sink, cancel: Cancel) -> Result<(), SourceError> {
            self.started
                .store(true, std::sync::atomic::Ordering::SeqCst);
            loop {
                if cancel.is_cancelled() {
                    self.stopped
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
    }

    /// Starting over a live name stops the driver being replaced.
    ///
    /// Regression: `start` overwrote the `Service` — and with it the only
    /// cancel sender — without ever signalling it. A driver polling
    /// `is_cancelled` saw `false` forever and went on holding its socket, with
    /// nowhere to send its rows: an operator editing a source's SQL twice left
    /// the first query running until the process exited.
    /// Stopping a name that is not running must not poison it.
    ///
    /// The halt used to be recorded BEFORE the service was looked up, and
    /// `sync` skips any halted name — so `:sources stop <typo>` reported "no
    /// data source named ..." while permanently preventing a source of that
    /// name from ever starting. Configure it later, point a widget at it, and
    /// the grid stays empty with nothing to explain why.
    #[tokio::test]
    async fn stopping_a_source_that_is_not_running_does_not_poison_the_name() {
        let mut sup = Supervisor::new();
        assert!(!sup.stop("ghost"), "there was nothing to stop");

        // A source of that name is configured later and something wants it.
        // `sync` must start it — a kind this build cannot construct still
        // creates a service that says so, which is how we can tell it was not
        // skipped outright.
        sup.sync(&[Config::new("ghost", "nonesuch")]);
        assert!(
            sup.get("ghost").is_some(),
            "the name was still refused a service"
        );

        // And a REAL stop still halts, so `sync` does not undo an operator's
        // deliberate stop on the next tick.
        scripted(&mut sup, "feed", vec![Step::Send(Vec::new())]);
        assert!(sup.stop("feed"), "there was something to stop");
        sup.sync(&[Config::new("feed", "scripted")]);
        assert!(
            matches!(sup.get("feed").map(Service::state), Some(State::Stopped)),
            "a deliberate stop survives the next sync: {:?}",
            sup.get("feed").map(Service::state)
        );
    }

    #[tokio::test]
    async fn starting_over_a_live_name_stops_the_driver_it_replaces() {
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut sup = Supervisor::new();
        install(
            &mut sup,
            "s",
            Box::new(Poller {
                started: Arc::clone(&started),
                stopped: Arc::clone(&stopped),
            }),
        );
        // It has to be RUNNING first, or the service loop's own pre-run check
        // would stop it and the test would pass without the driver ever having
        // been told anything.
        for _ in 0..200 {
            if started.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(started.load(std::sync::atomic::Ordering::SeqCst), "it ran");

        // Replace it. `scripted` is not a kind `build` knows, so nothing new is
        // spawned and the test is only about what happened to the old one.
        sup.start(Config::new("s", "scripted"));
        for _ in 0..200 {
            if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the replaced driver never saw its cancellation");
    }

    /// Drain until `pred` holds, or give up. Avoids sleeping a fixed amount and
    /// hoping — the tasks are real.
    async fn drain_until(sup: &mut Supervisor, name: &str, pred: impl Fn(&Service) -> bool) {
        for _ in 0..200 {
            sup.drain();
            if sup.get(name).is_some_and(&pred) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let got = sup.get(name).map(|s| s.state().clone());
        panic!("condition never held; state was {got:?}");
    }

    #[tokio::test]
    async fn rows_arrive_and_the_service_reads_running() {
        let mut sup = Supervisor::new();
        scripted(
            &mut sup,
            "s",
            vec![Step::Send(vec![Batch::Replace(vec![row("a"), row("b")])])],
        );
        drain_until(&mut sup, "s", |s| s.rows().len() == 2).await;
        let svc = sup.get("s").expect("running");
        assert_eq!(svc.received(), 2);
        assert!(svc.quiet_for().is_some());
        assert_eq!(svc.columns().len(), 1, "describe() seeded the header");
    }

    #[tokio::test]
    async fn a_poll_result_replaces_and_a_stream_appends() {
        let mut sup = Supervisor::new();
        scripted(
            &mut sup,
            "s",
            vec![Step::Send(vec![
                Batch::Replace(vec![row("a"), row("b")]),
                Batch::Append(vec![row("c")]),
                // A second poll: the earlier rows are stale and must go, or a
                // deleted record would stay on screen forever.
                Batch::Replace(vec![row("z")]),
            ])],
        );
        drain_until(&mut sup, "s", |s| {
            s.rows().len() == 1 && s.rows()[0].key == "z"
        })
        .await;
        assert_eq!(sup.get("s").expect("svc").received(), 4);
    }

    #[tokio::test]
    async fn an_ended_stream_stops_rather_than_restarting() {
        let mut sup = Supervisor::new();
        scripted(&mut sup, "s", vec![Step::End]);
        drain_until(&mut sup, "s", |s| *s.state() == State::Stopped).await;
    }

    #[tokio::test]
    async fn a_transient_failure_retries_and_a_recovery_clears_the_error() {
        let mut sup = Supervisor::new();
        scripted(
            &mut sup,
            "s",
            vec![
                Step::Fail(SourceError::transient("connection reset")),
                Step::Send(vec![Batch::Replace(vec![row("back")])]),
            ],
        );
        drain_until(&mut sup, "s", |s| {
            matches!(s.state(), State::Retrying { .. })
        })
        .await;
        assert_eq!(
            sup.get("s").expect("svc").state().error(),
            Some("connection reset"),
            "the operator is told what broke, not just that something did"
        );
        // The retry succeeds: state must not stay `Retrying` while rows arrive.
        drain_until(&mut sup, "s", |s| s.rows().len() == 1).await;
        assert_eq!(*sup.get("s").expect("svc").state(), State::Running);
    }

    /// A source that RECOVERS starts its retry budget over.
    ///
    /// The count is of CONSECUTIVE failures. Counted over the process lifetime,
    /// an `http` source against a service redeployed once an hour incremented
    /// on every deploy, streamed perfectly in between, and retired itself
    /// permanently on the sixth — after being up 99.9% of the day.
    #[tokio::test(start_paused = true)]
    async fn a_recovery_resets_the_retry_budget() {
        let mut sup = Supervisor::new();
        // Alternate: fail, work, fail, work, … far more times than
        // MAX_ATTEMPTS. None of the failures is consecutive, so none is fatal.
        let mut runs = Vec::new();
        for _ in 0..(MAX_ATTEMPTS * 2 + 4) {
            runs.push(Step::SendThenFail(vec![Batch::Replace(vec![row("a")])]));
        }
        scripted(&mut sup, "s", runs);
        for _ in 0..20_000 {
            sup.drain();
            if matches!(sup.get("s").map(Service::state), Some(State::Failed { .. })) {
                panic!("a source that keeps recovering was retired");
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// A one-off burst must not pin the service at `lagging` forever.
    #[tokio::test]
    async fn lag_clears_once_the_service_catches_up() {
        let mut sup = Supervisor::new();
        let batches: Vec<Batch> = (0..SINK_CAPACITY + 10)
            .map(|i| Batch::Append(vec![row(&i.to_string())]))
            .collect();
        scripted(&mut sup, "s", vec![Step::Send(batches)]);
        drain_until(&mut sup, "s", |s| {
            matches!(s.state(), State::Lagging { .. })
        })
        .await;
        // The driver has stopped producing; nothing new is being lost. The
        // total never falls, so a state keyed on the total would say `lagging`
        // for the life of the connection.
        drain_until(&mut sup, "s", |s| *s.state() == State::Running).await;
        assert!(
            sup.get("s").expect("svc").dropped() > 0,
            "the loss is still COUNTED, it just is not the current state"
        );
    }

    #[tokio::test]
    async fn a_config_error_fails_immediately_instead_of_retrying() {
        let mut sup = Supervisor::new();
        scripted(
            &mut sup,
            "s",
            vec![Step::Fail(SourceError::config("QUANT_X is not set"))],
        );
        drain_until(&mut sup, "s", |s| matches!(s.state(), State::Failed { .. })).await;
        assert_eq!(
            sup.get("s").expect("svc").state().error(),
            Some("QUANT_X is not set")
        );
    }

    /// Paused time: the backoff between six attempts is about fifteen seconds
    /// of real waiting, which a test suite should not spend. Tokio advances the
    /// clock whenever every task is idle, so the sleeps below cost nothing and
    /// the retry schedule is still exercised in full.
    #[tokio::test(start_paused = true)]
    async fn retries_are_exhausted_into_failed() {
        let mut sup = Supervisor::new();
        let runs = (0..MAX_ATTEMPTS + 2)
            .map(|_| Step::Fail(SourceError::transient("down")))
            .collect();
        scripted(&mut sup, "s", runs);
        // Each iteration advances virtual time by its own 5ms sleep — the
        // runtime jumps to the EARLIEST deadline, which is this loop's, not the
        // backoff's. Eight attempts span ~62s of schedule, so the budget has to
        // cover it: 20000 × 5ms = 100s virtual, and none of it is real.
        for _ in 0..20_000 {
            sup.drain();
            if matches!(sup.get("s").map(Service::state), Some(State::Failed { .. })) {
                assert_eq!(
                    sup.get("s").expect("svc").state().error(),
                    Some("down"),
                    "the last error is kept, not replaced by a generic one"
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("never gave up: {:?}", sup.get("s").map(Service::state));
    }

    #[tokio::test]
    async fn an_unknown_kind_is_a_listed_failure_not_a_missing_service() {
        let mut sup = Supervisor::new();
        sup.start(Config::new("typo", "sqlight"));
        let svc = sup.get("typo").expect("listed anyway");
        assert!(
            svc.state().error().is_some_and(|e| e.contains("sqlight")),
            "the error names the kind that was not understood: {:?}",
            svc.state()
        );
    }

    #[tokio::test]
    async fn sync_starts_what_is_wanted_and_stops_what_is_not() {
        let mut sup = Supervisor::new();
        sup.sync(&[Config::new("a", "http"), Config::new("b", "http")]);
        assert!(sup.is_running("a") && sup.is_running("b"));
        // Idempotent: a second sync with the same set must not restart anything.
        let started = sup.get("a").expect("a").started_at;
        sup.sync(&[Config::new("a", "http"), Config::new("b", "http")]);
        assert_eq!(sup.get("a").expect("a").started_at, started);
        // Dropping `b` from the wanted set stops it, with no `stop` call written
        // at the call site.
        sup.sync(&[Config::new("a", "http")]);
        assert!(sup.is_running("a") && !sup.is_running("b"));
    }

    /// Two panes asking for the SAME source with DIFFERENT settings must not
    /// make the supervisor restart it on every tick.
    ///
    /// Regression: `services` is keyed by name but `wanted` was not, so the
    /// running service mismatched the first config (→ start) and then the
    /// second (→ start again), every tick. At the console's 200 ms poll that is
    /// five to ten spawns and cancels a second, forever — and because `start`
    /// rebuilds the service with empty rows, BOTH panes showed a permanently
    /// blank grid.
    #[tokio::test]
    async fn two_configs_for_one_name_do_not_restart_each_other_forever() {
        let mut sup = Supervisor::new();
        let mut a = Config::new("feed", "scripted");
        a.query = "SELECT 1".into();
        let mut b = Config::new("feed", "scripted");
        b.query = "SELECT 2".into();

        let conflicts = sup.sync(&[a.clone(), b.clone()]);
        assert_eq!(conflicts, vec!["feed".to_string()], "and it says so");
        assert_eq!(sup.services().count(), 1, "one name, one service");
        let running = sup
            .services()
            .next()
            .map(|(_, s)| s.cfg.clone())
            .expect("a service");
        assert_eq!(running, a, "the FIRST config wins, deterministically");

        // The point: further identical ticks start nothing. `started_at` is the
        // witness — `start` builds a whole new Service, so a restart moves it.
        let born = sup.services().next().map(|(_, s)| s.started_at).expect("one");
        for _ in 0..5 {
            let again = sup.sync(&[a.clone(), b.clone()]);
            assert_eq!(again, vec!["feed".to_string()], "still reported");
        }
        let now = sup.services().next().map(|(_, s)| s.started_at).expect("one");
        assert_eq!(born, now, "the service was never torn down and rebuilt");

        // The SAME config twice is not a conflict — two panes reading a source
        // identically is the normal case.
        assert!(
            sup.sync(&[a.clone(), a.clone()]).is_empty(),
            "identical duplicates are fine"
        );
    }

    /// A service's rows hold `Table`'s invariants AT REST, including across a
    /// header change.
    ///
    /// Held as separate `columns` and `rows`, an `Event::Columns` replaced the
    /// header while the rows still had the old shape — so between that event and
    /// the next batch the pair described nothing, and a rule on a later column
    /// read a cell that was not there. The consumer papered over it by rebuilding
    /// a `Table` from clones on every frame.
    #[tokio::test]
    async fn a_service_holds_its_table_shape_through_a_header_change() {
        let mut sup = Supervisor::new();
        let cfg = Config::new("s", "scripted");
        sup.start(cfg);
        let svc = sup.services.get_mut("s").expect("started");

        // Two columns, two rows.
        apply(svc, Event::Columns(vec![col("a"), col("b")]));
        apply(
            svc,
            Event::Rows(Batch::Replace(vec![
                GridRow { key: "1".into(), cells: vec![GridCell::text("x"), GridCell::text("y")] },
                GridRow { key: "2".into(), cells: vec![GridCell::text("p"), GridCell::text("q")] },
            ])),
        );
        assert!(svc.rows().iter().all(|r| r.cells.len() == 2));

        // The header GROWS. Every row is reshaped to it immediately — not on the
        // next batch, and not by the consumer.
        apply(svc, Event::Columns(vec![col("a"), col("b"), col("c")]));
        assert_eq!(svc.columns().len(), 3);
        assert!(
            svc.rows().iter().all(|r| r.cells.len() == 3),
            "rows follow the header at rest: {:?}",
            svc.rows()
        );

        // And it SHRINKS.
        apply(svc, Event::Columns(vec![col("a")]));
        assert!(
            svc.rows().iter().all(|r| r.cells.len() == 1),
            "and back: {:?}",
            svc.rows()
        );

        // Duplicate keys are still made unique — the other invariant, on the
        // append path.
        apply(
            svc,
            Event::Rows(Batch::Append(vec![GridRow {
                key: "1".into(),
                cells: vec![GridCell::text("dup")],
            }])),
        );
        assert!(
            !svc.table().has_duplicate_keys(),
            "two rows the grid cannot tell apart: {:?}",
            svc.rows()
        );
    }

    /// Editing a source's query restarts it. Keyed on the name alone, the
    /// driver kept running the old SQL while the new one sat on screen.
    #[tokio::test]
    async fn sync_restarts_a_service_whose_config_changed() {
        let mut sup = Supervisor::new();
        let mut a = Config::new("feed", "http");
        a.query = "SELECT 1".into();
        sup.sync(std::slice::from_ref(&a));
        let first = sup.get("feed").expect("started").started_at;

        // Same config: no churn.
        sup.sync(std::slice::from_ref(&a));
        assert_eq!(sup.get("feed").expect("feed").started_at, first);

        // New query: the running driver is replaced.
        let mut b = a.clone();
        b.query = "SELECT 2".into();
        sup.sync(std::slice::from_ref(&b));
        assert_eq!(sup.get("feed").expect("feed").config().query, "SELECT 2");
        assert_ne!(
            sup.get("feed").expect("feed").started_at,
            first,
            "it restarted rather than keeping the old query"
        );
    }

    #[tokio::test]
    async fn sync_does_not_resurrect_what_the_operator_stopped() {
        let mut sup = Supervisor::new();
        let wanted = [Config::new("a", "http")];
        sup.sync(&wanted);
        assert!(sup.stop("a"));
        assert_eq!(*sup.get("a").expect("still listed").state(), State::Stopped);
        sup.sync(&wanted);
        assert_eq!(
            *sup.get("a").expect("still listed").state(),
            State::Stopped,
            "a tick must not undo `:sources stop`"
        );
        // But an explicit restart does, and clears the halt.
        assert!(sup.restart("a"));
        assert_ne!(*sup.get("a").expect("restarted").state(), State::Stopped);
    }

    #[tokio::test]
    async fn a_source_dropped_from_the_config_can_be_added_back_after_a_stop() {
        let mut sup = Supervisor::new();
        sup.sync(&[Config::new("a", "http")]);
        sup.stop("a");
        // Removed from the config entirely...
        sup.sync(&[]);
        // ...and put back. The halt must not outlive the service, or the source
        // would be permanently un-startable with nothing on screen to say why.
        sup.sync(&[Config::new("a", "http")]);
        assert!(sup.is_running("a"));
        assert_ne!(*sup.get("a").expect("a").state(), State::Stopped);
    }

    #[tokio::test]
    async fn a_full_sink_shows_as_lagging_with_a_count() {
        let mut sup = Supervisor::new();
        // More batches than the sink holds, delivered before any drain.
        let batches: Vec<Batch> = (0..SINK_CAPACITY + 10)
            .map(|i| Batch::Append(vec![row(&i.to_string())]))
            .collect();
        scripted(&mut sup, "s", vec![Step::Send(batches)]);
        drain_until(&mut sup, "s", |s| {
            matches!(s.state(), State::Lagging { .. })
        })
        .await;
        let dropped = sup.get("s").expect("svc").dropped();
        assert!(dropped > 0, "the loss is counted, not swallowed");
        assert_eq!(
            *sup.get("s").expect("svc").state(),
            State::Lagging { dropped }
        );
    }

    #[tokio::test]
    async fn a_restart_clears_a_stale_lag_count() {
        let mut sup = Supervisor::new();
        let batches: Vec<Batch> = (0..SINK_CAPACITY + 10)
            .map(|i| Batch::Append(vec![row(&i.to_string())]))
            .collect();
        // Lag, then lose the connection, then the retry starts clean.
        scripted(
            &mut sup,
            "s",
            vec![Step::SendThenFail(batches), Step::Send(Vec::new())],
        );
        drain_until(&mut sup, "s", |s| {
            matches!(s.state(), State::Lagging { .. })
        })
        .await;
        // The next attempt's `Starting` must zero the counter, or a recovered
        // source reads as lagging forever.
        drain_until(&mut sup, "s", |s| s.dropped() == 0).await;
    }

    #[tokio::test]
    async fn the_window_bounds_a_stream_left_running() {
        let mut sup = Supervisor::new();
        let mut svc_rows = Vec::new();
        for i in 0..WINDOW + 100 {
            svc_rows.push(row(&i.to_string()));
        }
        scripted(
            &mut sup,
            "s",
            vec![Step::Send(vec![Batch::Append(svc_rows)])],
        );
        drain_until(&mut sup, "s", |s| !s.rows().is_empty()).await;
        let svc = sup.get("s").expect("svc");
        assert_eq!(svc.rows().len(), WINDOW, "a day-long stream is bounded");
        assert_eq!(
            svc.rows()[0].key,
            "100",
            "the OLDEST rows are dropped, not the newest"
        );
        assert_eq!(svc.received(), (WINDOW + 100) as u64, "the count is honest");
    }

    /// A stream whose records all carry the SAME identity value does not grow
    /// its keys without bound.
    ///
    /// Regression: `Batch::Append` rebuilt the table with `Table::new` over the
    /// accumulated window, so `dedupe_keys` ran again over keys it had already
    /// disambiguated and pushed another character onto each. On a ticker feed
    /// where every frame is `{"symbol":"BTC-USD",...}` the newest key reached
    /// about `WINDOW` characters and the window held megabytes of key strings —
    /// all of it rehashed inside `drain()`, on the UI thread, every frame.
    #[tokio::test]
    async fn a_stream_with_one_identity_does_not_grow_its_keys() {
        let mut sup = Supervisor::new();
        // One row per BATCH, the same identity every time — what an sse ticker
        // sends. Separate batches, because it is the per-append rebuild that
        // compounded.
        //
        // The growth only starts once the window is FULL — that is when the
        // drain from the front makes a position repeat, and a repeated position
        // is what sent the old code into its `push('#')` loop. So: one batch that
        // fills the window, then a batch per frame after it. One character per
        // BATCH, and the sink holds `SINK_CAPACITY` of them, so this is the most
        // growth a single test can provoke — which is the point, since the real
        // feed provokes it all day.
        const AFTER: usize = 55;
        let mut frames = vec![Batch::Append(vec![row("BTC-USD"); WINDOW])];
        frames.extend((0..AFTER).map(|_| Batch::Append(vec![row("BTC-USD")])));
        scripted(&mut sup, "s", vec![Step::Send(frames)]);
        drain_until(&mut sup, "s", |s| {
            s.received() >= (WINDOW + AFTER) as u64
        })
        .await;
        let svc = sup.get("s").expect("svc");
        let longest = svc.rows().iter().map(|r| r.key.len()).max().unwrap_or(0);
        assert!(
            longest < 20,
            "a key grew to {longest} characters — the dedup is re-running over \
             keys it already disambiguated"
        );
        // And the invariant they exist for still holds: no two rows share one.
        let mut seen = std::collections::BTreeSet::new();
        assert!(
            svc.rows().iter().all(|r| seen.insert(r.key.clone())),
            "every row is still tellable from every other"
        );
    }

    #[tokio::test]
    async fn stopping_keeps_the_last_rows_on_screen() {
        let mut sup = Supervisor::new();
        scripted(
            &mut sup,
            "s",
            vec![Step::Send(vec![Batch::Replace(vec![row("a")])])],
        );
        drain_until(&mut sup, "s", |s| s.rows().len() == 1).await;
        sup.stop("s");
        let svc = sup.get("s").expect("still listed");
        assert_eq!(*svc.state(), State::Stopped);
        assert_eq!(
            svc.rows().len(),
            1,
            "a stopped source that empties looks like one that never worked"
        );
    }

    #[test]
    fn backoff_grows_stays_under_the_cap_and_is_spread_across_sources() {
        let a1 = backoff("a", 1);
        let a2 = backoff("a", 2);
        assert!(a2 > a1, "it grows: {a1:?} then {a2:?}");
        for attempt in 1..12 {
            let d = backoff("a", attempt);
            assert!(
                d <= BACKOFF_CAP,
                "attempt {attempt} waited {d:?}, past the {BACKOFF_CAP:?} ceiling"
            );
        }
        // Ten sources failing together must not retry in lockstep.
        let names = ["alpha", "beta", "gamma", "delta", "epsilon"];
        let delays: Vec<Duration> = names.iter().map(|n| backoff(n, 4)).collect();
        let distinct: std::collections::BTreeSet<u128> =
            delays.iter().map(|d| d.as_millis()).collect();
        assert!(
            distinct.len() > 1,
            "every source backed off identically: {delays:?}"
        );
        // ...and it is deterministic, so this test means something.
        assert_eq!(backoff("alpha", 4), delays[0]);
    }
}
