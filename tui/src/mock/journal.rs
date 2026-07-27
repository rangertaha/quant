//! The mock's log — the half of this tool that is not about serving JSON.
//!
//! Two streams share it on purpose. **Requests** show what the console asked
//! for and what it got back, which is the fastest way to tell a widget that
//! renders nothing from a widget that never fetched. **Engine events** —
//! proposals, fills, gate rejections, reconnects — are synthesized alongside the
//! world's own state changes, so the log a developer watches describes the data
//! the console is drawing rather than being unrelated noise.
//!
//! Everything written here is also kept in a bounded ring and served on
//! `GET /logs`, so the same stream is readable from inside the console instead
//! of only in the terminal the mock was started in.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::sync::Mutex;

use serde_json::Value;

/// How many entries `GET /logs` can return. Bounded because the mock is meant
/// to be left running for a day of console work.
const KEEP: usize = 500;

/// Severity, in the console's own vocabulary so a log line and a `/notify`
/// alert are graded on one scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }

    /// The SGR colour for a terminal that wants one.
    fn colour(self) -> &'static str {
        match self {
            Level::Debug => "\x1b[2m",  // dim
            Level::Info => "\x1b[32m",  // green
            Level::Warn => "\x1b[33m",  // yellow
            Level::Error => "\x1b[31m", // red
        }
    }

    /// Parse the severity words the console's `/notify` sends.
    pub fn from_severity(s: &str) -> Level {
        match s {
            "low" => Level::Debug,
            "mid" => Level::Info,
            "high" => Level::Warn,
            "critical" => Level::Error,
            _ => Level::Info,
        }
    }
}

/// One logged line.
struct Entry {
    seq: u64,
    ts: String,
    level: Level,
    target: String,
    message: String,
}

struct Inner {
    file: Option<File>,
    ring: VecDeque<Entry>,
    seq: u64,
}

/// The log sink. Shared by the request handler and the world ticker, so it
/// takes `&self` and locks internally rather than being threaded through as
/// `&mut`.
pub struct Journal {
    inner: Mutex<Inner>,
    /// Suppress the terminal stream (the file and `/logs` still get everything).
    quiet: bool,
    colour: bool,
}

impl Journal {
    pub fn new(file: Option<File>, quiet: bool) -> Journal {
        Journal {
            inner: Mutex::new(Inner {
                file,
                ring: VecDeque::new(),
                seq: 0,
            }),
            quiet,
            colour: colour_wanted(),
        }
    }

    /// Record one line: to the terminal, to the log file, and to the ring that
    /// `GET /logs` serves.
    pub fn log(&self, level: Level, target: &str, message: impl Into<String>) {
        let message = message.into();
        let ts = chrono::Local::now().format("%H:%M:%S%.3f").to_string();
        let mut inner = match self.inner.lock() {
            Ok(g) => g,
            // A panic in another thread poisoned the lock. Logging is not worth
            // taking the process down over — take the data and carry on.
            Err(poisoned) => poisoned.into_inner(),
        };
        inner.seq += 1;
        let seq = inner.seq;

        if !self.quiet {
            let out = std::io::stdout();
            let mut out = out.lock();
            let _ = if self.colour {
                writeln!(
                    out,
                    "\x1b[2m{ts}\x1b[0m {}{:<5}\x1b[0m \x1b[36m{target:<14}\x1b[0m {message}",
                    level.colour(),
                    level.as_str()
                )
            } else {
                writeln!(out, "{ts} {:<5} {target:<14} {message}", level.as_str())
            };
        }
        if let Some(f) = inner.file.as_mut() {
            // The file is a convenience, not a guarantee; a full disk should not
            // stop the mock serving.
            let _ = writeln!(f, "{ts} {:<5} {target:<14} {message}", level.as_str());
        }

        inner.ring.push_back(Entry {
            seq,
            ts,
            level,
            target: target.to_string(),
            message,
        });
        while inner.ring.len() > KEEP {
            inner.ring.pop_front();
        }
    }

    /// The ring as `GET /logs` serves it: newest first, so a grid widget shows
    /// the most recent line at the top without having to sort.
    pub fn entries_json(&self) -> Value {
        let inner = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let logs: Vec<Value> = inner
            .ring
            .iter()
            .rev()
            .map(|e| {
                serde_json::json!({
                    "seq": e.seq,
                    "ts": e.ts,
                    "level": e.level.as_str(),
                    "target": e.target,
                    "message": e.message,
                })
            })
            .collect();
        serde_json::json!({ "logs": logs })
    }
}

/// Colour when writing to a terminal and the operator has not asked otherwise.
/// `NO_COLOR` is the cross-tool convention (no-color.org); honouring it costs a
/// line and means the mock's output pipes cleanly into a file or a pager.
fn colour_wanted() -> bool {
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    is_terminal()
}

#[cfg(unix)]
fn is_terminal() -> bool {
    // SAFETY: `isatty` reads only the descriptor's kind; fd 1 is valid for the
    // life of the process.
    unsafe { libc::isatty(libc::STDOUT_FILENO) == 1 }
}

#[cfg(not(unix))]
fn is_terminal() -> bool {
    // Without a uniform way to ask, assume a pipe: plain text is always
    // readable, escape codes in a redirected file are not.
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_come_back_newest_first_and_are_bounded() {
        let j = Journal::new(None, true);
        for i in 0..(KEEP + 10) {
            j.log(Level::Info, "test", format!("line {i}"));
        }
        let v = j.entries_json();
        let logs = v["logs"].as_array().expect("logs array");
        assert_eq!(logs.len(), KEEP, "the ring is bounded");
        assert_eq!(
            logs[0]["message"], "line 509",
            "newest first, so a grid shows it at the top"
        );
        // The oldest lines fell off the front rather than the newest being
        // dropped — a log that stops updating is worse than one that forgets.
        assert_eq!(logs[KEEP - 1]["message"], "line 10");
    }

    #[test]
    fn entries_carry_what_a_grid_widget_needs_to_render_them() {
        let j = Journal::new(None, true);
        j.log(Level::Warn, "engine.gate", "rejected: exposure cap");
        let v = j.entries_json();
        let e = &v["logs"][0];
        assert_eq!(e["level"], "WARN");
        assert_eq!(e["target"], "engine.gate");
        assert_eq!(e["message"], "rejected: exposure cap");
        assert!(e["seq"].is_u64(), "a stable key for the row");
        assert!(e["ts"].is_string());
    }

    #[test]
    fn notify_severities_map_onto_levels() {
        assert_eq!(Level::from_severity("low"), Level::Debug);
        assert_eq!(Level::from_severity("mid"), Level::Info);
        assert_eq!(Level::from_severity("high"), Level::Warn);
        assert_eq!(Level::from_severity("critical"), Level::Error);
        // An unknown word is logged, not dropped.
        assert_eq!(Level::from_severity("banana"), Level::Info);
    }
}
