//! `quant tui` — a full-screen terminal application over a running `quant serve`.
//!
//! Unlike an inline status board that repaints in place, this takes over the
//! screen: it enters the alternate buffer, lays out a persistent header / bot
//! table / footer, and — crucially — restores the
//! terminal exactly on exit, whether that exit is `q`, an error via `?`, or a
//! panic. That restoration is owned by a [`Screen`] guard, so there is no path
//! that leaves the user in raw mode with a hidden cursor.
//!
//! Reads are `GET /bots` and `GET /account`. The only mutations are the
//! reversible ones — pause and resume the selected bot through `POST /commands`.
//! Flatten and kill send live orders and are intentionally not bound here —
//! issue them from the dashboard or the control-plane API.

use std::io::{stdout, IsTerminal, Stdout, Write};
use std::time::Duration;

use anyhow::bail;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::style::{
    Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, size, Clear, ClearType, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use crossterm::{cursor, execute, queue};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::json;

use quant::core::{Error, Result};

// -- wire types --------------------------------------------------------------
//
// Loose on purpose: every field defaults and unknown fields are ignored, so a
// server that grows or drops a field this view does not render still parses.
// The shapes mirror src/server/http.rs.

#[derive(Deserialize, Default)]
struct BotsResp {
    #[serde(default)]
    bots: Vec<Bot>,
}

#[derive(Deserialize, Default, Clone)]
struct Bot {
    #[serde(default)]
    name: String,
    #[serde(default)]
    instrument: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    position: String,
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
    exposure: String,
}

// -- client ------------------------------------------------------------------

struct Client {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
}

impl Client {
    fn resolve(url_flag: Option<&str>) -> Self {
        // Endpoint + token discovery shared with every client (flag →
        // QUANT_SERVER → published session → default).
        let ep = quant::paths::resolve_client(url_flag);
        Client {
            // A timeout stops a hung/stalled `serve` from freezing the whole
            // TUI: `snapshot()` runs at the top of every loop iteration,
            // BEFORE the key-handling code that recognizes `q`/Ctrl+C, so an
            // `.await` that never returns leaves no in-app way to quit. 5s is
            // well short of a poll cycle's patience yet generous for a local
            // control-plane call.
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .expect("reqwest client builds with valid settings"),
            base: ep.base,
            token: ep.token,
        }
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> anyhow::Result<T> {
        let mut req = self.http.get(format!("{}{path}", self.base));
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            bail!("401 — set QUANT_TOKEN to the server's bearer token");
        }
        if !resp.status().is_success() {
            bail!("HTTP {}", resp.status().as_u16());
        }
        Ok(resp.json::<T>().await?)
    }

    /// Both read endpoints at once; a failure of either is a failed snapshot, so
    /// a stale panel never sits next to a fresh one.
    async fn snapshot(&self) -> anyhow::Result<(Vec<Bot>, Account)> {
        let (bots, account) = tokio::join!(
            self.get_json::<BotsResp>("/bots"),
            self.get_json::<Account>("/account")
        );
        Ok((bots?.bots, account?))
    }

    /// Pause or resume the selected bot. Safety against a double-apply on a
    /// retried keystroke comes from pause/resume being naturally idempotent
    /// at the domain layer (setting an already-`Paused` bot to `Paused` again
    /// is a no-op) — NOT from `idempotency_key` below, which is a fresh UUID
    /// on every call and so is never reused; the server's dedup only replays
    /// when a key IS reused (see `run_command` in `src/server/http.rs`).
    async fn command(&self, action: &str, bot: &str) -> String {
        let body = json!({
            "action": action,
            "select": { "bots": [bot] },
            "reason": "quant tui",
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
        match req.send().await {
            Ok(r) if r.status().is_success() => format!("{action} {bot}: ok"),
            Ok(r) => format!("{action} {bot}: HTTP {}", r.status().as_u16()),
            Err(e) => format!("{action} {bot}: {e}"),
        }
    }
}

// -- terminal guard ----------------------------------------------------------

/// Owns the alternate screen and raw mode; `Drop` restores both. Holding the
/// restore in a guard means every exit path — clean, `?`, or panic — leaves the
/// terminal as it was found.
struct Screen {
    out: Stdout,
}

impl Screen {
    fn enter() -> Result<Self> {
        let mut out = stdout();
        enable_raw_mode().map_err(oops)?;
        execute!(out, EnterAlternateScreen, cursor::Hide).map_err(oops)?;
        Ok(Screen { out })
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(self.out, cursor::Show, LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
}

fn oops(e: impl std::fmt::Display) -> Error {
    Error::Other(anyhow::anyhow!("tui: {e}"))
}

// -- app ---------------------------------------------------------------------

/// Run the full-screen monitor against `url`, refreshing every `interval`
/// seconds (or immediately on a keystroke).
pub async fn run(url: Option<&str>, interval: f64) -> Result<()> {
    if !stdout().is_terminal() {
        return Err(Error::Other(anyhow::anyhow!(
            "quant tui needs an interactive terminal (stdout is not a tty)"
        )));
    }

    let client = Client::resolve(url);
    // The resolved endpoint the header shows (may have come from a session, not
    // the flag), so what the user sees is what they are actually talking to.
    let shown_url = client.base.clone();
    let poll = Duration::from_millis((interval.max(0.25) * 1000.0) as u64);
    let mut screen = Screen::enter()?;
    let mut sel = 0usize;
    let mut status = String::from("connecting…");

    loop {
        let (bots, account, err) = match client.snapshot().await {
            Ok((b, a)) => (b, a, None),
            Err(e) => (Vec::new(), Account::default(), Some(e.to_string())),
        };
        sel = if bots.is_empty() {
            0
        } else {
            sel.min(bots.len() - 1)
        };

        let footer = err.as_deref().unwrap_or(&status);
        render(&mut screen.out, &shown_url, &bots, &account, sel, footer)?;

        if event::poll(poll).map_err(oops)? {
            let Event::Key(k) = event::read().map_err(oops)? else {
                continue;
            };
            if k.kind != KeyEventKind::Press {
                continue;
            }
            let ctrl_c =
                k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c');
            if ctrl_c {
                break;
            }
            match k.code {
                KeyCode::Char('q') | KeyCode::Esc => break,
                KeyCode::Up | KeyCode::Char('k') => sel = sel.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    if !bots.is_empty() {
                        sel = (sel + 1).min(bots.len() - 1);
                    }
                }
                KeyCode::Char('r') => status = "refreshed".into(),
                KeyCode::Char('p') => {
                    if let Some(b) = bots.get(sel) {
                        status = client.command("pause", &b.name).await;
                    }
                }
                KeyCode::Char('u') => {
                    if let Some(b) = bots.get(sel) {
                        status = client.command("resume", &b.name).await;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(()) // `screen` restores the terminal as it drops here
}

// -- rendering ---------------------------------------------------------------

fn render(
    out: &mut Stdout,
    url: &str,
    bots: &[Bot],
    account: &Account,
    sel: usize,
    footer: &str,
) -> Result<()> {
    let (_, h) = size().unwrap_or((80, 24));
    queue!(out, Clear(ClearType::All), cursor::MoveTo(0, 0)).map_err(oops)?;

    // Header.
    queue!(
        out,
        SetAttribute(Attribute::Bold),
        Print(format!("  quant tui   {url}")),
        SetAttribute(Attribute::Reset),
        cursor::MoveTo(0, 1),
        Print(format!(
            "  equity {}    exposure {}    bots {}",
            dashed(&account.equity),
            dashed(&account.exposure),
            bots.len()
        )),
    )
    .map_err(oops)?;
    if account.kill_switch {
        queue!(
            out,
            Print("    "),
            SetForegroundColor(Color::Black),
            SetBackgroundColor(Color::Red),
            Print(" KILL SWITCH ENGAGED "),
            ResetColor,
        )
        .map_err(oops)?;
    }

    // Table header.
    queue!(
        out,
        cursor::MoveTo(0, 3),
        SetAttribute(Attribute::Bold),
        Print(format!(
            "  {:<16} {:<10} {:<9} {:>7} {:<14}",
            "BOT", "INSTRUMENT", "STATE", "TARGET", "POSITION"
        )),
        SetAttribute(Attribute::Reset),
    )
    .map_err(oops)?;

    if bots.is_empty() {
        queue!(
            out,
            cursor::MoveTo(0, 5),
            SetForegroundColor(Color::DarkGrey),
            Print("  no bots — is `quant serve` running, and QUANT_TOKEN set?"),
            ResetColor,
        )
        .map_err(oops)?;
    }

    for (i, b) in bots.iter().enumerate() {
        let row = 4 + i as u16;
        if row >= h.saturating_sub(2) {
            break; // don't scroll past the footer
        }
        let target = b
            .last_target
            .map(|t| format!("{t:.2}"))
            .unwrap_or_else(|| "—".into());
        let line = format!(
            "  {:<16} {:<10} {:<9} {:>7} {:<14}",
            trunc(&b.name, 16),
            trunc(&b.instrument, 10),
            trunc(&b.state, 9),
            target,
            trunc(&b.position, 14),
        );
        queue!(out, cursor::MoveTo(0, row)).map_err(oops)?;
        if i == sel {
            queue!(
                out,
                SetAttribute(Attribute::Reverse),
                Print(line),
                SetAttribute(Attribute::Reset)
            )
            .map_err(oops)?;
        } else {
            queue!(
                out,
                SetForegroundColor(state_color(&b.state)),
                Print(line),
                ResetColor
            )
            .map_err(oops)?;
        }
    }

    // Footer: last status, then the keymap on the bottom line.
    queue!(
        out,
        cursor::MoveTo(0, h.saturating_sub(2)),
        SetForegroundColor(Color::DarkGrey),
        Print(format!("  {}", trunc(footer, 76))),
        ResetColor,
        cursor::MoveTo(0, h.saturating_sub(1)),
        SetAttribute(Attribute::Reverse),
        Print(" ↑/↓ select   p pause   u resume   r refresh   q quit "),
        SetAttribute(Attribute::Reset),
    )
    .map_err(oops)?;

    out.flush().map_err(oops)?;
    Ok(())
}

/// A colour for a bot state, so the eye finds a stopped or failed bot fast.
fn state_color(state: &str) -> Color {
    match state {
        "RUNNING" => Color::Green,
        "PAUSED" | "WARMING" => Color::Yellow,
        "FAILED" | "REJECTED" => Color::Red,
        "STOPPED" | "FLATTENING" => Color::DarkGrey,
        _ => Color::Reset,
    }
}

fn dashed(s: &str) -> &str {
    if s.is_empty() {
        "—"
    } else {
        s
    }
}

/// Truncate to `n` display columns, marking a cut with `…`.
fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression test: `Client` used to build with `reqwest::Client::new()`,
    /// no timeout. `snapshot()` runs at the top of every loop iteration in
    /// `run()`, BEFORE the key-handling code that recognizes `q`/Ctrl+C, so a
    /// hung/stalled `serve` left no in-app way to quit. A stalled response
    /// must now fail within the client's own timeout, not hang forever.
    #[tokio::test]
    async fn a_stalled_server_times_out_rather_than_hanging_forever() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
            .mount(&server)
            .await;

        // The explicit URL wins the endpoint resolution, pointing the client at
        // the stalling mock regardless of env/session.
        let client = Client::resolve(Some(&server.uri()));
        let started = std::time::Instant::now();
        let result = client.snapshot().await;
        let elapsed = started.elapsed();

        assert!(
            result.is_err(),
            "a stalled response must surface as an error"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "must fail well before the 30s stall completes, got {elapsed:?}"
        );
    }

    #[test]
    fn trunc_keeps_short_strings_and_marks_long_ones() {
        assert_eq!(trunc("btc", 10), "btc");
        assert_eq!(trunc("a-very-long-name", 6), "a-ver…");
        assert_eq!(trunc("exact6", 6), "exact6");
    }

    #[test]
    fn dashed_shows_an_em_dash_for_empty() {
        assert_eq!(dashed(""), "—");
        assert_eq!(dashed("100"), "100");
    }

    #[test]
    fn state_colour_flags_trouble_and_health() {
        assert_eq!(state_color("RUNNING"), Color::Green);
        assert_eq!(state_color("FAILED"), Color::Red);
        assert_eq!(state_color("PAUSED"), Color::Yellow);
        assert_eq!(state_color("whatever"), Color::Reset);
    }

    #[test]
    fn a_loose_bot_payload_parses_with_missing_fields() {
        let b: Bot = serde_json::from_value(serde_json::json!({ "name": "btc" })).unwrap();
        assert_eq!(b.name, "btc");
        assert_eq!(b.last_target, None);
        assert!(b.state.is_empty());
    }
}
