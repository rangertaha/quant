//! Severity: the alerting policy attached to a status code.
//!
//! docs/reference/status-codes.md makes one demand of alerting — it is a **lookup on the
//! code, never a regex on the message**. `VENUE.UNAVAILABLE` retries silently;
//! `RISK.DAILY_LOSS_HALT` reaches your phone. That decision is made once, here,
//! so no call site re-derives it and no two call sites disagree.
//!
//! A status code is a string because it must travel through the event log, the
//! HTTP surface, and a notifier without any of them depending on the `Error`
//! enum. So severity is keyed on the string too, and works for a code that was
//! never an `Error` — `RISK.DAILY_LOSS_HALT` is emitted as an event, not
//! returned as one.

use serde::{Deserialize, Serialize};

/// How loudly a status code should be surfaced.
///
/// Ordered: `Info < Warn < Error < Critical`. That ordering is the routing
/// mechanism — a notifier configured at `Error` sees `Error` and `Critical`
/// and nothing below. Deriving `Ord` from declaration order is deliberate;
/// reordering these variants would silently reorder every routing threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Normal operation worth recording. A fill, a bot pausing on command.
    Info,
    /// Something to look at, not to wake up for. A retryable venue blip, a
    /// submission rejected at validation, a stale signal.
    Warn,
    /// A genuine failure that did not threaten capital. A script runtime error,
    /// an internal fault.
    Error,
    /// Wakes a human. Capital or correctness is at risk: a daily-loss halt, a
    /// reconciliation mismatch, a snapshot that disagrees with replay.
    Critical,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warn => "warn",
            Severity::Error => "error",
            Severity::Critical => "critical",
        }
    }
}

impl std::fmt::Display for Severity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Severity {
    type Err = crate::client::Error;
    /// Parse a case-insensitive severity name (the `[notifier].threshold`
    /// config value). An unknown name is a validation error, not a silent
    /// default, so a typo does not quietly widen or narrow alerting.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "info" => Ok(Severity::Info),
            "warn" => Ok(Severity::Warn),
            "error" => Ok(Severity::Error),
            "critical" => Ok(Severity::Critical),
            other => Err(crate::client::Error::Other(anyhow::anyhow!(
                "unknown severity '{other}' (expected info|warn|error|critical)"
            ))),
        }
    }
}

/// The severity of a status code.
///
/// The most specific codes are named individually; everything else falls back
/// to a per-family default. A code that reaches the fallback is not a bug — a
/// new `VENUE.*` code should alert like a venue failure until someone decides
/// otherwise. What must never happen is silence: an unknown code defaults to
/// `Warn`, never `Info`, so a failure mode nobody classified is still seen.
pub fn severity_of(code: &str) -> Severity {
    // Specific codes whose severity is not their family's default. These are
    // the ones docs/reference/status-codes.md calls out by name.
    match code {
        // Capital or correctness at risk — these page.
        "RISK.DAILY_LOSS_HALT"
        | "RISK.KILL_SWITCH"
        | "RISK.UNVALUABLE_MARK"
        | "VENUE.RECONCILE_MISMATCH"
        | "VENUE.AUTH_FAILED"
        | "DATA.SNAPSHOT_MISMATCH"
        | "DATA.PARITY_DIVERGENCE"
        | "LIVE.KILL_SWITCH_ENGAGED" => return Severity::Critical,

        // Retryable venue conditions — noisy and self-healing, kept quiet.
        "VENUE.UNAVAILABLE" | "VENUE.RATE_LIMITED" => return Severity::Warn,

        // A duplicate command is the idempotency layer working, not a fault.
        "COMMAND.DUPLICATE" => return Severity::Info,

        _ => {}
    }

    // Family defaults.
    match code.split('.').next().unwrap_or("") {
        // Validation is submission-time: the user sees it, it does not page.
        "VALIDATION" => Severity::Warn,
        // A risk refusal that is not a halt is still worth an alert.
        "RISK" => Severity::Error,
        // Live-trading faults default high — this is the money path.
        "LIVE" => Severity::Critical,
        // Venue and data faults that were not classified above.
        "VENUE" | "DATA" => Severity::Error,
        "SCRIPT" | "JOB" | "COMMAND" | "INTERNAL" => Severity::Error,
        // Anything unclassified is surfaced, never swallowed.
        _ => Severity::Warn,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_is_ordered_for_threshold_routing() {
        assert!(Severity::Info < Severity::Warn);
        assert!(Severity::Warn < Severity::Error);
        assert!(Severity::Error < Severity::Critical);
    }

    /// The two examples docs/reference/status-codes.md uses to define the policy.
    #[test]
    fn a_daily_loss_halt_pages_and_an_unavailable_venue_does_not() {
        assert_eq!(severity_of("RISK.DAILY_LOSS_HALT"), Severity::Critical);
        assert_eq!(severity_of("VENUE.UNAVAILABLE"), Severity::Warn);
    }

    #[test]
    fn live_trading_faults_default_critical() {
        // An unclassified LIVE.* code still pages — the money path fails loud.
        assert_eq!(severity_of("LIVE.SOME_NEW_FAULT"), Severity::Critical);
    }

    #[test]
    fn validation_stays_quiet() {
        assert_eq!(severity_of("VALIDATION.UNKNOWN_SIGNAL"), Severity::Warn);
    }

    /// An unclassified code must never be silent.
    #[test]
    fn an_unknown_code_defaults_to_warn_not_info() {
        assert_eq!(severity_of("SOMETHING.NOBODY.CLASSIFIED"), Severity::Warn);
        assert_ne!(severity_of("WAT"), Severity::Info);
    }
}
