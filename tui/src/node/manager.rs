//! The service manager: it runs nodes and streams what they say onto the bus.
//!
//! This is `docs/planning/task-manager.md` build-order steps 1–3 — `Proc`, the
//! JSONL framing, and fan-in — and nothing beyond them. Groups, `After`/`Pipe`
//! edges, stash/enqueue and custom action registration are steps 5–8 and are
//! deliberately absent; `services/*.toml` describes the richer shape they will
//! read, and this module reads the built [`registry`](super::registry) instead.
//!
//! # The one rule that shapes everything here
//!
//! **The manager never blocks the render thread.** It drains and mirrors: a
//! thread per node reads that node's stdout, decodes it, and takes the bus lock
//! for as long as it takes to land one point. The console's loop never waits on
//! a child, never reads a pipe, and never learns that a node is slow.
//!
//! That is why this is threads and not the async runtime. The console has a
//! tokio runtime only to reach the server over HTTP; a feed reader that borrowed
//! it would put process supervision on the same executor as the UI's own work
//! for no gain, and `std::process` is what [`validate`](super::validate) already
//! uses to run exactly these nodes.
//!
//! # What a reader does with a line
//!
//! The rules are [`super::wire`]'s and they are not restated here — the
//! classification lives in [`wire::classify`](super::wire::classify) so that
//! `quantui validate` and this module cannot disagree about what a line means. A
//! node that validates clean and then behaves differently under the manager
//! would make the validator worse than useless.
//!
//! - `schema` — declared on the bus, creating or reshaping the node's topic.
//!   An identical re-send is a no-op, so a node may re-send at any time.
//! - `error` / `log` — recorded as diagnostics against the node.
//! - anything else — a point, typed against the declared schema and landed.
//!
//! # Failure is loud
//!
//! Every way a line can fail to land is COUNTED and reportable: not JSON, a
//! point before any schema, a field that will not coerce, a topic that refused
//! it. A feed that is half-landing must look different from one that is working,
//! and the number that tells "working" from "silently doing nothing" is on
//! [`Status`].

use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::bus::Bus;
use super::registry::{Entry, Kind};
use super::schema::Schema;
use super::wire::{self, Class, Inbox, Line};

/// The most stderr lines kept per node.
///
/// Bounded because this process runs for weeks and a chatty node is not a
/// reason to run out of memory. The oldest go first: the newest diagnostic is
/// the one that explains what is happening now.
pub const LOG_CAP: usize = 200;

/// The first retry delay for a service that died.
const BACKOFF_MIN: Duration = Duration::from_millis(250);

/// The longest a service waits between retries.
///
/// Capped rather than unbounded: a node whose dependency is down for an hour
/// should come back within seconds of it returning, not keep doubling into the
/// next day.
const BACKOFF_MAX: Duration = Duration::from_secs(30);

/// How long a node must stay up before its restart is treated as recovered.
///
/// Without this, a node that dies instantly forever has its backoff reset by
/// every start and retries in a tight loop. Consecutive-failure counting that
/// resets on SUCCESS — not on attempt — is the rule the deleted
/// `console::source::Supervisor` carried, and it is the one that matters.
const SETTLED: Duration = Duration::from_secs(10);

/// What a supervised node is doing.
///
/// A task and a service share this: the difference is what an exit MEANS, which
/// is why [`State::Done`] and [`State::Failed`] are distinct outcomes rather
/// than one "stopped" with a code hanging off it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Spawned, nothing read yet.
    Starting,
    /// Producing.
    Running,
    /// A service that exited and is waiting out its backoff.
    Retrying { attempt: u32 },
    /// A task that finished. For a task this is the RESULT, not a fault.
    Done { code: i32 },
    /// It will not run, and the reason is on [`Status::last`].
    Failed,
    /// Asked to stop, and stopped.
    Stopped,
}

impl State {
    pub fn as_str(&self) -> &'static str {
        match self {
            State::Starting => "starting",
            State::Running => "running",
            State::Retrying { .. } => "retrying",
            State::Done { .. } => "done",
            State::Failed => "failed",
            State::Stopped => "stopped",
        }
    }
}

/// What one node has done since the manager started it.
///
/// The counters are the debugging surface: a node with points climbing is
/// working, one with noise climbing is emitting something the console cannot
/// read, and one with refused climbing is emitting points the bus will not keep.
/// All three look identical on an empty pane, which is why they are counted
/// separately.
#[derive(Debug, Clone)]
pub struct Status {
    pub state: State,
    /// Points that LANDED on the bus.
    pub points: u64,
    /// Lines that were not an envelope at all.
    pub noise: u64,
    /// Lines that were an envelope and still did not land — an undeclared
    /// field, a decimal sent as a number, a point ahead of the schema, a topic
    /// that refused it.
    pub rejected: u64,
    /// How many times a service has been restarted.
    pub restarts: u32,
    /// The most recent thing worth telling the operator.
    pub last: Option<String>,
    /// The node's own stderr, newest last. Bounded by [`LOG_CAP`].
    pub log: VecDeque<String>,
    /// The topic it declared, once it has.
    pub topic: Option<String>,
}

impl Default for Status {
    fn default() -> Status {
        Status {
            state: State::Starting,
            points: 0,
            noise: 0,
            rejected: 0,
            restarts: 0,
            last: None,
            log: VecDeque::new(),
            topic: None,
        }
    }
}

impl Status {
    /// Record a diagnostic, keeping the ring bounded.
    fn say(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        while self.log.len() >= LOG_CAP {
            self.log.pop_front();
        }
        self.log.push_back(msg.clone());
        self.last = Some(msg);
    }
}

/// Where a line to a running node is written.
///
/// The manager parks each live child's stdin here under its node name, and the
/// console writes to it — that is how an action chosen on a row reaches the
/// process that offered it. Shared as a handle rather than reached through the
/// manager because the console owns the manager only inside `run`, while a menu
/// has to deliver from wherever it is.
///
/// A node that is not running is simply absent from the map, so delivering to
/// one FAILS WITH A REASON instead of blocking on a pipe nobody reads.
#[derive(Debug, Clone, Default)]
pub struct Inboxes(
    Arc<Mutex<std::collections::BTreeMap<String, Arc<Mutex<std::process::ChildStdin>>>>>,
);

impl Inboxes {
    pub fn new() -> Inboxes {
        Inboxes::default()
    }

    /// Write one JSONL line to `node`. `Err` says why it did not go.
    ///
    /// FLUSHED per line, for the same reason a node flushes its own output: a
    /// control line sitting in a block buffer is an action that looks taken and
    /// has not been.
    /// THE MAP LOCK IS NEVER HELD ACROSS THE WRITE. A node that does not read
    /// its stdin fills the pipe buffer and the write BLOCKS; holding the map
    /// lock through that stalls every other caller — a supervisor thread
    /// parking a newly spawned node's stdin, another node's action, the
    /// `has` this console asks before it offers one. The handle is taken out
    /// under the map lock, cloned, and written to under its OWN lock, so a
    /// stuck node blocks only itself.
    pub fn send(&self, node: &str, line: &serde_json::Value) -> Result<(), String> {
        let pipe = {
            let g = self
                .0
                .lock()
                .map_err(|_| "the inbox lock is poisoned".to_string())?;
            Arc::clone(
                g.get(node)
                    .ok_or_else(|| format!("`{node}` is not running"))?,
            )
        };
        let mut w = pipe
            .lock()
            .map_err(|_| format!("`{node}`'s pipe is poisoned"))?;
        // A closed pipe means the node died between the menu opening and the
        // action being chosen. Saying so beats a silent no-op.
        writeln!(w, "{line}")
            .and_then(|()| w.flush())
            .map_err(|e| format!("`{node}` did not take it: {e}"))
    }

    /// Is there anywhere to send to?
    pub fn has(&self, node: &str) -> bool {
        self.0.lock().map(|g| g.contains_key(node)).unwrap_or(false)
    }

    fn park(&self, node: &str, w: std::process::ChildStdin) {
        if let Ok(mut g) = self.0.lock() {
            g.insert(node.to_string(), Arc::new(Mutex::new(w)));
        }
    }

    fn clear(&self, node: &str) {
        if let Ok(mut g) = self.0.lock() {
            g.remove(node);
        }
    }
}

/// One supervised node.
struct Running {
    name: String,
    kind: Kind,
    status: Arc<Mutex<Status>>,
    stop: Arc<AtomicBool>,
    /// The live child, so [`Manager::shutdown`] can kill it from the outside.
    ///
    /// Shared rather than owned by the thread: a reader parked on a pipe that
    /// will never close cannot notice a flag, so stopping has to reach the
    /// PROCESS. Killing it closes the pipe, which is what wakes the reader.
    child: Arc<Mutex<Option<std::process::Child>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Runs nodes and streams what they say onto the bus.
pub struct Manager {
    bus: Arc<Mutex<Bus>>,
    inboxes: Inboxes,
    nodes: Vec<Running>,
}

impl Manager {
    /// A manager over `bus`, running nothing yet.
    pub fn new(bus: Arc<Mutex<Bus>>) -> Manager {
        Manager {
            bus,
            inboxes: Inboxes::new(),
            nodes: Vec::new(),
        }
    }

    /// Where to write a line to a running node.
    pub fn inboxes(&self) -> Inboxes {
        self.inboxes.clone()
    }

    /// The bus these nodes publish onto.
    pub fn bus(&self) -> &Arc<Mutex<Bus>> {
        &self.bus
    }

    /// Start every registered node that is enabled.
    ///
    /// Returns what it decided, one line per node, so a caller can put the
    /// answer on the status bar. A node that is registered and DISABLED is not
    /// an error and not reported — that is what disabling it means.
    ///
    /// A node whose file will not parse is reported and skipped. One broken
    /// file must not stop the others: the whole point of a directory of nodes
    /// is that they are independent.
    pub fn start_enabled(&mut self) -> Vec<String> {
        let mut said = Vec::new();
        for (name, entry) in super::registry::all() {
            match entry {
                Ok(e) if e.enabled => match self.start(&name, &e) {
                    Ok(()) => said.push(format!("{name}: started")),
                    Err(why) => said.push(format!("{name}: {why}")),
                },
                Ok(_) => {}
                Err(why) => said.push(format!("{name}: {why}")),
            }
        }
        said
    }

    /// Start one node under its own thread. **`Err` says why it did not.**
    ///
    /// Returns immediately. Everything after this — spawning, reading, decoding,
    /// restarting — happens off the render thread, which is the invariant this
    /// whole module exists to keep.
    ///
    /// ONE PROCESS PER NAME, refused here rather than left to the callers to
    /// remember. [`Inboxes`] is keyed by name, so a second start of the same
    /// node overwrites the first's stdin: two processes publish onto the same
    /// topics — doubling every series — while a chosen row action reaches only
    /// the second, and stopping the node kills one of them. Reachable today
    /// with `quantui --dev` on a machine where a bundled service is also
    /// registered and enabled: `start_enabled` starts it, then the `--dev` list
    /// starts it again.
    pub fn start(&mut self, name: &str, entry: &Entry) -> Result<(), String> {
        if self.nodes.iter().any(|n| n.name == name) {
            return Err(format!("`{name}` is already running"));
        }
        let status = Arc::new(Mutex::new(Status::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let child: Arc<Mutex<Option<std::process::Child>>> = Arc::new(Mutex::new(None));

        let thread = std::thread::Builder::new()
            .name(format!("node:{name}"))
            .spawn({
                let (name, kind) = (name.to_string(), entry.kind);
                let argv = entry.command.clone();
                // The ENTRY, not a snapshot of its config. See `supervise`: the
                // answers are re-read on every spawn, so a setting saved while
                // the node is running reaches its next incarnation.
                let entry = entry.clone();
                let (bus, status, stop, child) = (
                    Arc::clone(&self.bus),
                    Arc::clone(&status),
                    Arc::clone(&stop),
                    Arc::clone(&child),
                );
                let inboxes = self.inboxes.clone();
                move || {
                    supervise(
                        &name, kind, &argv, &entry, &bus, &status, &stop, &child, &inboxes,
                    )
                }
            })
            .ok();

        self.nodes.push(Running {
            name: name.to_string(),
            kind: entry.kind,
            status,
            stop,
            child,
            thread,
        });
        Ok(())
    }

    /// Every node's name, kind and status — what the `tasks` view draws.
    pub fn statuses(&self) -> Vec<(String, Kind, Status)> {
        self.nodes
            .iter()
            .map(|n| {
                let s = n
                    .status
                    .lock()
                    .map(|g| g.clone())
                    // A POISONED status is a reader thread that panicked. Report
                    // it as failed rather than propagating the panic into the
                    // render thread, which would take the console down over one
                    // bad node.
                    .unwrap_or_else(|e| e.into_inner().clone());
                (n.name.clone(), n.kind, s)
            })
            .collect()
    }

    /// Is anything still running?
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Stop every node and wait for its thread.
    ///
    /// **Kill, having said so** — `task-manager.md`'s open question 3. Detaching
    /// services would need re-attachment on start and a way to find them again;
    /// refusing to exit with a node running is the behaviour every operator
    /// hates. Killing is the honest one, and the console says it is doing it.
    pub fn shutdown(&mut self) {
        for n in &self.nodes {
            n.stop.store(true, Ordering::SeqCst);
            // Kill through the SHARED handle. The reader is parked on a pipe
            // that a well-behaved service never closes, so it cannot notice the
            // flag; killing the process closes the pipe, and that is what wakes
            // it.
            if let Ok(mut c) = n.child.lock() {
                if let Some(c) = c.as_mut() {
                    let _ = c.kill();
                }
            }
        }
        for n in &mut self.nodes {
            if let Some(t) = n.thread.take() {
                let _ = t.join();
            }
        }
        self.nodes.clear();
    }
}

impl Drop for Manager {
    /// A console that exits must not leave its feeds running.
    ///
    /// Belt and braces beside [`Manager::shutdown`]: an error path that returns
    /// early, or a panic unwinding through `run`, would otherwise leave a
    /// thousand-instrument generator writing into a pipe nobody reads. It is
    /// idempotent — `shutdown` clears the list.
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// One node's whole life: spawn, read, decide, retry.
///
/// Runs on its own thread and returns when the node is done (a task) or when it
/// has been asked to stop (either kind).
#[allow(clippy::too_many_arguments)]
fn supervise(
    name: &str,
    kind: Kind,
    argv: &[String],
    entry: &Entry,
    bus: &Arc<Mutex<Bus>>,
    status: &Arc<Mutex<Status>>,
    stop: &Arc<AtomicBool>,
    slot: &Arc<Mutex<Option<std::process::Child>>>,
    inboxes: &Inboxes,
) {
    let mut attempt: u32 = 0;

    while !stop.load(Ordering::SeqCst) {
        let started = Instant::now();
        set_state(status, State::Starting);

        // **RE-READ ON EVERY SPAWN.** A snapshot taken at `start` meant a
        // setting saved through the generated form reached the running process
        // (down its stdin) and then vanished the moment that process restarted
        // — the node ran on the console's startup values forever while the form
        // and the database both showed the new ones. A restart is exactly when
        // the stored answers matter most, because it is the path that does not
        // go through the live stdin at all.
        let config = entry.effective_config(name).values.clone();
        let spawned = super::validate::spawn_for(argv, &config);
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                // A node that will not START is not retried forever with a
                // silent failure: it is reported, and for a task it is final.
                with(status, |s| {
                    s.state = State::Failed;
                    s.say(format!("will not start: {e}"));
                });
                if kind == Kind::Task {
                    return;
                }
                attempt = attempt.saturating_add(1);
                if !sleep_cancellable(backoff(attempt), stop) {
                    return;
                }
                continue;
            }
        };

        // stderr FIRST, on its own thread, so a node that writes diagnostics
        // before its schema does not deadlock waiting for a pipe nobody is
        // draining. A full stderr pipe blocks the writer, and a writer blocked
        // in the middle of its startup banner never reaches its first point.
        let errs = child.stderr.take().map(|e| {
            let status = Arc::clone(status);
            std::thread::Builder::new()
                .name(format!("node:{name}:err"))
                .spawn(move || {
                    for line in capped_lines(std::io::BufReader::new(e)) {
                        with(&status, |s| s.say(super::truncate(line.trim_end(), 200)));
                    }
                })
                .ok()
        });

        // Its stdin, kept OPEN and parked under the node's name. The config has
        // already gone down it; what follows are the actions an operator
        // chooses. Closing it here — which is what a validation run does — would
        // make every action a node declares undeliverable.
        if let Some(w) = child.stdin.take() {
            inboxes.park(name, w);
        }
        let out = child.stdout.take();
        // Park the child where `shutdown` can reach it.
        if let Ok(mut g) = slot.lock() {
            *g = Some(child);
        }

        if let Some(out) = out {
            set_state(status, State::Running);
            read_stream(name, out, bus, status, stop);
        }

        // The reader returned: the node closed stdout, or we killed it. Its
        // inbox goes with it — a handle to a dead process would accept an action
        // and drop it.
        inboxes.clear(name);
        let code = slot
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .and_then(|mut c| c.wait().ok())
            .and_then(|st| st.code());
        if let Some(Some(t)) = errs {
            let _ = t.join();
        }

        if stop.load(Ordering::SeqCst) {
            set_state(status, State::Stopped);
            return;
        }

        match kind {
            // A task EXITING is the result. Nothing to retry.
            Kind::Task => {
                let code = code.unwrap_or(0);
                with(status, |s| {
                    s.state = State::Done { code };
                    if code != 0 {
                        s.say(format!("exited {code}"));
                    }
                });
                return;
            }
            // A service exiting is a FAULT. Retry, with backoff.
            Kind::Service => {
                // Consecutive failures reset on SUCCESS, not on attempt: a node
                // that stayed up and then died is on its first failure again,
                // and should come back in 250ms rather than the 30s its last
                // bad patch had earned.
                if started.elapsed() >= SETTLED {
                    attempt = 0;
                }
                attempt = attempt.saturating_add(1);
                let wait = backoff(attempt);
                with(status, |s| {
                    s.state = State::Retrying { attempt };
                    s.restarts = s.restarts.saturating_add(1);
                    s.say(match code {
                        Some(c) => format!("exited {c} — retrying in {:?}", wait),
                        None => format!("stopped — retrying in {:?}", wait),
                    });
                });
                if !sleep_cancellable(wait, stop) {
                    set_state(status, State::Stopped);
                    return;
                }
            }
        }
    }
    set_state(status, State::Stopped);
}

/// Read one incarnation's stdout to EOF, landing what it says on the bus.
///
/// The decode rules are [`wire::classify`]'s, so this and `quantui validate`
/// cannot drift about what a line means.
/// The longest line a node may send, in bytes.
///
/// A line is one JSONL envelope — a manifest or a point — and a megabyte is far
/// past anything either needs. [`BufRead::lines`] has no cap at all: a node
/// that writes without ever sending a newline (a binary file opened by mistake,
/// a `yes`-style loop, a wedged serialiser) grows one `String` until the
/// console is killed by the OOM reaper, which the operator sees as a terminal
/// that froze and then vanished.
const MAX_LINE: usize = 1 << 20;

/// [`BufRead::lines`] WITH A CAP, and without dying on invalid UTF-8.
///
/// An over-long line is truncated at [`MAX_LINE`] and the rest discarded up to
/// the next newline, so the stream RESYNCHRONISES on the following line instead
/// of the reader giving up on the node. The truncated line is still handed on:
/// it will fail to parse, be counted as noise, and say so on the node's status,
/// which is a better answer than silence.
///
/// Invalid UTF-8 is replaced rather than fatal. `lines()` yields `Err` for it,
/// and the caller's `let Ok(line) = line else { return }` made one stray byte
/// end the reader for the life of that incarnation with nothing said.
fn capped_lines(mut r: impl std::io::BufRead) -> impl Iterator<Item = String> {
    std::iter::from_fn(move || {
        let mut out: Vec<u8> = Vec::new();
        let mut over = false;
        loop {
            let (used, done) = {
                let available = match r.fill_buf() {
                    Ok(b) => b,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return None,
                };
                if available.is_empty() {
                    // EOF. A last line without a newline is still a line.
                    if out.is_empty() {
                        return None;
                    }
                    break;
                }
                match available.iter().position(|&b| b == b'\n') {
                    Some(i) => {
                        if !over {
                            out.extend_from_slice(&available[..i]);
                        }
                        (i + 1, true)
                    }
                    None => {
                        if !over {
                            out.extend_from_slice(available);
                        }
                        (available.len(), false)
                    }
                }
            };
            r.consume(used);
            if out.len() > MAX_LINE {
                out.truncate(MAX_LINE);
                over = true;
            }
            if done {
                break;
            }
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    })
}

fn read_stream(
    node: &str,
    out: std::process::ChildStdout,
    bus: &Arc<Mutex<Bus>>,
    status: &Arc<Mutex<Status>>,
    stop: &Arc<AtomicBool>,
) {
    let mut inbox = Inbox::default();
    // The manifest this incarnation declared. Held here rather than read back
    // off the bus because a point must be typed against what THIS node said,
    // and the topic could have been reshaped by a re-send between two lines.
    let mut declared: Option<Schema> = None;

    for line in capped_lines(std::io::BufReader::new(out)) {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let env = match inbox.read(&line) {
            Line::Event(e) => e,
            // A blank line is not noise; every stream has them.
            Line::Noise(t) if t.trim().is_empty() => continue,
            Line::Noise(t) => {
                // NOT fatal, by the rule in `task-manager.md`: a script that
                // prints a banner on start should not take down a pipeline. It
                // is counted, because a silently-discarded majority is how "it
                // works" and "it does nothing" come to look the same.
                with(status, |s| {
                    s.noise = s.noise.saturating_add(1);
                    // Only the FIRST few are said. A node whose every line is
                    // noise would otherwise push everything else out of a
                    // bounded ring and leave the operator no way to see the one
                    // diagnostic that explains it.
                    if s.noise <= 3 {
                        s.say(format!(
                            "not an envelope: {}",
                            super::truncate(t.trim(), 80)
                        ));
                    }
                });
                continue;
            }
        };

        match wire::classify(&env.event) {
            Class::Schema => match serde_json::from_value::<Schema>(env.data) {
                Ok(sc) => {
                    let problems = sc.problems();
                    if !problems.is_empty() {
                        with(status, |s| {
                            s.rejected = s.rejected.saturating_add(1);
                            s.say(format!("schema: {}", problems.join("; ")));
                        });
                        continue;
                    }
                    let topic = format!("{node}.{}", sc.measurement);
                    let landed = bus
                        .lock()
                        .map(|mut b| b.declare(node, sc.clone()).map(|_| ()))
                        .unwrap_or(Ok(()));
                    match landed {
                        Ok(()) => {
                            declared = Some(sc);
                            with(status, |s| {
                                if s.topic.as_deref() != Some(topic.as_str()) {
                                    s.say(format!("declared {topic}"));
                                }
                                s.topic = Some(topic);
                            });
                        }
                        Err(why) => with(status, |s| {
                            s.rejected = s.rejected.saturating_add(1);
                            s.say(format!("schema refused: {why}"));
                        }),
                    }
                }
                Err(e) => with(status, |s| {
                    s.rejected = s.rejected.saturating_add(1);
                    s.say(format!("schema does not parse: {e}"));
                }),
            },

            Class::Error => {
                let what = serde_json::from_value::<wire::WireError>(env.data)
                    .map(|w| format!("{} ({})", w.message, w.code))
                    .unwrap_or_else(|e| format!("malformed error line: {e}"));
                with(status, |s| {
                    s.rejected = s.rejected.saturating_add(1);
                    s.say(what);
                });
            }

            Class::Log => {
                if let Some(t) = env.data.as_str() {
                    with(status, |s| s.say(super::truncate(t, 200)));
                }
            }

            Class::Point => {
                let Some(sc) = &declared else {
                    with(status, |s| {
                        s.rejected = s.rejected.saturating_add(1);
                        if s.rejected <= 3 {
                            s.say(format!(
                                "`{}` arrived before any schema — the first line \
                                 must declare the shape, or nothing can be typed",
                                env.event
                            ));
                        }
                    });
                    continue;
                };
                match sc.decode_point(&env.data) {
                    Ok(p) => {
                        // The lock is taken for exactly one landing. Publishing
                        // is O(1) in readers — there are no subscriber queues —
                        // so this cannot block on anything that draws.
                        let landed = bus.lock().map(|mut b| b.publish(node, p)).unwrap_or(Ok(()));
                        with(status, |s| match landed {
                            Ok(()) => s.points = s.points.saturating_add(1),
                            // A point that landed and was not KEPT is reported.
                            Err(why) => {
                                s.rejected = s.rejected.saturating_add(1);
                                if s.rejected <= 3 {
                                    s.say(format!("refused: {why}"));
                                }
                            }
                        });
                    }
                    Err(e) => with(status, |s| {
                        s.rejected = s.rejected.saturating_add(1);
                        if s.rejected <= 3 {
                            s.say(e.to_string());
                        }
                    }),
                }
            }
        }
    }
}

/// Exponential backoff, capped.
fn backoff(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(16);
    BACKOFF_MIN.saturating_mul(1u32 << shift).min(BACKOFF_MAX)
}

/// Sleep, waking early if asked to stop. `false` means "stop was asked".
///
/// In SLICES rather than one long park: a console quitting during a 30-second
/// backoff would otherwise wait out the whole of it before its thread joined,
/// which reads as a hang on exit.
fn sleep_cancellable(total: Duration, stop: &Arc<AtomicBool>) -> bool {
    const SLICE: Duration = Duration::from_millis(50);
    let mut left = total;
    while !left.is_zero() {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        let n = left.min(SLICE);
        std::thread::sleep(n);
        left -= n;
    }
    !stop.load(Ordering::SeqCst)
}

/// Edit a status, surviving a poisoned lock.
///
/// A panic in one reader thread must not take the console with it: the lock is
/// recovered and the edit applied. The alternative — propagating — turns one
/// misbehaving node into a dead console, which is the opposite of what a
/// supervisor is for.
fn with(status: &Arc<Mutex<Status>>, f: impl FnOnce(&mut Status)) {
    match status.lock() {
        Ok(mut g) => f(&mut g),
        Err(e) => f(&mut e.into_inner()),
    }
}

fn set_state(status: &Arc<Mutex<Status>>, state: State) {
    with(status, |s| s.state = state);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config directory that lives for the whole test PROCESS.
    ///
    /// `set_config_dir` is process-wide and takes the first answer, and a
    /// `TempDir` deletes itself on drop — so the first test to claim it left
    /// every later one pointing at a directory that no longer existed. Passing
    /// alone and failing in the suite is exactly that shape.
    fn shared_test_config_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("quantui-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let _ = crate::client::paths::set_config_dir(dir);
        crate::client::paths::config_dir()
    }

    /// A node, as a shell one-liner. `task-manager.md` step 1 says the process
    /// half is tested with `sh -c`, and it is right: it needs no fixture file,
    /// no interpreter to be installed, and it can be made to fail on purpose.
    fn sh(script: &str, kind: Kind) -> Entry {
        Entry {
            kind,
            command: vec!["sh".into(), "-c".into(), script.into()],
            enabled: true,
            params: toml::Table::new(),
        }
    }

    /// **A LINE IS BOUNDED, and the stream resynchronises after a long one.**
    ///
    /// `BufRead::lines` has no cap: a node writing without ever sending a
    /// newline grows one `String` until the console is OOM-killed. And invalid
    /// UTF-8 used to END the reader — `lines()` yields `Err` and the loop
    /// returned — so one stray byte silenced a node for the life of that
    /// incarnation with nothing said.
    #[test]
    fn a_line_is_capped_and_the_next_one_still_arrives() {
        let mut huge = vec![b'x'; MAX_LINE * 2];
        huge.push(b'\n');
        huge.extend_from_slice(b"after\n");
        huge.extend_from_slice(&[0xff, 0xfe]);
        huge.extend_from_slice(b" bad utf8\n");
        let lines: Vec<String> = capped_lines(std::io::Cursor::new(huge)).collect();
        assert_eq!(lines.len(), 3, "three lines: {:?}", lines.len());
        assert_eq!(lines[0].len(), MAX_LINE, "the long one is cut at the cap");
        assert_eq!(
            lines[1], "after",
            "and the reader RESYNCHRONISED on the next newline"
        );
        assert!(
            lines[2].ends_with(" bad utf8"),
            "invalid utf8 is replaced, not fatal: {:?}",
            lines[2]
        );
        // A last line with no newline is still a line.
        let tail: Vec<String> = capped_lines(std::io::Cursor::new(b"one\ntwo".to_vec())).collect();
        assert_eq!(tail, vec!["one".to_string(), "two".to_string()]);
    }

    /// **ONE PROCESS PER NAME.** A second start is refused, not aliased.
    ///
    /// `Inboxes` is keyed by name: started twice, the second process's stdin
    /// overwrote the first's, so a chosen row action reached one process while
    /// the other kept publishing the same series onto the bus and `stop` killed
    /// only one of them. Reachable with `quantui --dev` on a machine where a
    /// bundled service is also registered and enabled.
    #[test]
    fn a_node_already_running_is_not_started_a_second_time() {
        let mut m = manager();
        let e = sh("while true; do sleep 1; done", Kind::Service);
        assert!(m.start("s", &e).is_ok(), "the first start");
        let again = m.start("s", &e);
        assert!(
            again.as_ref().is_err_and(|why| why.contains("already")),
            "the second start was allowed: {again:?}"
        );
        assert_eq!(m.statuses().len(), 1, "one supervised node, not two");
        // Wait for the child to EXIST before stopping: stopping reaches the
        // PROCESS, and a thread still between spawns has none to kill.
        assert!(
            eventually(|| m
                .statuses()
                .first()
                .is_some_and(|(.., s)| s.state == State::Running)),
            "never started"
        );
        m.shutdown();
    }

    /// Wait for `f`, or give up. Returns whether it came true.
    ///
    /// Polled rather than slept-then-asserted: a fixed sleep is either flaky on
    /// a loaded machine or slow on every run, and this suite runs on both.
    fn eventually(mut f: impl FnMut() -> bool) -> bool {
        for _ in 0..600 {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn manager() -> Manager {
        Manager::new(Arc::new(Mutex::new(Bus::new())))
    }

    const SCHEMA_LINE: &str = r#"{"event":"schema","data":{"measurement":"m","tags":[{"id":"k"}],"fields":[{"id":"v","type":"integer"}]}}"#;

    /// **A node's points reach the bus.**
    ///
    /// The whole point of the module: a process writes envelopes on stdout and
    /// a pane can read them off the bus without knowing a process exists.
    #[test]
    fn what_a_node_writes_lands_on_the_bus() {
        let mut m = manager();
        let bus = Arc::clone(m.bus());
        let _ = m.start(
            "t",
            &sh(
                &format!(
                    "echo '{SCHEMA_LINE}'; \
                     echo '{{\"event\":\"tick\",\"data\":{{\"tags\":{{\"k\":\"a\"}},\"fields\":{{\"v\":1}},\"time\":1}}}}'; \
                     echo '{{\"event\":\"tick\",\"data\":{{\"tags\":{{\"k\":\"b\"}},\"fields\":{{\"v\":2}},\"time\":2}}}}'"
                ),
                Kind::Task,
            ),
        );

        assert!(
            eventually(|| bus
                .lock()
                .map(|b| b.topic("t.m").is_some_and(|t| t.series_len() == 2))
                .unwrap_or(false)),
            "two series never arrived: {:?}",
            m.statuses()
        );
        let (.., s) = m.statuses().into_iter().next().expect("one node");
        assert_eq!(s.points, 2, "both points counted");
        assert_eq!(s.rejected, 0, "and nothing was refused");
        assert_eq!(s.topic.as_deref(), Some("t.m"));
    }

    /// **A line that is not an envelope is counted, and the node keeps running.**
    ///
    /// The rule a script that prints a startup banner depends on. The COUNT is
    /// the half that matters: without it, a node emitting nothing but noise and
    /// a node working perfectly both show an empty pane.
    #[test]
    fn noise_is_counted_and_never_fatal() {
        let mut m = manager();
        let bus = Arc::clone(m.bus());
        let _ = m.start(
            "t",
            &sh(
                &format!(
                    "echo 'starting up, please wait'; \
                     echo '{SCHEMA_LINE}'; \
                     echo '{{\"event\":\"tick\",\"data\":{{\"tags\":{{\"k\":\"a\"}},\"fields\":{{\"v\":1}},\"time\":1}}}}'"
                ),
                Kind::Task,
            ),
        );

        assert!(
            eventually(|| bus
                .lock()
                .map(|b| b.topic("t.m").is_some_and(|t| t.series_len() == 1))
                .unwrap_or(false)),
            "the banner stopped the point behind it: {:?}",
            m.statuses()
        );
        let (.., s) = m.statuses().into_iter().next().expect("one node");
        assert_eq!(s.noise, 1, "the banner was counted");
        assert_eq!(s.points, 1, "and the real line still landed");
    }

    /// **A point ahead of the schema is refused and SAYS so.**
    ///
    /// This is the single most likely way a node author gets it wrong, and an
    /// empty pane is the least useful way to find out.
    #[test]
    fn a_point_before_any_schema_is_rejected_with_a_reason() {
        let mut m = manager();
        let _ = m.start(
            "t",
            &sh(
                r#"echo '{"event":"tick","data":{"tags":{"k":"a"},"fields":{"v":1},"time":1}}'"#,
                Kind::Task,
            ),
        );

        assert!(
            eventually(|| m.statuses().first().is_some_and(|(.., s)| s.rejected > 0)),
            "a point with no manifest was accepted"
        );
        let (.., s) = m.statuses().into_iter().next().expect("one node");
        assert!(
            s.last
                .as_deref()
                .is_some_and(|l| l.contains("before any schema")),
            "the reason was not reported: {:?}",
            s.last
        );
        assert_eq!(s.points, 0);
    }

    /// **A task that exits is DONE; a service that exits is retried.**
    ///
    /// The one difference between the two kinds, and the reason they are one
    /// type with a policy rather than two with parallel plumbing.
    #[test]
    fn exiting_means_done_for_a_task_and_a_fault_for_a_service() {
        let mut task = manager();
        let _ = task.start("t", &sh("exit 0", Kind::Task));
        assert!(
            eventually(|| matches!(
                task.statuses().first().map(|(.., s)| s.state.clone()),
                Some(State::Done { .. })
            )),
            "a task that exited never reported a result: {:?}",
            task.statuses()
        );

        let mut svc = manager();
        let _ = svc.start("s", &sh("exit 1", Kind::Service));
        assert!(
            eventually(|| svc
                .statuses()
                .first()
                .is_some_and(|(.., s)| s.restarts >= 2)),
            "a service that exited was not retried: {:?}",
            svc.statuses()
        );
        svc.shutdown();
    }

    /// **A node that will not start is reported, not retried in silence.**
    #[test]
    fn a_command_that_does_not_exist_says_so() {
        let mut m = manager();
        let _ = m.start(
            "t",
            &Entry {
                kind: Kind::Task,
                command: vec!["definitely-not-a-program-xyzzy".into()],
                enabled: true,
                params: toml::Table::new(),
            },
        );
        assert!(
            eventually(|| m
                .statuses()
                .first()
                .is_some_and(|(.., s)| s.state == State::Failed)),
            "a missing program did not report failure"
        );
        let (.., s) = m.statuses().into_iter().next().expect("one node");
        assert!(
            s.last
                .as_deref()
                .is_some_and(|l| l.contains("will not start")),
            "and did not say why: {:?}",
            s.last
        );
    }

    /// **`shutdown` stops a service that would otherwise never end.**
    ///
    /// The exit path. A reader parked on a pipe cannot see a flag, so this is
    /// really a test that stopping reaches the PROCESS — if it did not, the join
    /// below would hang forever rather than fail.
    #[test]
    fn shutdown_stops_an_endless_service() {
        let mut m = manager();
        let _ = m.start("s", &sh("while true; do sleep 1; done", Kind::Service));
        assert!(
            eventually(|| m
                .statuses()
                .first()
                .is_some_and(|(.., s)| s.state == State::Running)),
            "never started"
        );
        m.shutdown();
        assert!(m.is_empty(), "shutdown left nodes behind");
    }

    /// **A service's stderr becomes its log, bounded.**
    #[test]
    fn stderr_becomes_the_nodes_log_and_stays_bounded() {
        let mut m = manager();
        let _ = m.start(
            "t",
            &sh(
                &format!(
                    "i=0; while [ $i -lt {} ]; do echo line$i >&2; i=$((i+1)); done",
                    LOG_CAP + 50
                ),
                Kind::Task,
            ),
        );
        assert!(
            eventually(|| m
                .statuses()
                .first()
                .is_some_and(|(.., s)| s.log.len() == LOG_CAP)),
            "the log never filled or was not capped: {:?}",
            m.statuses().first().map(|(.., s)| s.log.len())
        );
        let (.., s) = m.statuses().into_iter().next().expect("one node");
        assert_eq!(s.log.len(), LOG_CAP, "the ring is bounded");
        assert!(
            s.log
                .back()
                .is_some_and(|l| l.contains(&format!("line{}", LOG_CAP + 49))),
            "the NEWEST line survived, not the oldest: {:?}",
            s.log.back()
        );
    }

    /// Where the bundled scripts are, from wherever the tests run.
    fn service(stem: &str) -> Option<std::path::PathBuf> {
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let p = here.join("services").join(format!("{stem}.py"));
        p.is_file().then_some(p)
    }

    /// **The bundled services pass their own tests.**
    ///
    /// Everything in `services/` is stdlib-only and standalone, so there is
    /// nowhere in this crate to put a test of the two hardest things in it —
    /// the stdin reader and the websocket framing — and both had a defect that
    /// only appeared against a real pipe and a real socket. `_selftest.py`
    /// holds those tests; running it HERE is what makes them part of the gate
    /// rather than a script nobody remembers to run.
    ///
    /// Skipped where python or the file is absent, and SAYS it skipped.
    #[test]
    fn the_services_pass_their_own_self_test() {
        if !have_python() {
            eprintln!("SKIPPED: no python3 on this machine");
            return;
        }
        let Some(script) = service("_selftest") else {
            eprintln!("SKIPPED: services/_selftest.py is not there");
            return;
        };
        let out = std::process::Command::new("python3")
            .arg(&script)
            .output()
            .expect("python3 ran");
        assert!(
            out.status.success(),
            "the services' own tests failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Is there a python to run the bundled services with?
    fn have_python() -> bool {
        std::process::Command::new("python3")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// **The bundled generators really feed the bus, run by the real manager.**
    ///
    /// The one test that would have caught the whole problem this work started
    /// from: `gen.py` emitted flat records with no schema line, so every point
    /// it sent would have been refused as undeclared and every pane bound to it
    /// would have been empty — with nothing anywhere saying why.
    ///
    /// Deliberately runs the ACTUAL script through the ACTUAL supervisor rather
    /// than a fixture of its output. A fixture would have been written from the
    /// same misunderstanding as the reader and agreed with it; only the script
    /// itself can prove the two ends match. It is the contract test the deleted
    /// mock server used to carry, in the place the design says it belongs.
    ///
    /// Skipped where python or the scripts are absent, and SAYS it skipped: a
    /// test that silently passes when it did not run is worse than no test.
    #[test]
    fn the_bundled_services_land_real_points_on_the_bus() {
        if !have_python() {
            eprintln!("SKIPPED: no python3 on this machine");
            return;
        }

        for (stem, topic) in [("gen", "gen.market"), ("news", "news.news")] {
            let Some(script) = service(stem) else {
                eprintln!("SKIPPED {stem}: services/{stem}.py is not there");
                continue;
            };
            let mut m = manager();
            let bus = Arc::clone(m.bus());
            let _ = m.start(
                stem,
                &Entry {
                    kind: Kind::Service,
                    command: vec![
                        "python3".into(),
                        script.to_string_lossy().into_owned(),
                        "--seed".into(),
                        "1".into(),
                        "--rate".into(),
                        "200".into(),
                    ],
                    enabled: true,
                    params: toml::Table::new(),
                },
            );

            let landed = eventually(|| {
                bus.lock()
                    .map(|b| b.topic(topic).is_some_and(|t| t.series_len() >= 3))
                    .unwrap_or(false)
            });
            let (.., st) = m.statuses().into_iter().next().expect("one node");
            m.shutdown();

            assert!(
                landed,
                "{stem}: nothing reached `{topic}` — points {}, noise {}, rejected {}, last {:?}",
                st.points, st.noise, st.rejected, st.last
            );
            // The counters are the real assertion. A feed can look alive while
            // silently refusing most of what it sends, and that is exactly the
            // state this whole change existed to make impossible.
            assert_eq!(
                st.rejected, 0,
                "{stem} emitted something the console refused: {:?}",
                st.last
            );
            assert_eq!(
                st.noise, 0,
                "{stem} wrote a non-envelope line to stdout: {:?}",
                st.last
            );
            assert!(st.points >= 3, "{stem}: only {} points", st.points);
        }
    }

    /// **Four services at once, each landing on its own topic.**
    ///
    /// A thread per node and a topic per manifest, so nothing is shared but the
    /// bus lock — which is held for exactly one landing at a time. Four is
    /// arbitrary; what the test pins is that the count is not one, that the
    /// topics do not collide, and that a node's points go to ITS topic and no
    /// other. A supervisor that worked for a single feed and mixed two is a
    /// failure mode you only find with more than one running.
    #[test]
    fn four_services_run_at_once_and_keep_their_topics_apart() {
        let mut m = manager();
        let bus = Arc::clone(m.bus());
        for i in 0..4 {
            let schema = format!(
                r#"{{"event":"schema","data":{{"measurement":"m{i}","tags":[{{"id":"k"}}],"fields":[{{"id":"v","type":"integer"}}]}}}}"#
            );
            // Each emits a different NUMBER of series, so a point landing on the
            // wrong topic shows up as a count that does not match.
            let mut script = format!("echo '{schema}'");
            for j in 0..=i {
                script.push_str(&format!(
                    "; echo '{{\"event\":\"t\",\"data\":{{\"tags\":{{\"k\":\"{j}\"}},\"fields\":{{\"v\":{j}}},\"time\":1}}}}'"
                ));
            }
            // A SERVICE, so it stays up: the point is four things running at
            // the same time, not four that have each already finished.
            script.push_str("; while true; do sleep 1; done");
            let _ = m.start(&format!("n{i}"), &sh(&script, Kind::Service));
        }

        let landed = eventually(|| {
            bus.lock()
                .map(|b| {
                    (0..4).all(|i| {
                        b.topic(&format!("n{i}.m{i}"))
                            .is_some_and(|t| t.series_len() == i + 1)
                    })
                })
                .unwrap_or(false)
        });
        let statuses = m.statuses();
        m.shutdown();

        assert!(landed, "four feeds did not all arrive: {statuses:?}");
        for (name, _, s) in &statuses {
            assert_eq!(s.rejected, 0, "{name} had something refused: {:?}", s.last);
            assert_eq!(s.noise, 0, "{name} wrote noise: {:?}", s.last);
            assert_eq!(s.state, State::Running, "{name} is not running");
        }
        assert_eq!(statuses.len(), 4);
    }

    /// **A node never complains about the console's own startup line.**
    ///
    /// Every node is sent a `config.set` on stdin the moment it starts. A script
    /// that reads its control channel as plain text sees that envelope as an
    /// unrecognised command and says so — on every run, into its own log, where
    /// the operator reads it as the node being broken.
    ///
    /// It shipped exactly that way: `gen.py` learnt to decode the envelope and
    /// `news.py` did not, because the rule lived in one script instead of
    /// beside both. `services/_wire.py` is now the one decoder; this is what
    /// stops the two drifting again.
    #[test]
    fn a_bundled_service_is_not_told_off_for_the_startup_config() {
        let ok = std::process::Command::new("python3")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("SKIPPED: no python3 on this machine");
            return;
        }
        for stem in ["gen", "news"] {
            let Some(script) = service(stem) else {
                eprintln!("SKIPPED {stem}: services/{stem}.py is not there");
                continue;
            };
            let mut m = manager();
            let bus = Arc::clone(m.bus());
            let _ = m.start(
                stem,
                &Entry {
                    kind: Kind::Service,
                    command: vec![
                        "python3".into(),
                        script.to_string_lossy().into_owned(),
                        "--seed".into(),
                        "1".into(),
                    ],
                    enabled: true,
                    params: toml::Table::new(),
                },
            );
            // Wait until it is really producing, so the startup line has had
            // every chance to be answered.
            let up = eventually(|| {
                bus.lock()
                    .map(|b| b.topics().any(|(_, t)| t.series_len() > 0))
                    .unwrap_or(false)
            });
            let (.., st) = m.statuses().into_iter().next().expect("one node");
            m.shutdown();
            assert!(up, "{stem} never produced: {:?}", st.last);

            let complained: Vec<&String> = st
                .log
                .iter()
                .filter(|l| l.contains("config.set") || l.contains("unknown command"))
                .collect();
            assert!(
                complained.is_empty(),
                "{stem} reported the console's own startup line as a problem: {complained:?}"
            );
        }
    }

    /// **Config saved to the DB is what the node is started with.**
    ///
    /// The whole point of a generated config form: an operator answers a param,
    /// it is stored, and the process receives it. Without this the form is a
    /// picture of settings that never leave the console.
    ///
    /// The node here echoes its own `config.set` back as a point, so the
    /// assertion is on what the PROCESS received rather than on what the
    /// console believes it sent.
    #[test]
    fn a_node_is_started_with_the_config_saved_in_the_store() {
        use crate::console::widget::store::Store;

        let cfg = shared_test_config_dir();
        let store = Store::open(&cfg).expect("the store opens");
        store
            .save_node_config("echo", &serde_json::json!({ "rate": 200, "slug": "abc" }))
            .expect("saved");
        assert_eq!(
            store
                .node_config("echo")
                .expect("read")
                .expect("some")
                .get("rate")
                .and_then(|v| v.as_i64()),
            Some(200),
            "the store did not keep what it was given"
        );

        // A node that reads its config line and reports what it got. `sed`
        // rather than python so this does not depend on an interpreter.
        let script = r#"
            echo '{"event":"schema","data":{"measurement":"m","tags":[{"id":"k"}],"fields":[{"id":"v","type":"text"}]}}'
            read -r line
            v=$(printf '%s' "$line" | tr -d '\n')
            echo "{\"event\":\"got\",\"data\":{\"tags\":{\"k\":\"cfg\"},\"fields\":{\"v\":\"$(printf '%s' "$v" | sed 's/\"/@/g')\"},\"time\":1}}"
            while true; do sleep 1; done
        "#;
        let mut m = manager();
        let bus = Arc::clone(m.bus());
        let _ = m.start(
            "echo",
            &Entry {
                kind: Kind::Service,
                command: vec!["sh".into(), "-c".into(), script.into()],
                enabled: true,
                params: toml::Table::new(),
            },
        );

        let seen = eventually(|| {
            bus.lock()
                .map(|b| b.topic("echo.m").is_some_and(|t| t.series_len() > 0))
                .unwrap_or(false)
        });
        let got = bus
            .lock()
            .ok()
            .and_then(|b| {
                b.topic("echo.m")?
                    .latest()
                    .next()
                    .and_then(|(_, p)| p.fields.get("v").map(|f| format!("{f:?}")))
            })
            .unwrap_or_default();
        m.shutdown();

        assert!(seen, "the node never reported what it was configured with");
        assert!(
            got.contains("rate") && got.contains("200"),
            "the stored config did not reach the process: {got}"
        );
    }

    /// **A RESTARTED node picks up config saved since it started.**
    ///
    /// The config was read once at `start` and captured for the life of the
    /// supervisor, so a setting saved through the generated form reached the
    /// running process down its stdin and then vanished the moment that process
    /// restarted: the node ran on the console's startup values forever while
    /// the form and the database both showed the new ones. A restart is exactly
    /// when the stored answers matter most, because it is the one path that
    /// does not go through the live stdin at all.
    #[test]
    fn a_restarted_node_is_given_the_config_saved_since_it_started() {
        use crate::console::widget::store::Store;

        let cfg = shared_test_config_dir();
        let store = Store::open(&cfg).expect("the store opens");
        store
            .save_node_config("restarter", &serde_json::json!({ "v": "first" }))
            .expect("saved");

        // Echoes whatever config it was given as a point, then EXITS — so the
        // supervisor restarts it and the next incarnation echoes again.
        let script = r#"
            echo '{"event":"schema","data":{"measurement":"m","tags":[{"id":"k"}],"fields":[{"id":"v","type":"text"}]}}'
            read -r line
            got=$(printf '%s' "$line" | sed 's/.*"v":"\([^"]*\)".*/\1/')
            echo "{\"event\":\"got\",\"data\":{\"tags\":{\"k\":\"cfg\"},\"fields\":{\"v\":\"$got\"},\"time\":1}}"
            sleep 0.2
        "#;
        let mut m = manager();
        let bus = Arc::clone(m.bus());
        let _ = m.start(
            "restarter",
            &Entry {
                kind: Kind::Service,
                command: vec!["sh".into(), "-c".into(), script.into()],
                enabled: true,
                params: toml::Table::new(),
            },
        );

        let value = || {
            bus.lock().ok().and_then(|b| {
                b.topic("restarter.m")?
                    .latest()
                    .next()
                    .and_then(|(_, p)| p.fields.get("v").map(|f| format!("{f:?}")))
            })
        };
        assert!(
            eventually(|| value().is_some_and(|v| v.contains("first"))),
            "the first incarnation never reported its config: {:?}",
            m.statuses()
        );

        // Save a NEW answer while it is running, then wait for a restart.
        store
            .save_node_config("restarter", &serde_json::json!({ "v": "second" }))
            .expect("saved");
        let picked_up = eventually(|| value().is_some_and(|v| v.contains("second")));
        m.shutdown();
        assert!(
            picked_up,
            "a restarted node was given the config captured at startup, not the \
             config in the database"
        );
    }

    /// Backoff grows and then stops growing.
    #[test]
    fn backoff_is_exponential_and_capped() {
        assert_eq!(backoff(1), BACKOFF_MIN);
        assert_eq!(backoff(2), BACKOFF_MIN * 2);
        assert_eq!(backoff(3), BACKOFF_MIN * 4);
        assert_eq!(backoff(50), BACKOFF_MAX, "and never exceeds the cap");
        // A huge attempt count must not overflow the shift.
        assert_eq!(backoff(u32::MAX), BACKOFF_MAX);
    }
}
