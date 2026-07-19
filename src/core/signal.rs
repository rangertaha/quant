//! Named signal streams — anything that influences a decision but is not a bar.
//!
//! Funding rates, sentiment scores, on-chain metrics, an inbound webhook, or a
//! value published by another bot. They enter the event loop as events, so they
//! are logged, ordered and replayable exactly like market data.
//!
//! The whole module exists to protect one property: **a backtest must not see a
//! value before it could actually have been known.** Everything else here is in
//! service of that.

use std::fmt;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::core::error::{Error, Result};

// ---------------------------------------------------------------------------
// Name
// ---------------------------------------------------------------------------

/// A signal's identity, e.g. `funding_rate`.
///
/// A newtype rather than a `String` for the same reason `Symbol` is: a signal
/// name and a bot name and an instrument are all `String` underneath, and
/// passing one where another belongs should not compile.
///
/// Names are restricted to lowercase alphanumerics and `_`. That is not
/// fussiness — signal names become **directory names** in the Parquet catalog
/// and column names in DataFusion queries. A name containing `/` or `..` would
/// write outside the catalog root, and one containing a space or a quote would
/// need escaping at every SQL call site. Rejecting them here means no other
/// layer has to think about it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SignalName(String);

impl SignalName {
    pub fn new(s: impl Into<String>) -> Result<Self> {
        let s = s.into();
        if s.is_empty() || s.len() > 64 {
            return Err(Error::InvalidSignalName(s));
        }
        // Leading digit rejected so a name is always a valid SQL identifier.
        if s.starts_with(|c: char| c.is_ascii_digit()) {
            return Err(Error::InvalidSignalName(s));
        }
        if !s
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            return Err(Error::InvalidSignalName(s));
        }
        Ok(SignalName(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SignalName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// What a signal carries.
///
/// Two kinds, deliberately, and no more. A float covers every measurement
/// (funding rate, sentiment score, gas price); a short text covers every
/// regime label (`risk_on`, `halted`). Adding a JSON variant would let a
/// source hand a bot an arbitrary document, which cannot be stored in a
/// columnar catalog or compared for staleness without a schema nobody declared.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignalDatum {
    Float(f64),
    Text(String),
}

impl SignalDatum {
    pub fn kind(&self) -> SignalKind {
        match self {
            SignalDatum::Float(_) => SignalKind::Float,
            SignalDatum::Text(_) => SignalKind::Text,
        }
    }

    pub fn as_float(&self) -> Option<f64> {
        match self {
            SignalDatum::Float(v) => Some(*v),
            SignalDatum::Text(_) => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            SignalDatum::Text(s) => Some(s),
            SignalDatum::Float(_) => None,
        }
    }
}

/// The type a signal is declared to carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignalKind {
    Float,
    Text,
}

impl SignalKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            SignalKind::Float => "float",
            SignalKind::Text => "text",
        }
    }
}

impl fmt::Display for SignalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SignalKind {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "float" => Ok(SignalKind::Float),
            "text" => Ok(SignalKind::Text),
            other => Err(Error::InvalidSignalName(other.to_string())),
        }
    }
}

/// One observation of a signal.
///
/// **Two timestamps, and the distinction is the entire point.**
///
/// | Field | Meaning |
/// |---|---|
/// | `ts_event` | what the value refers to |
/// | `ts_available` | when it could actually have been known |
///
/// A funding rate *for* 08:00 that the venue publishes at 08:05 has
/// `ts_event = 08:00` and `ts_available = 08:05`. A backtest stepping through
/// 08:00 must not see it; at 08:05 it may. Collapsing these into one field
/// yields a backtest that trades on figures published hours later — which
/// produces excellent reported performance, no live performance, and is
/// nearly invisible once introduced because nothing about the result *looks*
/// wrong.
///
/// This is why the ordering timestamp of a `Signal` event is `ts_available`
/// and never `ts_event`. See `Event::ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignalValue {
    pub name: SignalName,
    /// What the value refers to.
    pub ts_event: DateTime<Utc>,
    /// When it could have been known — **the event timestamp**.
    pub ts_available: DateTime<Utc>,
    pub value: SignalDatum,
}

impl SignalValue {
    /// Build a value, rejecting one that could not have been known when it
    /// claims to have been.
    ///
    /// `ts_available < ts_event` means the value was knowable before the thing
    /// it describes happened. That is lookahead by construction, and no
    /// downstream filter can repair it — a point-in-time read keyed on
    /// `ts_available` would faithfully serve a value from the future. So it is
    /// refused at the only place it can be: the constructor. There is no way
    /// to build a `SignalValue` that bypasses this.
    pub fn new(
        name: SignalName,
        ts_event: DateTime<Utc>,
        ts_available: DateTime<Utc>,
        value: SignalDatum,
    ) -> Result<Self> {
        if ts_available < ts_event {
            return Err(Error::SignalLookahead {
                name: name.to_string(),
                ts_event,
                ts_available,
            });
        }
        if let SignalDatum::Float(v) = value {
            // NaN compares false against everything, so a downstream threshold
            // test on it silently takes the else-branch forever. Refuse it here
            // rather than let a bot act on a comparison that cannot be true.
            if !v.is_finite() {
                return Err(Error::BadSignalValue {
                    name: name.to_string(),
                    reason: "non-finite float".into(),
                });
            }
        }
        Ok(SignalValue {
            name,
            ts_event,
            ts_available,
            value,
        })
    }

    /// A value known at the instant it refers to — a live reading with no
    /// publication lag, and the common case for a bot-published signal.
    pub fn immediate(name: SignalName, ts: DateTime<Utc>, value: SignalDatum) -> Result<Self> {
        Self::new(name, ts, ts, value)
    }

    /// How late the value was relative to what it describes.
    pub fn publication_lag(&self) -> Duration {
        self.ts_available - self.ts_event
    }

    /// Whether this value is still usable at `now`, given a freshness budget.
    ///
    /// Measured from `ts_event`, not `ts_available`: a funding rate *for* six
    /// hours ago is six hours stale regardless of when it was published. Using
    /// `ts_available` would let a source refresh a stale figure into looking
    /// fresh simply by re-publishing it.
    pub fn is_fresh_at(&self, now: DateTime<Utc>, budget: Duration) -> bool {
        now - self.ts_event <= budget
    }
}

// ---------------------------------------------------------------------------
// Specs
// ---------------------------------------------------------------------------

/// What a `SignalSource` promises to produce.
///
/// Declared up front so a bot subscribing to a signal can be validated at
/// submission — unknown name, wrong type, or no recorded history are all
/// caught before the bot ever sees a bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalSpec {
    pub name: SignalName,
    pub kind: SignalKind,
    /// How old a value may be before it counts as stale (`DATA.SIGNAL_STALE`).
    ///
    /// There is no default. A source author must state how long its value
    /// remains meaningful, because only they know: a funding rate is good for
    /// hours, an order-book imbalance for seconds. A system-wide default would
    /// be wrong for both and silently so.
    pub max_staleness: Duration,
}

impl SignalSpec {
    pub fn new(name: impl Into<String>, kind: SignalKind, max_staleness: Duration) -> Result<Self> {
        Ok(SignalSpec {
            name: SignalName::new(name)?,
            kind,
            max_staleness,
        })
    }

    pub fn float(name: impl Into<String>, max_staleness: Duration) -> Result<Self> {
        Self::new(name, SignalKind::Float, max_staleness)
    }

    pub fn text(name: impl Into<String>, max_staleness: Duration) -> Result<Self> {
        Self::new(name, SignalKind::Text, max_staleness)
    }

    /// Whether a value matches what this spec declared.
    pub fn accepts(&self, value: &SignalValue) -> bool {
        value.name == self.name && value.value.kind() == self.kind
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).single().unwrap()
    }

    fn name() -> SignalName {
        SignalName::new("funding_rate").unwrap()
    }

    #[test]
    fn names_are_restricted_to_safe_identifiers() {
        assert!(SignalName::new("funding_rate").is_ok());
        assert!(SignalName::new("fg_index_2").is_ok());

        // Each of these would escape the catalog root or break a SQL query.
        assert!(SignalName::new("../../etc/passwd").is_err(), "traversal");
        assert!(SignalName::new("funding/rate").is_err(), "path separator");
        assert!(SignalName::new("funding rate").is_err(), "space");
        assert!(SignalName::new("Funding").is_err(), "uppercase");
        assert!(SignalName::new("2fast").is_err(), "leading digit");
        assert!(SignalName::new("").is_err(), "empty");
    }

    /// The invariant the honesty of every backtest rests on.
    #[test]
    fn a_value_knowable_before_it_happened_is_refused() {
        let err = SignalValue::new(name(), t(1_000), t(900), SignalDatum::Float(0.01))
            .expect_err("must be refused");
        assert!(err.to_string().contains("SIGNAL_LOOKAHEAD"), "{err}");
        assert_eq!(err.code(), "DATA.BAD_SIGNAL");
    }

    #[test]
    fn publication_lag_is_allowed_and_recorded() {
        // A rate for 08:00 published at 08:05 is normal, not an error.
        let v = SignalValue::new(name(), t(1_000), t(1_300), SignalDatum::Float(0.01)).unwrap();
        assert_eq!(v.publication_lag(), Duration::seconds(300));
    }

    #[test]
    fn a_value_known_exactly_when_it_happened_is_allowed() {
        let v = SignalValue::immediate(name(), t(1_000), SignalDatum::Float(0.01)).unwrap();
        assert_eq!(v.publication_lag(), Duration::zero());
    }

    /// NaN passes every comparison as false, so a bot thresholding on it would
    /// take the else-branch forever without any error being raised.
    #[test]
    fn a_non_finite_float_is_refused() {
        assert!(SignalValue::new(name(), t(1), t(1), SignalDatum::Float(f64::NAN)).is_err());
        assert!(SignalValue::new(name(), t(1), t(1), SignalDatum::Float(f64::INFINITY)).is_err());
    }

    /// Staleness is measured from what the value describes, so re-publishing
    /// an old figure cannot launder it into looking fresh.
    #[test]
    fn republishing_does_not_refresh_a_stale_value() {
        let budget = Duration::hours(1);
        // Refers to t=0, but was only published at t=2h.
        let v = SignalValue::new(name(), t(0), t(7_200), SignalDatum::Float(0.01)).unwrap();
        assert!(
            !v.is_fresh_at(t(7_200), budget),
            "two hours old at publication is still two hours old"
        );
    }

    #[test]
    fn freshness_is_bounded_by_the_declared_budget() {
        let budget = Duration::hours(1);
        let v = SignalValue::immediate(name(), t(0), SignalDatum::Float(0.01)).unwrap();
        assert!(v.is_fresh_at(t(3_600), budget), "exactly at the budget");
        assert!(!v.is_fresh_at(t(3_601), budget), "one second past it");
    }

    #[test]
    fn a_spec_rejects_a_value_of_the_wrong_type() {
        let spec = SignalSpec::float("funding_rate", Duration::hours(8)).unwrap();
        let good = SignalValue::immediate(name(), t(0), SignalDatum::Float(0.01)).unwrap();
        let bad =
            SignalValue::immediate(name(), t(0), SignalDatum::Text("risk_on".into())).unwrap();

        assert!(spec.accepts(&good));
        assert!(!spec.accepts(&bad), "declared float, produced text");
    }

    #[test]
    fn a_spec_rejects_a_value_for_another_signal() {
        let spec = SignalSpec::float("funding_rate", Duration::hours(8)).unwrap();
        let other = SignalValue::immediate(
            SignalName::new("fear_greed").unwrap(),
            t(0),
            SignalDatum::Float(50.0),
        )
        .unwrap();
        assert!(!spec.accepts(&other));
    }
}
