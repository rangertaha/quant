//! Typed errors, each mapping to a stable status code — the same vocabulary the
//! server uses, because this module is a copy of the server's.
//!
//! TEACHES (Rust): `thiserror` derives `std::error::Error` and `Display` from
//! attributes. Errors are *values* with a type, not strings — which is what
//! lets a caller decide that `VENUE.RATE_LIMITED` should be retried while
//! `VENUE.INSUFFICIENT_FUNDS` should not. A `String` error cannot carry that.

use chrono::{DateTime, Utc};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not a valid instrument: {0} (expected e.g. BTC-USD)")]
    InvalidSymbol(String),

    #[error("not a valid currency: {0} (expected an alphanumeric code, e.g. USD, BTC)")]
    InvalidCurrency(String),

    #[error("unknown venue: {0}")]
    UnknownVenue(String),

    #[error("unknown timeframe: {0} (try 1m, 5m, 15m, 1h, 6h, 1d)")]
    UnknownTimeframe(String),

    #[error("empty time range: {start} .. {end}")]
    EmptyRange {
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    },

    #[error("venue {venue} does not offer timeframe {timeframe}")]
    UnsupportedTimeframe { venue: String, timeframe: String },

    #[error("venue unavailable: {0}")]
    VenueUnavailable(String),

    #[error("venue rate limited")]
    VenueRateLimited,

    #[error("venue returned {status}: {body}")]
    VenueRejected { status: u16, body: String },

    #[error("not a valid signal name: {0} (expected lowercase [a-z0-9_], e.g. funding_rate)")]
    InvalidSignalName(String),

    /// A value claiming to have been knowable before the thing it describes.
    /// Refused at construction — no downstream filter can repair it.
    #[error(
        "SIGNAL_LOOKAHEAD: signal {name} available at {ts_available} \
         but refers to {ts_event}, which is later"
    )]
    SignalLookahead {
        name: String,
        ts_event: DateTime<Utc>,
        ts_available: DateTime<Utc>,
    },

    #[error("bad value for signal {name}: {reason}")]
    BadSignalValue { name: String, reason: String },

    #[error("signal {0} is not registered by any source")]
    UnknownSignal(String),

    #[error("signal {name} is stale: last value refers to {last}, budget is {budget}s")]
    StaleSignal {
        name: String,
        last: DateTime<Utc>,
        budget: i64,
    },

    #[error("signal {name} has no recorded history before {needed} — it cannot be backtested")]
    InsufficientSignalHistory { name: String, needed: DateTime<Utc> },

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl Error {
    /// The stable status code, for exit codes and alerting.
    pub fn code(&self) -> &'static str {
        match self {
            Error::InvalidSymbol(_) => "VALIDATION.UNKNOWN_INSTRUMENT",
            Error::InvalidCurrency(_) => "VALIDATION.UNKNOWN_INSTRUMENT",
            Error::UnknownVenue(_) => "VALIDATION.UNKNOWN_INSTRUMENT",
            Error::UnknownTimeframe(_) => "VALIDATION.UNSUPPORTED_TIMEFRAME",
            Error::UnsupportedTimeframe { .. } => "VALIDATION.UNSUPPORTED_TIMEFRAME",
            Error::EmptyRange { .. } => "JOB.BAD_PARAMS",
            Error::VenueUnavailable(_) => "VENUE.UNAVAILABLE",
            Error::VenueRateLimited => "VENUE.RATE_LIMITED",
            Error::VenueRejected { .. } => "VENUE.REJECTED",
            Error::InvalidSignalName(_) => "VALIDATION.UNKNOWN_SIGNAL",
            Error::UnknownSignal(_) => "VALIDATION.UNKNOWN_SIGNAL",
            Error::InsufficientSignalHistory { .. } => "VALIDATION.INSUFFICIENT_HISTORY",
            Error::SignalLookahead { .. } | Error::BadSignalValue { .. } => "DATA.BAD_SIGNAL",
            Error::StaleSignal { .. } => "DATA.SIGNAL_STALE",
            Error::Io(_) => "INTERNAL.IO",
            Error::Other(_) => "INTERNAL.UNEXPECTED",
        }
    }

    /// Whether a retry could succeed. Declared once here rather than
    /// re-decided at each call site.
    pub fn retryable(&self) -> bool {
        matches!(self, Error::VenueUnavailable(_) | Error::VenueRateLimited)
    }

    /// Process exit code — see docs/cli/index.md.
    pub fn exit_code(&self) -> i32 {
        match self.code().split('.').next() {
            Some("VALIDATION") => 10,
            Some("RISK") => 20,
            Some("VENUE") => 30,
            Some("LIVE") => 40,
            _ => 1,
        }
    }

    /// Alerting severity, derived from the code — never re-decided here.
    pub fn severity(&self) -> crate::client::Severity {
        crate::client::severity_of(self.code())
    }
}
