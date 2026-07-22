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

/// Upper bound for any user-supplied indicator period.
///
/// A period backs a `VecDeque::with_capacity(period)` in the constructors below,
/// so an unbounded value asks for a giant allocation up front — a `slow: 4e9`
/// requests ~32 GB, and an allocation failure is a hard `abort()` (uncatchable)
/// that takes the whole process down. Every entry point that turns
/// caller-controlled input into a period MUST clamp/reject against this bound
/// (the HTTP `/indicators` route, the SQL UDWFs, and the backtest job all do).
/// No real strategy needs a 100k-bar window.
pub const MAX_INDICATOR_PERIOD: usize = 100_000;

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

/// Relative Strength Index (Wilder's smoothing).
///
/// TEACHES: RSI is *recursive* — the running average gain/loss are seeded from
/// the first `period` changes (a simple average, exactly as Wilder specified),
/// then smoothed forward with the `(prev * (n-1) + new) / n` recurrence. Like
/// EMA it carries seed bias, so it withholds until `5 * period` samples have
/// decayed it. The output is the canonical single line in `[0, 100]`.
#[derive(Debug, Clone)]
pub struct Rsi {
    period: usize,
    prev_close: Option<f64>,
    avg_gain: f64,
    avg_loss: f64,
    seed_gain: f64,
    seed_loss: f64,
    seed_count: usize,
    seeded: bool,
    samples: usize,
}

impl Rsi {
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "period must be positive");
        Rsi {
            period,
            prev_close: None,
            avg_gain: 0.0,
            avg_loss: 0.0,
            seed_gain: 0.0,
            seed_loss: 0.0,
            seed_count: 0,
            seeded: false,
            samples: 0,
        }
    }
}

impl Indicator for Rsi {
    fn update(&mut self, value: f64) -> Option<f64> {
        self.samples += 1;
        // The first close only establishes a baseline — there is no change yet.
        let prev = match self.prev_close {
            Some(p) => p,
            None => {
                self.prev_close = Some(value);
                return None;
            }
        };
        self.prev_close = Some(value);

        let delta = value - prev;
        let gain = if delta > 0.0 { delta } else { 0.0 };
        let loss = if delta < 0.0 { -delta } else { 0.0 };

        if !self.seeded {
            // Seed with the simple average of the first `period` changes.
            self.seed_gain += gain;
            self.seed_loss += loss;
            self.seed_count += 1;
            if self.seed_count == self.period {
                self.avg_gain = self.seed_gain / self.period as f64;
                self.avg_loss = self.seed_loss / self.period as f64;
                self.seeded = true;
            } else {
                return None;
            }
        } else {
            let n = self.period as f64;
            self.avg_gain = (self.avg_gain * (n - 1.0) + gain) / n;
            self.avg_loss = (self.avg_loss * (n - 1.0) + loss) / n;
        }

        // All gains and no losses is RSI 100 by definition (RS -> infinity).
        let rsi = if self.avg_loss == 0.0 {
            100.0
        } else {
            let rs = self.avg_gain / self.avg_loss;
            100.0 - 100.0 / (1.0 + rs)
        };
        self.is_converged().then_some(rsi)
    }

    fn reset(&mut self) {
        *self = Rsi::new(self.period);
    }

    /// Recursive like EMA: seed bias decays geometrically, so hold until `5x`.
    fn is_converged(&self) -> bool {
        self.seeded && self.samples >= 5 * self.period
    }
}

/// MACD line — the fast EMA minus the slow EMA (Gerald Appel's 12/26/9).
///
/// TEACHES: MACD is a *composite* (macd line, signal line, histogram). The
/// registry/HTTP contract is single-series-per-kind, so this exposes the
/// primary MACD line; the 9-period signal EMA and the histogram it implies are
/// deferred until the endpoint can carry multiple series (see `udwf::registry`).
/// It reuses [`Ema`] so the smoothing is byte-identical to the standalone EMA —
/// there is deliberately no second EMA implementation to drift from.
///
/// The `period` argument is ignored: MACD is a fixed-parameter indicator
/// (12/26/9). Convergence tracks the slow (26) EMA, the binding warm-up.
#[derive(Debug, Clone)]
pub struct Macd {
    fast: Ema,
    slow: Ema,
}

impl Macd {
    pub const FAST: usize = 12;
    pub const SLOW: usize = 26;
    pub const SIGNAL: usize = 9;

    pub fn new() -> Self {
        Macd {
            fast: Ema::new(Self::FAST),
            slow: Ema::new(Self::SLOW),
        }
    }
}

impl Default for Macd {
    fn default() -> Self {
        Self::new()
    }
}

impl Indicator for Macd {
    fn update(&mut self, value: f64) -> Option<f64> {
        // Drive both EMAs; their return values gate on their own warm-up, but
        // the raw running level is what MACD needs, so read that directly.
        self.fast.update(value);
        self.slow.update(value);
        let fast = self.fast.current?;
        let slow = self.slow.current?;
        self.is_converged().then_some(fast - slow)
    }

    fn reset(&mut self) {
        self.fast.reset();
        self.slow.reset();
    }

    fn is_converged(&self) -> bool {
        self.slow.is_converged()
    }
}

/// Bollinger Bands basis — the `period`-SMA middle band, with the standard
/// `k = 2` population standard deviation available for the outer bands.
///
/// TEACHES: Bollinger is a *composite* (upper, middle, lower). Under the
/// single-series contract the middle band (the basis, which is exactly the
/// SMA) is the primary line this emits; [`Bbands::upper`] / [`Bbands::lower`]
/// expose the outer bands for callers that can carry them. Bollinger uses the
/// *population* standard deviation (divide by N), not the sample one.
#[derive(Debug, Clone)]
pub struct Bbands {
    period: usize,
    k: f64,
    window: std::collections::VecDeque<f64>,
    sum: f64,
    sum_sq: f64,
}

impl Bbands {
    pub fn new(period: usize) -> Self {
        Self::with_k(period, 2.0)
    }

    pub fn with_k(period: usize, k: f64) -> Self {
        assert!(period > 0, "period must be positive");
        Bbands {
            period,
            k,
            window: std::collections::VecDeque::with_capacity(period),
            sum: 0.0,
            sum_sq: 0.0,
        }
    }

    fn middle(&self) -> f64 {
        self.sum / self.period as f64
    }

    /// Population standard deviation over the window; guarded against tiny
    /// negative values from floating-point cancellation.
    fn stddev(&self) -> f64 {
        let mean = self.middle();
        (self.sum_sq / self.period as f64 - mean * mean)
            .max(0.0)
            .sqrt()
    }

    /// Upper band (`middle + k * stddev`), once the window is full.
    pub fn upper(&self) -> Option<f64> {
        self.is_converged()
            .then(|| self.middle() + self.k * self.stddev())
    }

    /// Lower band (`middle - k * stddev`), once the window is full.
    pub fn lower(&self) -> Option<f64> {
        self.is_converged()
            .then(|| self.middle() - self.k * self.stddev())
    }
}

impl Indicator for Bbands {
    fn update(&mut self, value: f64) -> Option<f64> {
        self.window.push_back(value);
        self.sum += value;
        self.sum_sq += value * value;
        if self.window.len() > self.period {
            let old = self.window.pop_front().expect("non-empty");
            self.sum -= old;
            self.sum_sq -= old * old;
        }
        self.is_converged().then(|| self.middle())
    }

    fn reset(&mut self) {
        self.window.clear();
        self.sum = 0.0;
        self.sum_sq = 0.0;
    }

    /// Exact once the window is full — no seed bias, like the SMA it is built on.
    fn is_converged(&self) -> bool {
        self.window.len() == self.period
    }
}

// --- OHLC / OHLCV indicators ------------------------------------------------
//
// The following three need more than a single close series: ATR and Stochastic
// need the high/low/close of each bar, VWAP needs price *and* volume. The
// `Indicator` trait (single `f64` in) and the `/indicators/{kind}` HTTP path
// (which feeds only `close`) cannot carry those extra columns, so these are
// NOT in `udwf::registry()` — registering a close-only ATR would emit
// authoritatively *wrong* numbers. They are the correct, tested reference
// implementations the engine/live loop can drive directly with full bars, and
// wire into the endpoint once it plumbs OHLCV. See `udwf::registry`.

/// Average True Range (Wilder's smoothing).
///
/// True Range is `max(high-low, |high-prevClose|, |low-prevClose|)`; ATR is the
/// Wilder-smoothed average of it, seeded from the first `period` TRs. Recursive,
/// so it withholds until `5 * period` samples like RSI/EMA.
#[derive(Debug, Clone)]
pub struct Atr {
    period: usize,
    prev_close: Option<f64>,
    atr: f64,
    seed_sum: f64,
    seed_count: usize,
    seeded: bool,
    samples: usize,
}

impl Atr {
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "period must be positive");
        Atr {
            period,
            prev_close: None,
            atr: 0.0,
            seed_sum: 0.0,
            seed_count: 0,
            seeded: false,
            samples: 0,
        }
    }

    pub fn update(&mut self, high: f64, low: f64, close: f64) -> Option<f64> {
        self.samples += 1;
        let tr = match self.prev_close {
            Some(pc) => (high - low).max((high - pc).abs()).max((low - pc).abs()),
            // No prior close on the first bar — TR is just the bar's range.
            None => high - low,
        };
        self.prev_close = Some(close);

        if !self.seeded {
            self.seed_sum += tr;
            self.seed_count += 1;
            if self.seed_count == self.period {
                self.atr = self.seed_sum / self.period as f64;
                self.seeded = true;
            } else {
                return None;
            }
        } else {
            let n = self.period as f64;
            self.atr = (self.atr * (n - 1.0) + tr) / n;
        }
        self.is_converged().then_some(self.atr)
    }

    pub fn reset(&mut self) {
        *self = Atr::new(self.period);
    }

    pub fn is_converged(&self) -> bool {
        self.seeded && self.samples >= 5 * self.period
    }
}

/// Stochastic oscillator (`%K` and its `%D` smoothing).
///
/// `%K = 100 * (close - lowestLow) / (highestHigh - lowestLow)` over the last
/// `k_period` bars; `%D` is the `d_period`-SMA of `%K` (Lane's fast stochastic).
/// Emits both once both windows are full. `%K` is the primary line; a
/// single-series registration would expose only `%K`.
#[derive(Debug, Clone)]
pub struct Stochastic {
    k_period: usize,
    d_period: usize,
    highs: std::collections::VecDeque<f64>,
    lows: std::collections::VecDeque<f64>,
    k_window: std::collections::VecDeque<f64>,
}

impl Stochastic {
    pub fn new(k_period: usize, d_period: usize) -> Self {
        assert!(k_period > 0 && d_period > 0, "periods must be positive");
        Stochastic {
            k_period,
            d_period,
            highs: std::collections::VecDeque::with_capacity(k_period),
            lows: std::collections::VecDeque::with_capacity(k_period),
            k_window: std::collections::VecDeque::with_capacity(d_period),
        }
    }

    /// Returns `(%K, %D)` once both the `%K` window and the `%D` window fill.
    pub fn update(&mut self, high: f64, low: f64, close: f64) -> Option<(f64, f64)> {
        self.highs.push_back(high);
        self.lows.push_back(low);
        if self.highs.len() > self.k_period {
            self.highs.pop_front();
            self.lows.pop_front();
        }
        if self.highs.len() < self.k_period {
            return None;
        }

        let hh = self.highs.iter().copied().fold(f64::MIN, f64::max);
        let ll = self.lows.iter().copied().fold(f64::MAX, f64::min);
        // A flat range is undefined; the convention is the midpoint, 50.
        let k = if (hh - ll).abs() < f64::EPSILON {
            50.0
        } else {
            100.0 * (close - ll) / (hh - ll)
        };

        self.k_window.push_back(k);
        if self.k_window.len() > self.d_period {
            self.k_window.pop_front();
        }
        if self.k_window.len() < self.d_period {
            return None;
        }
        let d = self.k_window.iter().sum::<f64>() / self.d_period as f64;
        Some((k, d))
    }

    pub fn reset(&mut self) {
        self.highs.clear();
        self.lows.clear();
        self.k_window.clear();
    }

    pub fn is_converged(&self) -> bool {
        self.highs.len() == self.k_period && self.k_window.len() == self.d_period
    }
}

/// Volume-Weighted Average Price (cumulative, session-scoped).
///
/// `VWAP = sum(price * volume) / sum(volume)`. Callers typically pass the bar's
/// typical price `(high + low + close) / 3`. It accumulates over a session; call
/// [`Vwap::reset`] at the session boundary.
#[derive(Debug, Clone, Default)]
pub struct Vwap {
    cum_pv: f64,
    cum_vol: f64,
}

impl Vwap {
    pub fn new() -> Self {
        Vwap::default()
    }

    pub fn update(&mut self, price: f64, volume: f64) -> Option<f64> {
        self.cum_pv += price * volume;
        self.cum_vol += volume;
        if self.cum_vol <= 0.0 {
            None
        } else {
            Some(self.cum_pv / self.cum_vol)
        }
    }

    pub fn reset(&mut self) {
        self.cum_pv = 0.0;
        self.cum_vol = 0.0;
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

    // --- RSI ----------------------------------------------------------------

    /// Independent, non-gated Wilder RSI to check the streaming struct against.
    fn wilder_rsi_reference(closes: &[f64], period: usize) -> Vec<Option<f64>> {
        let mut out = vec![None; closes.len()];
        if closes.len() <= period {
            return out;
        }
        let (mut gain, mut loss) = (0.0, 0.0);
        for i in 1..=period {
            let d = closes[i] - closes[i - 1];
            gain += d.max(0.0);
            loss += (-d).max(0.0);
        }
        let (mut ag, mut al) = (gain / period as f64, loss / period as f64);
        let rsi = |ag: f64, al: f64| {
            if al == 0.0 {
                100.0
            } else {
                100.0 - 100.0 / (1.0 + ag / al)
            }
        };
        out[period] = Some(rsi(ag, al));
        let n = period as f64;
        for i in (period + 1)..closes.len() {
            let d = closes[i] - closes[i - 1];
            ag = (ag * (n - 1.0) + d.max(0.0)) / n;
            al = (al * (n - 1.0) + (-d).max(0.0)) / n;
            out[i] = Some(rsi(ag, al));
        }
        out
    }

    #[test]
    fn rsi_matches_the_wilder_reference_once_converged() {
        let closes: Vec<f64> = (0..300)
            .map(|i| 100.0 + (i as f64 / 7.0).sin() * 10.0 + (i as f64 / 3.0).cos() * 4.0)
            .collect();
        let reference = wilder_rsi_reference(&closes, 14);
        let mut rsi = Rsi::new(14);
        let mut checked = 0;
        for (i, &c) in closes.iter().enumerate() {
            if let Some(v) = rsi.update(c) {
                let r = reference[i].expect("reference defined once RSI emits");
                assert!((v - r).abs() < 1e-9, "rsi[{i}] {v} != reference {r}");
                checked += 1;
            }
        }
        assert!(
            checked > 0,
            "rsi should emit converged values on 300 points"
        );
    }

    #[test]
    fn rsi_is_100_for_a_monotonically_rising_series() {
        let mut rsi = Rsi::new(14);
        let mut last = None;
        for i in 0..200 {
            last = rsi.update(i as f64);
        }
        assert!((last.unwrap() - 100.0).abs() < 1e-9);
    }

    #[test]
    fn rsi_is_0_for_a_monotonically_falling_series() {
        let mut rsi = Rsi::new(14);
        let mut last = None;
        for i in 0..200 {
            last = rsi.update(-(i as f64));
        }
        assert!(last.unwrap().abs() < 1e-9);
    }

    #[test]
    fn rsi_withholds_until_seed_bias_has_decayed() {
        let mut rsi = Rsi::new(14);
        for i in 0..(5 * 14 - 1) {
            assert_eq!(rsi.update(100.0 + (i as f64).sin()), None, "warming at {i}");
        }
        assert!(rsi.update(101.0).is_some(), "converged after 5x period");
    }

    // --- MACD ---------------------------------------------------------------

    #[test]
    fn macd_equals_fast_ema_minus_slow_ema() {
        let closes: Vec<f64> = (0..400)
            .map(|i| 100.0 + (i as f64 / 11.0).sin() * 8.0)
            .collect();
        let (mut macd, mut fast, mut slow) = (Macd::new(), Ema::new(12), Ema::new(26));
        let mut checked = 0;
        for &c in &closes {
            let m = macd.update(c);
            fast.update(c);
            slow.update(c);
            if let Some(m) = m {
                let expected = fast.current.unwrap() - slow.current.unwrap();
                assert!((m - expected).abs() < 1e-12, "macd {m} != {expected}");
                checked += 1;
            }
        }
        assert!(checked > 0);
    }

    #[test]
    fn macd_is_zero_for_a_constant_series() {
        let mut macd = Macd::new();
        let mut last = None;
        for _ in 0..400 {
            last = macd.update(42.0);
        }
        assert!(last.unwrap().abs() < 1e-9);
    }

    // --- Bollinger ----------------------------------------------------------

    #[test]
    fn bbands_middle_band_equals_the_sma() {
        let closes: Vec<f64> = (0..100)
            .map(|i| 100.0 + (i as f64 / 5.0).sin() * 6.0)
            .collect();
        let (mut bb, mut sma) = (Bbands::new(20), Sma::new(20));
        for &c in &closes {
            assert_eq!(bb.update(c), sma.update(c), "basis is the SMA");
        }
    }

    #[test]
    fn bbands_are_symmetric_and_k_sigma_wide() {
        let closes: Vec<f64> = (0..100).map(|i| 100.0 + (i % 7) as f64).collect();
        let mut bb = Bbands::new(20);
        for &c in &closes {
            bb.update(c);
        }
        let (mid, up, lo) = (bb.middle(), bb.upper().unwrap(), bb.lower().unwrap());
        assert!((up - mid) > 0.0 && ((up - mid) - (mid - lo)).abs() < 1e-9);
        // width == 2 * k * stddev
        assert!((up - lo - 2.0 * 2.0 * bb.stddev()).abs() < 1e-9);
    }

    #[test]
    fn bbands_collapse_on_a_constant_series() {
        let mut bb = Bbands::new(10);
        for _ in 0..20 {
            bb.update(50.0);
        }
        assert!((bb.upper().unwrap() - 50.0).abs() < 1e-9);
        assert!((bb.lower().unwrap() - 50.0).abs() < 1e-9);
    }

    // --- ATR ----------------------------------------------------------------

    #[test]
    fn atr_converges_to_a_constant_true_range() {
        // Every bar has range 2 and gaps so |high-prevClose| never exceeds it.
        let mut atr = Atr::new(14);
        let mut last = None;
        for _ in 0..200 {
            last = atr.update(11.0, 9.0, 10.0);
        }
        assert!((last.unwrap() - 2.0).abs() < 1e-6, "ATR -> the true range");
    }

    #[test]
    fn atr_true_range_accounts_for_gaps() {
        // A gap up: prevClose 10, next bar high 20 low 18 -> TR = |20-10| = 10.
        let mut atr = Atr::new(1); // period 1 => ATR tracks TR directly
        atr.update(11.0, 9.0, 10.0); // seed, TR = 2 (no prev close)
                                     // period 1 converges at 5 samples; drive a few flat bars then the gap.
        for _ in 0..5 {
            atr.update(11.0, 9.0, 10.0);
        }
        let v = atr.update(20.0, 18.0, 19.0).unwrap();
        assert!(
            (v - 10.0).abs() < 1e-9,
            "gap TR = |high - prevClose|, got {v}"
        );
    }

    // --- Stochastic ---------------------------------------------------------

    #[test]
    fn stochastic_pins_to_100_at_the_high_and_0_at_the_low() {
        let mut st = Stochastic::new(14, 3);
        // Range 90..110; close at the top -> %K = 100.
        for _ in 0..20 {
            st.update(110.0, 90.0, 110.0);
        }
        let (k, _d) = st.update(110.0, 90.0, 110.0).unwrap();
        assert!((k - 100.0).abs() < 1e-9);

        let mut st = Stochastic::new(14, 3);
        for _ in 0..20 {
            st.update(110.0, 90.0, 90.0);
        }
        let (k, _d) = st.update(110.0, 90.0, 90.0).unwrap();
        assert!(k.abs() < 1e-9);
    }

    #[test]
    fn stochastic_d_is_the_average_of_recent_k() {
        let mut st = Stochastic::new(5, 3);
        // Warm the %K window fully, then read.
        let mut ks = Vec::new();
        for i in 0..30 {
            let close = 100.0 + (i % 5) as f64;
            if let Some((k, d)) = st.update(105.0, 100.0, close) {
                ks.push(k);
                if ks.len() >= 3 {
                    let want = ks[ks.len() - 3..].iter().sum::<f64>() / 3.0;
                    assert!((d - want).abs() < 1e-9, "%D is the 3-SMA of %K");
                }
            }
        }
        assert!(ks.len() >= 3);
    }

    // --- VWAP ---------------------------------------------------------------

    #[test]
    fn vwap_is_the_volume_weighted_mean() {
        let mut vwap = Vwap::new();
        assert_eq!(vwap.update(10.0, 100.0), Some(10.0));
        // (10*100 + 12*300) / 400 = 11.5
        assert_eq!(vwap.update(12.0, 300.0), Some(11.5));
    }

    #[test]
    fn vwap_reset_clears_the_session() {
        let mut vwap = Vwap::new();
        vwap.update(10.0, 100.0);
        vwap.reset();
        assert_eq!(vwap.update(20.0, 50.0), Some(20.0));
    }
}
