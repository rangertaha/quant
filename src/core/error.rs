//! Typed errors, each mapping to a status code from docs/status-codes.md.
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

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl Error {
    /// The status code from docs/status-codes.md, for exit codes and alerting.
    pub fn code(&self) -> &'static str {
        match self {
            Error::InvalidSymbol(_) => "VALIDATION.UNKNOWN_INSTRUMENT",
            Error::UnknownVenue(_) => "VALIDATION.UNKNOWN_INSTRUMENT",
            Error::UnknownTimeframe(_) => "VALIDATION.UNSUPPORTED_TIMEFRAME",
            Error::UnsupportedTimeframe { .. } => "VALIDATION.UNSUPPORTED_TIMEFRAME",
            Error::EmptyRange { .. } => "JOB.BAD_PARAMS",
            Error::VenueUnavailable(_) => "VENUE.UNAVAILABLE",
            Error::VenueRateLimited => "VENUE.RATE_LIMITED",
            Error::VenueRejected { .. } => "VENUE.REJECTED",
            Error::Io(_) | Error::Other(_) => "INTERNAL",
        }
    }

    /// Whether a retry could succeed. Declared once here rather than
    /// re-decided at each call site.
    pub fn retryable(&self) -> bool {
        matches!(self, Error::VenueUnavailable(_) | Error::VenueRateLimited)
    }

    /// Process exit code — see docs/cli.md.
    pub fn exit_code(&self) -> i32 {
        match self.code().split('.').next() {
            Some("VALIDATION") => 10,
            Some("RISK") => 20,
            Some("VENUE") => 30,
            Some("LIVE") => 40,
            _ => 1,
        }
    }
}
