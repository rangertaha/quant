//! `verify-parity`: did the same script make the same decisions?
//!
//! The central claim of this design is "same code, three modes". `quant
//! compare` measures outcomes — slippage, P&L — and cannot detect the failure
//! that actually matters: identical inputs producing DIFFERENT DECISIONS in
//! live than in replay. An unverifiable principle is not a principle, so this
//! diffs the decision traces directly.

use chrono::{DateTime, Utc};

use crate::backtest::Decision;

/// Where two traces disagree.
#[derive(Debug, Clone, PartialEq)]
pub struct Divergence {
    pub index: usize,
    pub at: Option<DateTime<Utc>>,
    pub live: Option<f64>,
    pub replay: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParityReport {
    pub decisions: usize,
    pub divergences: Vec<Divergence>,
}

impl ParityReport {
    pub fn is_identical(&self) -> bool {
        self.divergences.is_empty()
    }
}

/// Compare two decision traces position by position.
///
/// Equality is **exact**. Targets are produced by identical arithmetic in both
/// paths, so a tolerance would permit precisely the drift this exists to catch.
pub fn compare(live: &[Decision], replay: &[Decision]) -> ParityReport {
    let mut divergences = Vec::new();
    let n = live.len().max(replay.len());

    for i in 0..n {
        match (live.get(i), replay.get(i)) {
            (Some(a), Some(b)) if a == b => {}
            (a, b) => divergences.push(Divergence {
                index: i,
                at: a.map(|d| d.bar_close).or_else(|| b.map(|d| d.bar_close)),
                live: a.map(|d| d.target),
                replay: b.map(|d| d.target),
            }),
        }
    }

    ParityReport {
        decisions: live.len(),
        divergences,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn d(secs: i64, target: f64) -> Decision {
        Decision {
            bar_close: Utc.timestamp_opt(secs, 0).unwrap(),
            target,
        }
    }

    #[test]
    fn identical_traces_report_no_divergence() {
        let t = vec![d(100, 1.0), d(200, 0.0), d(300, 1.0)];
        let r = compare(&t, &t.clone());
        assert!(r.is_identical());
        assert_eq!(r.decisions, 3);
    }

    #[test]
    fn a_different_target_is_caught() {
        let live = vec![d(100, 1.0), d(200, 0.0)];
        let replay = vec![d(100, 1.0), d(200, 1.0)];
        let r = compare(&live, &replay);
        assert!(!r.is_identical());
        assert_eq!(r.divergences.len(), 1);
        assert_eq!(r.divergences[0].index, 1);
        assert_eq!(r.divergences[0].live, Some(0.0));
        assert_eq!(r.divergences[0].replay, Some(1.0));
    }

    /// A decision at a different *time* is a divergence even when the target
    /// matches — a strategy acting one bar early is not the same strategy.
    #[test]
    fn a_shifted_timestamp_is_a_divergence() {
        let live = vec![d(100, 1.0)];
        let replay = vec![d(160, 1.0)];
        assert!(!compare(&live, &replay).is_identical());
    }

    #[test]
    fn a_missing_trailing_decision_is_caught() {
        let live = vec![d(100, 1.0), d(200, 0.0)];
        let replay = vec![d(100, 1.0)];
        let r = compare(&live, &replay);
        assert_eq!(r.divergences.len(), 1);
        assert_eq!(r.divergences[0].replay, None);
    }

    #[test]
    fn an_extra_replay_decision_is_caught() {
        let live = vec![d(100, 1.0)];
        let replay = vec![d(100, 1.0), d(200, 0.0)];
        let r = compare(&live, &replay);
        assert_eq!(r.divergences.len(), 1);
        assert_eq!(r.divergences[0].live, None);
    }

    /// No tolerance. Both paths run identical arithmetic; anything looser
    /// would hide the drift this exists to detect.
    #[test]
    fn comparison_is_exact_not_approximate() {
        let live = vec![d(100, 1.0)];
        let replay = vec![d(100, 1.0 + f64::EPSILON)];
        assert!(!compare(&live, &replay).is_identical());
    }
}
