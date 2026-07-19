//! Time, as a capability rather than an ambient global.

use chrono::{DateTime, TimeZone, Utc};
use std::sync::atomic::{AtomicI64, Ordering};

/// TEACHES (Rust): a trait with two implementations is how you swap behaviour
/// without threading `if backtest {}` through the codebase. Strategy code holds
/// `&dyn Clock` and *cannot* call `Utc::now()` — because nothing ever hands it
/// that capability. Lookahead is prevented structurally, not by discipline.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

/// Driven by the event stream. Backtests advance it; it never reads the OS.
#[derive(Debug, Default)]
pub struct TestClock {
    now: AtomicI64,
}

impl TestClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, ts: DateTime<Utc>) {
        self.now.store(ts.timestamp(), Ordering::Relaxed);
    }
}

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        Utc.timestamp_opt(self.now.load(Ordering::Relaxed), 0)
            .single()
            .unwrap_or_default()
    }
}

/// Wall clock, for paper and live.
pub struct LiveClock;

impl Clock for LiveClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}
