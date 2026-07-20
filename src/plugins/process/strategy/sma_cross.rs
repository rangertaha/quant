//! A moving-average crossover. The M1 reference strategy.

use rust_decimal::prelude::ToPrimitive;

use crate::core::Bar;
use crate::data::indicators::{Indicator, Sma};
use crate::plugins::process::strategy::Strategy;

pub struct SmaCross {
    fast: Sma,
    slow: Sma,
    last_target: Option<f64>,
}

impl SmaCross {
    pub fn new(fast: usize, slow: usize) -> Self {
        assert!(fast < slow, "fast period must be shorter than slow");
        SmaCross {
            fast: Sma::new(fast),
            slow: Sma::new(slow),
            last_target: None,
        }
    }
}

impl Strategy for SmaCross {
    fn name(&self) -> &str {
        "sma_cross"
    }

    fn on_bar(&mut self, bar: &Bar) -> Option<f64> {
        let close = bar.close.0.to_f64()?;
        let fast = self.fast.update(close);
        let slow = self.slow.update(close);

        // Both must be converged. Acting on a half-warmed indicator is acting
        // on seed bias.
        let (fast, slow) = (fast?, slow?);
        let target = if fast > slow { 1.0 } else { 0.0 };

        // Only emit on a change, so the sizer is not asked to re-plan a
        // position it already holds.
        if self.last_target == Some(target) {
            return None;
        }
        self.last_target = Some(target);
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Price, Quantity, Symbol, Timeframe, Venue};
    use chrono::{TimeZone, Utc};
    use rust_decimal::Decimal;

    fn bar(close: f64, i: i64) -> Bar {
        let p = |v: f64| Price(Decimal::try_from(v).unwrap());
        Bar::new(
            Venue::Coinbase,
            Symbol::new("BTC-USD").unwrap(),
            Timeframe::H1,
            Utc.timestamp_opt(1_704_117_600 + i * 3600, 0).unwrap(),
            p(close),
            p(close),
            p(close),
            p(close),
            Quantity(Decimal::ONE),
        )
    }

    #[test]
    fn emits_nothing_until_both_averages_converge() {
        let mut s = SmaCross::new(2, 5);
        for i in 0..4 {
            assert_eq!(s.on_bar(&bar(100.0, i)), None);
        }
        assert!(s.on_bar(&bar(100.0, 4)).is_some(), "slow window now full");
    }

    #[test]
    fn goes_long_when_fast_crosses_above_slow() {
        let mut s = SmaCross::new(2, 4);
        for i in 0..4 {
            s.on_bar(&bar(100.0, i));
        }
        // A sharp rise pulls the fast average above the slow one.
        let mut last = None;
        for i in 4..8 {
            if let Some(t) = s.on_bar(&bar(100.0 + (i as f64) * 10.0, i)) {
                last = Some(t);
            }
        }
        assert_eq!(last, Some(1.0));
    }

    #[test]
    fn only_emits_on_a_change() {
        let mut s = SmaCross::new(2, 4);
        let mut emissions = 0;
        for i in 0..40 {
            if s.on_bar(&bar(100.0, i)).is_some() {
                emissions += 1;
            }
        }
        assert_eq!(emissions, 1, "a flat series should decide exactly once");
    }
}
