//! `quant top` — a live terminal monitor and control surface for a running
//! `quant serve`.
//!
//! A CLI client of the control plane: it polls the same REST endpoints the
//! dashboard uses (`/bots`, `/account`, `/jobs`) and repaints a compact status
//! board on an interval, the way Unix `top` does for processes. On an
//! interactive terminal it also drives the control plane: select a bot with the
//! arrow keys and pause/resume it, or flatten/kill behind a confirmation — the
//! same `POST /commands` the dashboard's order panel issues.
//!
//! `--once` and a non-interactive (piped) run stay strictly read-only: they
//! only ever GET. Mutations are reachable solely through the interactive
//! keymap, and the two destructive ones (flatten, kill) always confirm first.
//!
//! The only non-obvious dependency is `crossterm`, for raw-mode key input;
//! everything else (`reqwest`) was already in the tree and the board is drawn
//! with ANSI escapes. Colour is suppressed when stdout is not a terminal, so
//! `--once` piped into a file or a CI log stays plain text.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use anyhow::{anyhow, bail};
use chrono::Utc;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use quant::core::{Error, Result};

/// How long any single control-plane request may take before it is abandoned
/// and the frame reports the server as unreachable. Kept well under a typical
/// refresh interval so a hung server never freezes the display.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// The refresh interval floor. A tighter loop would hammer the server without
/// telling a human anything new.
const MIN_INTERVAL: f64 = 0.25;

// --- wire types -------------------------------------------------------------
//
// Deliberately loose: every field is `#[serde(default)]` and unknown fields are
// ignored, so a server that grows a field (or drops one this view does not
// render) does not break `top`. The shapes mirror src/server/http.rs.

#[derive(Deserialize, Default)]
struct BotsResp {
    #[serde(default)]
    bots: Vec<Bot>,
}

#[derive(Deserialize, Default)]
struct Bot {
    #[serde(default)]
    name: String,
    #[serde(default)]
    instrument: String,
    /// Upper-cased on the server, e.g. `RUNNING`, `PAUSED`.
    #[serde(default)]
    state: String,
    #[serde(default)]
    sleeve: String,
    #[serde(default)]
    position: String,
    /// The bot's most recent target weight; `None` before it has decided.
    #[serde(default)]
    last_target: Option<f64>,
}

#[derive(Deserialize, Default)]
struct Account {
    #[serde(default)]
    equity: String,
    #[serde(default)]
    kill_switch: bool,
    #[serde(default)]
    allocated: String,
    #[serde(default)]
    exposure: String,
}

#[derive(Deserialize, Default)]
struct JobsResp {
    #[serde(default)]
    jobs: Vec<Job>,
}

#[derive(Deserialize, Default)]
struct Job {
    #[serde(default)]
    id: String,
    #[serde(default)]
    kind: String,
    /// `JobState` serialises in PascalCase: `Queued`, `Running`, `Succeeded`,
    /// `Partial`, `Failed`.
    #[serde(default)]
    state: String,
    #[serde(default)]
    progress: f64,
    #[serde(default)]
    message: String,
}

/// One coherent snapshot of the server, gathered from all three endpoints.
struct Snapshot {
    bots: Vec<Bot>,
    account: Account,
    jobs: Vec<Job>,
}

/// The control-plane reply to `POST /commands`. Either a per-bot result list,
/// or a `{code, message}` envelope when the selector matched nothing.
#[derive(Deserialize, Default)]
struct CmdResp {
    #[serde(default)]
    results: Vec<CmdItem>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize, Default)]
struct CmdItem {
    #[serde(default)]
    bot: String,
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    code: Option<String>,
}

// --- interactive control ----------------------------------------------------

/// A control action reachable from the keymap. `Kill` is the global kill
/// switch (halts every bot); the rest target the selected bot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    Pause,
    Resume,
    Flatten,
    Kill,
}

impl Act {
    /// The `action` string the control plane expects (snake_case, see
    /// server::commands::Action).
    fn verb(self) -> &'static str {
        match self {
            Act::Pause => "pause",
            Act::Resume => "resume",
            Act::Flatten => "flatten",
            Act::Kill => "kill",
        }
    }

    /// Whether the action needs a confirmation keystroke before it fires.
    /// Flatten sends live market orders; kill halts all trading.
    fn destructive(self) -> bool {
        matches!(self, Act::Flatten | Act::Kill)
    }

    /// Whether the action applies to the whole account rather than one bot.
    fn global(self) -> bool {
        matches!(self, Act::Kill)
    }
}

/// The board is either taking normal keys, or waiting for y/n on a destructive
/// action it has staged.
enum Mode {
    Normal,
    Confirm(Act),
}

/// What a keypress means, decided purely so it can be unit-tested without a
/// terminal. The loop interprets it against live state (selection, client).
#[derive(Debug, PartialEq)]
enum Step {
    Quit,
    Refresh,
    /// Move the selection by this many rows.
    Move(i32),
    /// Stage a destructive action, entering confirm mode.
    Begin(Act),
    /// Execute an action now (non-destructive, or a confirmed one).
    Do(Act),
    /// Leave confirm mode without acting.
    Cancel,
    Ignore,
}

/// Map a keypress to a [`Step`], given the current mode. Ctrl-C always quits —
/// raw mode swallows the signal, so it arrives here as a key.
fn decide(mode: &Mode, key: KeyEvent) -> Step {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return Step::Quit;
    }
    match mode {
        Mode::Confirm(act) => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => Step::Do(*act),
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => Step::Cancel,
            _ => Step::Ignore,
        },
        Mode::Normal => match key.code {
            KeyCode::Char('q') | KeyCode::Esc => Step::Quit,
            KeyCode::Char('r') => Step::Refresh,
            KeyCode::Up => Step::Move(-1),
            KeyCode::Down => Step::Move(1),
            KeyCode::Char('p') => act_step(Act::Pause),
            KeyCode::Char('u') => act_step(Act::Resume),
            KeyCode::Char('f') => act_step(Act::Flatten),
            KeyCode::Char('k') => act_step(Act::Kill),
            _ => Step::Ignore,
        },
    }
}

/// A destructive action is staged for confirmation; a safe one fires at once.
/// Keeping this gate in one place means a new action is confirmed-or-not purely
/// by its [`Act::destructive`] flag, not by remembering to wire a second arm.
fn act_step(act: Act) -> Step {
    if act.destructive() {
        Step::Begin(act)
    } else {
        Step::Do(act)
    }
}

/// Clamp a selection move to `[0, len)`. An empty list stays at 0.
fn move_sel(cur: usize, delta: i32, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let max = (len - 1) as i32;
    (cur as i32 + delta).clamp(0, max) as usize
}

// --- client -----------------------------------------------------------------

struct Client {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
}

impl Client {
    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> anyhow::Result<T> {
        let mut req = self.http.get(format!("{}{path}", self.base));
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            bail!("401 Unauthorized — set QUANT_TOKEN to the server's bearer token");
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            bail!("HTTP {}: {}", status.as_u16(), body.trim());
        }
        Ok(resp.json::<T>().await?)
    }

    /// Fetch all three endpoints concurrently. If any fails, the whole snapshot
    /// fails — a board showing bots but stale (or missing) account/jobs would
    /// mislead more than an honest "disconnected".
    async fn snapshot(&self) -> anyhow::Result<Snapshot> {
        let (bots, account, jobs) = tokio::join!(
            self.get_json::<BotsResp>("/bots"),
            self.get_json::<Account>("/account"),
            self.get_json::<JobsResp>("/jobs"),
        );
        Ok(Snapshot {
            bots: bots?.bots,
            account: account?,
            jobs: jobs?.jobs,
        })
    }

    /// Issue a control command. `select` is the raw selector object; a fresh
    /// idempotency key makes a flatten safe to retry after a timeout.
    async fn command(&self, action: &str, select: Value) -> anyhow::Result<CmdResp> {
        let body = json!({
            "action": action,
            "select": select,
            "reason": "quant top",
            "idempotency_key": uuid::Uuid::new_v4().to_string(),
            "dry_run": false,
        });
        let mut req = self
            .http
            .post(format!("{}/commands", self.base))
            .json(&body);
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            bail!("401 Unauthorized — set QUANT_TOKEN to the server's bearer token");
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            bail!("HTTP {}: {}", status.as_u16(), body.trim());
        }
        Ok(resp.json::<CmdResp>().await?)
    }
}

/// One-line summary of a command reply, for the status footer.
fn summarize(action: &str, resp: &CmdResp) -> String {
    if let Some(code) = &resp.code {
        let msg = resp.message.as_deref().unwrap_or("");
        return format!("{action}: {code} {msg}").trim_end().to_string();
    }
    let n = resp.results.len();
    let ok = resp.results.iter().filter(|r| r.ok).count();
    if n == 0 {
        return format!("{action}: no targets");
    }
    if ok == n {
        return format!("{action}: {ok}/{n} ok");
    }
    let fail = resp.results.iter().find(|r| !r.ok);
    let detail = fail
        .map(|r| format!("{} {}", r.bot, r.code.as_deref().unwrap_or("failed")))
        .unwrap_or_default();
    format!("{action}: {ok}/{n} ok — {detail}")
        .trim_end()
        .to_string()
}

// --- entry point ------------------------------------------------------------

/// Run the monitor. With `once`, render a single frame and exit (for scripts
/// and CI). On an interactive terminal, run the keyboard-driven loop; when
/// stdout is not a terminal, fall back to a read-only auto-refresh loop.
pub async fn run(url: &str, interval: f64, once: bool) -> Result<()> {
    let base = url.trim_end_matches('/').to_string();
    let token = std::env::var("QUANT_TOKEN").ok();
    let http = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| Error::Other(anyhow!("building http client: {e}")))?;
    let client = Client {
        http,
        base: base.clone(),
        token,
    };
    let color = std::io::stdout().is_terminal();
    let period = Duration::from_secs_f64(interval.max(MIN_INTERVAL));

    if once {
        // `{e:#}` flattens anyhow's source chain into the message so the real
        // cause (a 401 hint, a connection-refused) survives — main.rs prints
        // only the top-level Display, not the chain.
        let snap = client
            .snapshot()
            .await
            .map_err(|e| Error::Other(anyhow!("quant top [{base}]: {e:#}")))?;
        print!("{}", render(&snap, color, &base, &now_str(), None));
        return Ok(());
    }

    if std::io::stdout().is_terminal() {
        interactive_loop(&client, &base, period).await
    } else {
        plain_loop(&client, &base, period).await
    }
}

/// Read-only refresh loop for a non-terminal stdout (piped). No raw mode, no
/// keys; Ctrl-C (a real signal here) ends it.
async fn plain_loop(client: &Client, base: &str, period: Duration) -> Result<()> {
    let mut out = std::io::stdout();
    let _ = write!(out, "\x1b[?25l\x1b[2J");
    let _ = out.flush();
    loop {
        let frame = match client.snapshot().await {
            Ok(snap) => render(&snap, false, base, &now_str(), None),
            Err(e) => render_disconnected(base, &e, false),
        };
        let _ = write!(out, "\x1b[H{frame}\x1b[J");
        let _ = out.flush();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = tokio::time::sleep(period) => {}
        }
    }
    let _ = writeln!(out, "\x1b[?25h");
    let _ = out.flush();
    Ok(())
}

/// Restores the terminal (cursor + cooked mode) on drop, so an early return or
/// a panic never leaves the shell in raw mode.
struct RawGuard;

impl RawGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode().map_err(|e| Error::Other(anyhow!("entering raw mode: {e}")))?;
        let mut out = std::io::stdout();
        let _ = write!(out, "\x1b[?25l\x1b[2J");
        let _ = out.flush();
        Ok(RawGuard)
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        let mut out = std::io::stdout();
        let _ = write!(out, "\x1b[?25h\r\n");
        let _ = out.flush();
        let _ = disable_raw_mode();
    }
}

/// The interactive keyboard-driven loop. Key input is read on a blocking
/// thread and forwarded over a channel, so `crossterm`'s blocking `read()`
/// never stalls the async refresh timer.
async fn interactive_loop(client: &Client, base: &str, period: Duration) -> Result<()> {
    let color = true; // an interactive terminal; --once/piped go elsewhere.
    let _guard = RawGuard::enter()?;

    let (tx, mut rx) = tokio::sync::mpsc::channel::<KeyEvent>(32);
    std::thread::spawn(move || loop {
        match event::read() {
            Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => {
                if tx.blocking_send(k).is_err() {
                    break; // receiver gone: the loop has quit.
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    });

    let mut snap = client.snapshot().await.map_err(|e| format!("{e:#}"));
    let mut selected: usize = 0;
    let mut mode = Mode::Normal;
    let mut status: Option<String> = None;

    let mut ticker = tokio::time::interval(period);
    ticker.tick().await; // consume the immediate first tick.

    draw(
        &snap,
        selected,
        &mode,
        status.as_deref(),
        color,
        base,
        period,
    )?;

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                snap = client.snapshot().await.map_err(|e| format!("{e:#}"));
                clamp_selection(&snap, &mut selected);
            }
            maybe = rx.recv() => {
                let Some(key) = maybe else { break };
                match decide(&mode, key) {
                    Step::Quit => break,
                    Step::Ignore => {}
                    Step::Cancel => mode = Mode::Normal,
                    Step::Refresh => {
                        snap = client.snapshot().await.map_err(|e| format!("{e:#}"));
                        clamp_selection(&snap, &mut selected);
                        status = None;
                    }
                    Step::Move(d) => {
                        let len = snap.as_ref().map(|s| s.bots.len()).unwrap_or(0);
                        selected = move_sel(selected, d, len);
                    }
                    Step::Begin(act) => mode = Mode::Confirm(act),
                    Step::Do(act) => {
                        mode = Mode::Normal;
                        status = Some(perform(client, &snap, selected, act).await);
                        snap = client.snapshot().await.map_err(|e| format!("{e:#}"));
                        clamp_selection(&snap, &mut selected);
                    }
                }
            }
        }
        draw(
            &snap,
            selected,
            &mode,
            status.as_deref(),
            color,
            base,
            period,
        )?;
    }

    Ok(())
}

/// Execute `act` and return a footer summary. Non-global actions need a
/// selected bot; the global kill applies whether or not one exists.
async fn perform(
    client: &Client,
    snap: &std::result::Result<Snapshot, String>,
    selected: usize,
    act: Act,
) -> String {
    let select = if act.global() {
        json!({ "all": true })
    } else {
        match snap.as_ref().ok().and_then(|s| s.bots.get(selected)) {
            Some(b) => json!({ "bots": [b.name] }),
            None => return format!("{}: no bot selected", act.verb()),
        }
    };
    match client.command(act.verb(), select).await {
        Ok(resp) => summarize(act.verb(), &resp),
        Err(e) => format!("{}: {e:#}", act.verb()),
    }
}

fn clamp_selection(snap: &std::result::Result<Snapshot, String>, selected: &mut usize) {
    let len = snap.as_ref().map(|s| s.bots.len()).unwrap_or(0);
    if len == 0 {
        *selected = 0;
    } else if *selected >= len {
        *selected = len - 1;
    }
}

/// Paint one interactive frame: the board, then the mode-dependent footer.
fn draw(
    snap: &std::result::Result<Snapshot, String>,
    selected: usize,
    mode: &Mode,
    status: Option<&str>,
    color: bool,
    base: &str,
    period: Duration,
) -> Result<()> {
    let mut frame = match snap {
        Ok(s) => render(s, color, base, &now_str(), Some(selected)),
        Err(e) => render_disconnected_str(base, e, color),
    };
    if let Some(msg) = status {
        frame.push_str(&paint_status(msg, color));
        frame.push('\n');
    }
    frame.push_str(&footer(mode, snap, selected, period, color));
    frame.push('\n');

    // Raw mode does not translate `\n`; without the `\r` each line would step
    // right instead of returning to column 0.
    let body = frame.replace('\n', "\r\n");
    let mut out = std::io::stdout();
    write!(out, "\x1b[H{body}\x1b[J").map_err(Error::Io)?;
    out.flush().map_err(Error::Io)?;
    Ok(())
}

fn footer(
    mode: &Mode,
    snap: &std::result::Result<Snapshot, String>,
    selected: usize,
    period: Duration,
    color: bool,
) -> String {
    match mode {
        Mode::Confirm(act) => {
            let target = snap
                .as_ref()
                .ok()
                .and_then(|s| s.bots.get(selected))
                .map(|b| b.name.as_str())
                .unwrap_or("—");
            confirm_prompt(*act, target, color)
        }
        Mode::Normal => paint(
            &format!(
                " ↑↓ select · p pause · u resume · f flatten · k kill · r refresh · q quit  ({:.0}s)",
                period.as_secs_f64()
            ),
            "2",
            color,
        ),
    }
}

fn confirm_prompt(act: Act, target: &str, color: bool) -> String {
    let msg = if act.global() {
        " KILL SWITCH — halt ALL bots?   [y] confirm   [n] cancel".to_string()
    } else {
        format!(" {} \"{target}\"?   [y] confirm   [n] cancel", act.verb())
    };
    paint(&msg, "31;1", color)
}

fn paint_status(msg: &str, color: bool) -> String {
    format!(" {}", paint(msg, "36", color))
}

fn now_str() -> String {
    Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string()
}

// --- rendering (pure; unit-tested) ------------------------------------------

/// Render the board. `selected` highlights a bot row with a gutter marker; pass
/// `None` for the non-interactive views.
fn render(s: &Snapshot, color: bool, base: &str, now: &str, selected: Option<usize>) -> String {
    let mut o = String::new();

    // Title + timestamp.
    o.push_str(&format!(
        " {}  {}   {}\n",
        paint("quant top", "36;1", color),
        paint(base, "2", color),
        paint(now, "2", color),
    ));

    // Account line.
    let ks = if s.account.kill_switch {
        paint("KILL SWITCH ENGAGED", "31;1", color)
    } else {
        paint("kill switch off", "32", color)
    };
    o.push_str(&format!(
        " equity {}   allocated {}   exposure {}   {}\n",
        dash(&s.account.equity),
        dash(&s.account.allocated),
        dash(&s.account.exposure),
        ks,
    ));

    // Counts.
    let running = s.bots.iter().filter(|b| b.state == "RUNNING").count();
    let active = s
        .jobs
        .iter()
        .filter(|j| j.state == "Running" || j.state == "Queued")
        .count();
    o.push_str(&paint(
        &format!(
            " {} bots ({running} running)   {} jobs ({active} active)\n\n",
            s.bots.len(),
            s.jobs.len(),
        ),
        "2",
        color,
    ));

    // Bots table.
    o.push_str(&paint(
        &format!(
            " {}{}{}{}{}{}\n",
            pad("BOT", 14),
            pad("STATE", 10),
            pad("INSTRUMENT", 14),
            rpad("POSITION", 12),
            rpad("SLEEVE", 9),
            rpad("TARGET", 9),
        ),
        "1",
        color,
    ));
    if s.bots.is_empty() {
        o.push_str(&paint("   (no bots supervised)\n", "2", color));
    }
    for (i, b) in s.bots.iter().enumerate() {
        let lead = if selected == Some(i) { '▸' } else { ' ' };
        let target = b
            .last_target
            .map(|t| format!("{t:.3}"))
            .unwrap_or_else(|| "—".into());
        let row = format!(
            "{lead}{}{}{}{}{}{}",
            pad(&b.name, 14),
            paint(&pad(&b.state, 10), bot_state_color(&b.state), color),
            pad(&b.instrument, 14),
            rpad(&dash(&b.position), 12),
            rpad(&dash(&b.sleeve), 9),
            rpad(&target, 9),
        );
        // The selected row is brightened so it reads even without the gutter.
        if selected == Some(i) {
            o.push_str(&paint(&row, "1", color));
        } else {
            o.push_str(&row);
        }
        o.push('\n');
    }

    // Jobs table — only when there is something to show, to keep the board tight.
    if !s.jobs.is_empty() {
        o.push('\n');
        o.push_str(&paint(
            &format!(
                " {}{}{}{}{}\n",
                pad("JOB", 16),
                pad("KIND", 12),
                pad("STATE", 11),
                pad("PROGRESS", 20),
                pad("MESSAGE", 30),
            ),
            "1",
            color,
        ));
        for j in &s.jobs {
            o.push_str(&format!(
                " {}{}{}{}{}\n",
                pad(&j.id, 16),
                pad(&j.kind, 12),
                paint(&pad(&j.state, 11), job_state_color(&j.state), color),
                pad(&bar(j.progress, 12), 20),
                pad(&j.message, 30),
            ));
        }
    }

    o
}

fn render_disconnected(base: &str, err: &anyhow::Error, color: bool) -> String {
    render_disconnected_str(base, &format!("{err:#}"), color)
}

fn render_disconnected_str(base: &str, err: &str, color: bool) -> String {
    let mut o = String::new();
    o.push_str(&format!(
        " {}  {}\n\n",
        paint("quant top", "36;1", color),
        paint(base, "2", color),
    ));
    o.push_str(&format!(
        " {}  {}\n",
        paint("● disconnected", "31;1", color),
        paint(&format!("— {err}"), "2", color),
    ));
    o.push_str(&paint("\n retrying…\n", "2", color));
    o
}

/// A `#`-filled bar with a right-aligned percentage: `[####····]  42%`.
fn bar(fraction: f64, width: usize) -> String {
    let frac = fraction.clamp(0.0, 1.0);
    let filled = ((frac * width as f64).round() as usize).min(width);
    let mut s = String::with_capacity(width + 8);
    s.push('[');
    for i in 0..width {
        s.push(if i < filled { '#' } else { '·' });
    }
    s.push(']');
    s.push_str(&format!(" {:>3}%", (frac * 100.0).round() as i64));
    s
}

/// Wrap `s` in an ANSI SGR sequence when `color` is on; otherwise return it
/// unchanged. Colour codes are zero-width, so this is applied *after* padding
/// and never disturbs column alignment.
fn paint(s: &str, code: &str, color: bool) -> String {
    if color {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

fn bot_state_color(state: &str) -> &'static str {
    match state {
        "RUNNING" => "32",           // green
        "PAUSED" => "33",            // yellow
        "KILLED" | "FAILED" => "31", // red
        _ => "2",                    // dim
    }
}

fn job_state_color(state: &str) -> &'static str {
    match state {
        "Running" => "36",   // cyan
        "Succeeded" => "32", // green
        "Partial" => "33",   // yellow
        "Failed" => "31",    // red
        _ => "2",            // dim (Queued)
    }
}

/// Render an empty string as an em dash so blank cells read as "no value"
/// rather than looking like a layout bug.
fn dash(s: &str) -> String {
    if s.is_empty() {
        "—".into()
    } else {
        s.to_string()
    }
}

/// Left-align `s` in a `w`-wide cell, truncating with an ellipsis if it does
/// not fit. Width counts characters, matching Rust's formatter.
fn pad(s: &str, w: usize) -> String {
    let t = truncate(s, w);
    format!("{t:<w$}")
}

/// Right-align variant of [`pad`].
fn rpad(s: &str, w: usize) -> String {
    let t = truncate(s, w);
    format!("{t:>w$}")
}

fn truncate(s: &str, w: usize) -> String {
    if s.chars().count() <= w {
        s.to_string()
    } else if w == 0 {
        String::new()
    } else {
        let mut t: String = s.chars().take(w - 1).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn sample() -> Snapshot {
        Snapshot {
            bots: vec![
                Bot {
                    name: "sma-btc".into(),
                    instrument: "BTC-USD".into(),
                    state: "RUNNING".into(),
                    sleeve: "0.50".into(),
                    position: "0.5".into(),
                    last_target: Some(0.62),
                },
                Bot {
                    name: "mr-eth".into(),
                    instrument: "ETH-USD".into(),
                    state: "PAUSED".into(),
                    sleeve: "0.30".into(),
                    position: "0".into(),
                    last_target: None,
                },
            ],
            account: Account {
                equity: "100000".into(),
                kill_switch: false,
                allocated: "50000".into(),
                exposure: "0".into(),
            },
            jobs: vec![Job {
                id: "bt_1234".into(),
                kind: "backtest".into(),
                state: "Running".into(),
                progress: 0.5,
                message: "scanning bars".into(),
            }],
        }
    }

    #[test]
    fn plain_render_has_no_escape_codes() {
        let out = render(&sample(), false, "http://x", "NOW", None);
        assert!(
            !out.contains('\x1b'),
            "color=false must emit no ANSI escapes"
        );
    }

    #[test]
    fn color_render_has_escape_codes() {
        let out = render(&sample(), true, "http://x", "NOW", None);
        assert!(out.contains('\x1b'));
    }

    #[test]
    fn render_shows_bots_jobs_and_target() {
        let out = render(&sample(), false, "http://x", "NOW", None);
        assert!(out.contains("sma-btc"));
        assert!(out.contains("RUNNING"));
        assert!(out.contains("mr-eth"));
        assert!(out.contains("0.620"), "last_target rendered to 3dp");
        assert!(out.contains("bt_1234"));
        assert!(out.contains("scanning bars"));
        assert!(out.contains('#'), "a running job draws a progress bar");
    }

    #[test]
    fn selected_row_gets_a_gutter_marker() {
        let out = render(&sample(), false, "http://x", "NOW", Some(1));
        assert!(out.contains('▸'), "the selected row is marked");
        // Only one marker — the other rows keep a blank gutter.
        assert_eq!(out.matches('▸').count(), 1);
    }

    #[test]
    fn no_selection_has_no_marker() {
        let out = render(&sample(), false, "http://x", "NOW", None);
        assert!(!out.contains('▸'));
    }

    #[test]
    fn missing_target_renders_a_dash() {
        let out = render(&sample(), false, "http://x", "NOW", None);
        assert!(out.contains('—'));
    }

    #[test]
    fn kill_switch_engaged_is_shouted() {
        let mut s = sample();
        s.account.kill_switch = true;
        let out = render(&s, false, "http://x", "NOW", None);
        assert!(out.contains("KILL SWITCH ENGAGED"));
        assert!(!out.contains("kill switch off"));
    }

    #[test]
    fn empty_state_is_honest() {
        let s = Snapshot {
            bots: vec![],
            account: Account::default(),
            jobs: vec![],
        };
        let out = render(&s, false, "http://x", "NOW", None);
        assert!(out.contains("(no bots supervised)"));
        assert!(out.contains('—'));
    }

    #[test]
    fn bar_endpoints_and_midpoint() {
        assert!(bar(0.0, 10).starts_with("[··········]"));
        assert!(bar(1.0, 10).starts_with("[##########]"));
        assert!(bar(0.0, 10).contains("0%"));
        assert!(bar(1.0, 10).contains("100%"));
        assert!(bar(2.0, 4).starts_with("[####]"));
        assert!(bar(-1.0, 4).starts_with("[····]"));
    }

    #[test]
    fn truncate_adds_ellipsis_only_when_needed() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 0), "");
    }

    #[test]
    fn wire_types_tolerate_missing_fields() {
        let bots: BotsResp = serde_json::from_str(r#"{"bots":[{"name":"x"}]}"#).unwrap();
        assert_eq!(bots.bots[0].name, "x");
        assert_eq!(bots.bots[0].state, "");
        assert!(bots.bots[0].last_target.is_none());

        let acct: Account = serde_json::from_str("{}").unwrap();
        assert!(!acct.kill_switch);

        let jobs: JobsResp =
            serde_json::from_str(r#"{"jobs":[{"id":"j1","progress":0.25}]}"#).unwrap();
        assert_eq!(jobs.jobs[0].id, "j1");
        assert_eq!(jobs.jobs[0].progress, 0.25);
    }

    // --- interactive control ---

    #[test]
    fn normal_keys_map_to_steps() {
        let m = Mode::Normal;
        assert_eq!(decide(&m, key(KeyCode::Char('q'))), Step::Quit);
        assert_eq!(decide(&m, key(KeyCode::Esc)), Step::Quit);
        assert_eq!(decide(&m, key(KeyCode::Char('r'))), Step::Refresh);
        assert_eq!(decide(&m, key(KeyCode::Up)), Step::Move(-1));
        assert_eq!(decide(&m, key(KeyCode::Down)), Step::Move(1));
        assert_eq!(decide(&m, key(KeyCode::Char('p'))), Step::Do(Act::Pause));
        assert_eq!(decide(&m, key(KeyCode::Char('u'))), Step::Do(Act::Resume));
        assert_eq!(
            decide(&m, key(KeyCode::Char('f'))),
            Step::Begin(Act::Flatten)
        );
        assert_eq!(decide(&m, key(KeyCode::Char('k'))), Step::Begin(Act::Kill));
        assert_eq!(decide(&m, key(KeyCode::Char('z'))), Step::Ignore);
    }

    #[test]
    fn destructive_keys_stage_a_confirm_not_an_action() {
        // f and k must NOT fire directly — they enter confirm mode.
        assert!(matches!(
            decide(&Mode::Normal, key(KeyCode::Char('f'))),
            Step::Begin(Act::Flatten)
        ));
        assert!(matches!(
            decide(&Mode::Normal, key(KeyCode::Char('k'))),
            Step::Begin(Act::Kill)
        ));
    }

    #[test]
    fn confirm_mode_takes_yes_no() {
        let m = Mode::Confirm(Act::Flatten);
        assert_eq!(decide(&m, key(KeyCode::Char('y'))), Step::Do(Act::Flatten));
        assert_eq!(decide(&m, key(KeyCode::Char('n'))), Step::Cancel);
        assert_eq!(decide(&m, key(KeyCode::Esc)), Step::Cancel);
        // A stray key in confirm mode does nothing — it does not fire the action.
        assert_eq!(decide(&m, key(KeyCode::Char('p'))), Step::Ignore);
    }

    #[test]
    fn ctrl_c_quits_in_any_mode() {
        let cc = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(decide(&Mode::Normal, cc), Step::Quit);
        assert_eq!(decide(&Mode::Confirm(Act::Kill), cc), Step::Quit);
    }

    #[test]
    fn selection_stays_in_bounds() {
        assert_eq!(move_sel(0, -1, 3), 0, "cannot go above the first row");
        assert_eq!(move_sel(2, 1, 3), 2, "cannot go past the last row");
        assert_eq!(move_sel(1, 1, 3), 2);
        assert_eq!(move_sel(0, 5, 3), 2, "a big jump clamps");
        assert_eq!(move_sel(0, 1, 0), 0, "empty list stays put");
    }

    #[test]
    fn act_verbs_match_the_control_plane() {
        assert_eq!(Act::Pause.verb(), "pause");
        assert_eq!(Act::Resume.verb(), "resume");
        assert_eq!(Act::Flatten.verb(), "flatten");
        assert_eq!(Act::Kill.verb(), "kill");
        assert!(Act::Flatten.destructive() && Act::Kill.destructive());
        assert!(!Act::Pause.destructive() && !Act::Resume.destructive());
        assert!(Act::Kill.global() && !Act::Flatten.global());
    }

    #[test]
    fn confirm_prompt_names_the_target() {
        let p = confirm_prompt(Act::Flatten, "sma-btc", false);
        assert!(p.contains("flatten"));
        assert!(p.contains("sma-btc"));
        assert!(p.contains('y') && p.contains('n'));

        // The global kill shouts about all bots, not one.
        let g = confirm_prompt(Act::Kill, "sma-btc", false);
        assert!(g.contains("ALL bots"));
        assert!(!g.contains("sma-btc"));
    }

    #[test]
    fn summarize_reports_success_and_failure() {
        let all_ok = CmdResp {
            results: vec![CmdItem {
                bot: "b".into(),
                ok: true,
                code: None,
            }],
            code: None,
            message: None,
        };
        assert_eq!(summarize("pause", &all_ok), "pause: 1/1 ok");

        let mixed = CmdResp {
            results: vec![
                CmdItem {
                    bot: "b1".into(),
                    ok: true,
                    code: None,
                },
                CmdItem {
                    bot: "b2".into(),
                    ok: false,
                    code: Some("VENUE.REJECTED".into()),
                },
            ],
            code: None,
            message: None,
        };
        let s = summarize("flatten", &mixed);
        assert!(s.contains("1/2 ok"));
        assert!(s.contains("b2 VENUE.REJECTED"));

        let no_match = CmdResp {
            results: vec![],
            code: Some("COMMAND.NO_MATCH".into()),
            message: Some("selector matched zero targets".into()),
        };
        assert!(summarize("kill", &no_match).contains("COMMAND.NO_MATCH"));
    }
}
