//! Incremental indicators.
//!
//! Written once as a streaming struct. The DataFusion window-function wrapper
//! (M2) reuses *this* code rather than reimplementing the maths — two
//! implementations that agree today will not agree forever.

/// TEACHES (Rust): `is_converged` is deliberately separate from "produces a
/// value". Recursive indicators (EMA, Wilder's RSI, ATR) carry seed bias for
/// roughly 5x their period. Trading on the first value they emit means trading
/// on noise — in backtest and live alike.
pub trait Indicator: Send {
    fn update(&mut self, value: f64) -> Option<f64>;
    fn reset(&mut self);
    fn is_converged(&self) -> bool;
}

/// Simple moving average.
#[derive(Debug, Clone)]
pub struct Sma {
    period: usize,
    window: std::collections::VecDeque<f64>,
    sum: f64,
}

impl Sma {
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "period must be positive");
        Sma {
            period,
            window: std::collections::VecDeque::with_capacity(period),
            sum: 0.0,
        }
    }
}

impl Indicator for Sma {
    fn update(&mut self, value: f64) -> Option<f64> {
        self.window.push_back(value);
        self.sum += value;
        if self.window.len() > self.period {
            self.sum -= self.window.pop_front().expect("non-empty");
        }
        self.is_converged().then(|| self.sum / self.period as f64)
    }

    fn reset(&mut self) {
        self.window.clear();
        self.sum = 0.0;
    }

    /// An SMA is exact once the window is full — no seed bias to decay.
    fn is_converged(&self) -> bool {
        self.window.len() == self.period
    }
}

/// Exponential moving average.
#[derive(Debug, Clone)]
pub struct Ema {
    period: usize,
    alpha: f64,
    current: Option<f64>,
    samples: usize,
}

impl Ema {
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "period must be positive");
        Ema {
            period,
            alpha: 2.0 / (period as f64 + 1.0),
            current: None,
            samples: 0,
        }
    }
}

impl Indicator for Ema {
    fn update(&mut self, value: f64) -> Option<f64> {
        self.samples += 1;
        let next = match self.current {
            Some(prev) => self.alpha * value + (1.0 - self.alpha) * prev,
            None => value,
        };
        self.current = Some(next);
        self.is_converged().then_some(next)
    }

    fn reset(&mut self) {
        self.current = None;
        self.samples = 0;
    }

    /// Seed bias decays geometrically; 5x the period makes it negligible.
    fn is_converged(&self) -> bool {
        self.samples >= 5 * self.period
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sma_emits_nothing_until_its_window_is_full() {
        let mut sma = Sma::new(3);
        assert_eq!(sma.update(1.0), None);
        assert_eq!(sma.update(2.0), None);
        assert_eq!(sma.update(3.0), Some(2.0));
        assert_eq!(sma.update(4.0), Some(3.0));
    }

    #[test]
    fn sma_window_slides() {
        let mut sma = Sma::new(2);
        sma.update(10.0);
        assert_eq!(sma.update(20.0), Some(15.0));
        assert_eq!(sma.update(30.0), Some(25.0), "the 10 must have left");
    }

    #[test]
    fn reset_fully_clears_state() {
        let mut sma = Sma::new(2);
        sma.update(10.0);
        sma.update(20.0);
        sma.reset();
        assert!(!sma.is_converged());
        assert_eq!(
            sma.update(1.0),
            None,
            "reset must behave like a new instance"
        );
    }

    /// The trap: emitting a value is not the same as being converged.
    #[test]
    fn ema_withholds_until_seed_bias_has_decayed() {
        let mut ema = Ema::new(10);
        for i in 0..49 {
            assert_eq!(ema.update(100.0 + i as f64), None, "still warming at {i}");
        }
        assert!(ema.update(100.0).is_some(), "converged after 5x period");
    }

    #[test]
    fn ema_converges_toward_a_constant_series() {
        let mut ema = Ema::new(5);
        let mut last = None;
        for _ in 0..100 {
            last = ema.update(42.0);
        }
        assert!((last.unwrap() - 42.0).abs() < 1e-9);
    }

    #[test]
    fn ema_reacts_faster_than_sma_of_the_same_period() {
        let (mut ema, mut sma) = (Ema::new(5), Sma::new(5));
        for _ in 0..60 {
            ema.update(100.0);
            sma.update(100.0);
        }
        let e = ema.update(200.0).unwrap();
        let s = sma.update(200.0).unwrap();
        assert!(e > s, "ema {e} should move more than sma {s}");
    }
}
