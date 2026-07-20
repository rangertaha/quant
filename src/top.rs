//! `quant top` — a live terminal monitor for a running `quant serve`.
//!
//! The first CLI subcommand that acts as a *client* of the control plane: it
//! polls the same REST endpoints the dashboard uses (`/bots`, `/account`,
//! `/jobs`) and repaints a compact status board on an interval, the way Unix
//! `top` does for processes. It is strictly read-only — it never mutates
//! trading state, so it is safe to leave running against a live server.
//!
//! Zero new dependencies by design: `reqwest` is already in the tree and the
//! board is drawn with ANSI escapes, so this adds nothing to `Cargo.lock`.
//! Colour is suppressed when stdout is not a terminal, so `--once` piped into a
//! file or a CI log stays plain text.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use anyhow::{anyhow, bail};
use chrono::Utc;
use serde::de::DeserializeOwned;
use serde::Deserialize;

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
}

// --- entry point ------------------------------------------------------------

/// Run the monitor. With `once`, render a single frame and exit (for scripts
/// and CI); otherwise repaint every `interval` seconds until Ctrl-C.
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

    if once {
        // `{e:#}` flattens anyhow's source chain into the message so the real
        // cause (a 401 hint, a connection-refused) survives — main.rs prints
        // only the top-level Display, not the chain.
        let snap = client
            .snapshot()
            .await
            .map_err(|e| Error::Other(anyhow!("quant top [{base}]: {e:#}")))?;
        print!("{}", render(&snap, color, &base, &now_str()));
        return Ok(());
    }

    let mut out = std::io::stdout();
    let period = Duration::from_secs_f64(interval.max(MIN_INTERVAL));
    // Hide the cursor and clear once; each frame then homes the cursor and
    // clears to end, which repaints without the whole-screen flicker of a
    // clear-every-frame loop.
    let _ = write!(out, "\x1b[?25l\x1b[2J");
    let _ = out.flush();

    loop {
        let frame = match client.snapshot().await {
            Ok(snap) => {
                let mut f = render(&snap, color, &base, &now_str());
                f.push_str(&paint(
                    &format!("\n refresh {:.1}s · ctrl-c to quit", period.as_secs_f64()),
                    "2",
                    color,
                ));
                f.push('\n');
                f
            }
            Err(e) => render_disconnected(&base, &e, color),
        };
        let _ = write!(out, "\x1b[H{frame}\x1b[J");
        let _ = out.flush();

        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = tokio::time::sleep(period) => {}
        }
    }

    // Restore the cursor and leave the last frame on screen.
    let _ = writeln!(out, "\x1b[?25h");
    let _ = out.flush();
    Ok(())
}

fn now_str() -> String {
    Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string()
}

// --- rendering (pure; unit-tested) ------------------------------------------

fn render(s: &Snapshot, color: bool, base: &str, now: &str) -> String {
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
    for b in &s.bots {
        let target = b
            .last_target
            .map(|t| format!("{t:.3}"))
            .unwrap_or_else(|| "—".into());
        o.push_str(&format!(
            " {}{}{}{}{}{}\n",
            pad(&b.name, 14),
            paint(&pad(&b.state, 10), bot_state_color(&b.state), color),
            pad(&b.instrument, 14),
            rpad(&dash(&b.position), 12),
            rpad(&dash(&b.sleeve), 9),
            rpad(&target, 9),
        ));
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
    let mut o = String::new();
    o.push_str(&format!(
        " {}  {}\n\n",
        paint("quant top", "36;1", color),
        paint(base, "2", color),
    ));
    o.push_str(&format!(
        " {}  {}\n",
        paint("● disconnected", "31;1", color),
        paint(&format!("— {err:#}"), "2", color),
    ));
    o.push_str(&paint("\n retrying… · ctrl-c to quit\n", "2", color));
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
        let out = render(&sample(), false, "http://x", "NOW");
        assert!(
            !out.contains('\x1b'),
            "color=false must emit no ANSI escapes"
        );
    }

    #[test]
    fn color_render_has_escape_codes() {
        let out = render(&sample(), true, "http://x", "NOW");
        assert!(out.contains('\x1b'));
    }

    #[test]
    fn render_shows_bots_jobs_and_target() {
        let out = render(&sample(), false, "http://x", "NOW");
        assert!(out.contains("sma-btc"));
        assert!(out.contains("RUNNING"));
        assert!(out.contains("mr-eth"));
        assert!(out.contains("0.620"), "last_target rendered to 3dp");
        assert!(out.contains("bt_1234"));
        assert!(out.contains("scanning bars"));
        assert!(out.contains('#'), "a running job draws a progress bar");
    }

    #[test]
    fn missing_target_renders_a_dash() {
        // mr-eth has last_target: None.
        let out = render(&sample(), false, "http://x", "NOW");
        assert!(out.contains('—'));
    }

    #[test]
    fn kill_switch_engaged_is_shouted() {
        let mut s = sample();
        s.account.kill_switch = true;
        let out = render(&s, false, "http://x", "NOW");
        assert!(out.contains("KILL SWITCH ENGAGED"));
        assert!(!out.contains("kill switch off"));
    }

    #[test]
    fn kill_switch_off_by_default() {
        let out = render(&sample(), false, "http://x", "NOW");
        assert!(out.contains("kill switch off"));
    }

    #[test]
    fn empty_state_is_honest() {
        let s = Snapshot {
            bots: vec![],
            account: Account::default(),
            jobs: vec![],
        };
        let out = render(&s, false, "http://x", "NOW");
        assert!(out.contains("(no bots supervised)"));
        // Empty account fields fall back to a dash, not blank columns.
        assert!(out.contains('—'));
    }

    #[test]
    fn bar_endpoints_and_midpoint() {
        assert!(bar(0.0, 10).starts_with("[··········]"));
        assert!(bar(1.0, 10).starts_with("[##########]"));
        assert!(bar(0.0, 10).contains("0%"));
        assert!(bar(1.0, 10).contains("100%"));
        // Fraction is clamped, never panics or overflows the bar.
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
    fn pad_fills_to_width_and_alignment() {
        assert_eq!(pad("ab", 4), "ab  ");
        assert_eq!(rpad("ab", 4), "  ab");
    }

    #[test]
    fn state_colors_are_distinct() {
        assert_eq!(bot_state_color("RUNNING"), "32");
        assert_eq!(bot_state_color("PAUSED"), "33");
        assert_eq!(bot_state_color("KILLED"), "31");
        assert_eq!(bot_state_color("something-else"), "2");
        assert_eq!(job_state_color("Running"), "36");
        assert_eq!(job_state_color("Failed"), "31");
    }

    #[test]
    fn wire_types_tolerate_missing_fields() {
        // A server response missing fields this view does not require must still
        // deserialize — that is the forward-compat contract.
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
}
