//! # quant-ta
//!
//! Technical-analysis indicators modeled as **incremental** functions: feed one
//! value at a time, get the indicator once it has warmed up. This single shape
//! serves **both** engines:
//! - `quant-stream` operators call [`Indicator::next`] per streamed candle (O(1));
//! - `quant-dag` handlers call [`compute_series`] over a historical slice (batch).
//!
//! Indicators compute in Rust and their results are **materialized into SurrealDB**
//! — we do *not* fork the database (see the design notes). New indicators are
//! added via the [`IndicatorRegistry`], the same plugin pattern used elsewhere.
//!
//! Two pure-Rust reference indicators ([`Sma`], [`Rsi`]) sit alongside the full
//! period-parameterised **`yata` catalog** (~20 methods) wrapped behind the same
//! trait via a generic adapter: moving averages (ema, wma, rma, swma, wsma, hma,
//! trima, smm, vidya, lin-reg), momentum (momentum, roc, derivative, integral,
//! cci), and dispersion (st-dev, mean/median-abs-dev, hl-delta, lin-volatility).
//!
//! ## What this crate teaches (Rust)
//! - Modeling streaming computation as a small stateful trait.
//! - Rolling-window state with `VecDeque`; Wilder's smoothing for RSI.

use std::collections::VecDeque;

use anyhow::{anyhow, Result};

/// An incremental indicator: stateful, fed one input at a time.
pub trait Indicator: Send {
    fn name(&self) -> &str;
    /// Push the next input value; returns `Some(value)` once warmed up.
    fn next(&mut self, input: f64) -> Option<f64>;
    /// Clear internal state (e.g. to reuse across symbols).
    fn reset(&mut self);
}

/// Run an indicator over a whole slice (the batch path). Element `i` is the
/// indicator value after consuming inputs `0..=i` (or `None` during warm-up).
pub fn compute_series(indicator: &mut dyn Indicator, inputs: &[f64]) -> Vec<Option<f64>> {
    inputs.iter().map(|&x| indicator.next(x)).collect()
}

/// Simple Moving Average.
pub struct Sma {
    period: usize,
    window: VecDeque<f64>,
    sum: f64,
}

impl Sma {
    pub fn new(period: usize) -> Result<Self> {
        if period == 0 {
            return Err(anyhow!("SMA period must be > 0"));
        }
        Ok(Sma {
            period,
            window: VecDeque::with_capacity(period),
            sum: 0.0,
        })
    }
}

impl Indicator for Sma {
    fn name(&self) -> &str {
        "sma"
    }

    fn next(&mut self, input: f64) -> Option<f64> {
        self.window.push_back(input);
        self.sum += input;
        if self.window.len() > self.period {
            self.sum -= self.window.pop_front().unwrap();
        }
        if self.window.len() == self.period {
            Some(self.sum / self.period as f64)
        } else {
            None
        }
    }

    fn reset(&mut self) {
        self.window.clear();
        self.sum = 0.0;
    }
}

/// Relative Strength Index (Wilder's smoothing).
pub struct Rsi {
    period: usize,
    prev: Option<f64>,
    avg_gain: f64,
    avg_loss: f64,
    count: usize,
}

impl Rsi {
    pub fn new(period: usize) -> Result<Self> {
        if period == 0 {
            return Err(anyhow!("RSI period must be > 0"));
        }
        Ok(Rsi {
            period,
            prev: None,
            avg_gain: 0.0,
            avg_loss: 0.0,
            count: 0,
        })
    }
}

impl Indicator for Rsi {
    fn name(&self) -> &str {
        "rsi"
    }

    fn next(&mut self, input: f64) -> Option<f64> {
        let prev = match self.prev {
            None => {
                self.prev = Some(input);
                return None;
            }
            Some(p) => p,
        };
        self.prev = Some(input);

        let change = input - prev;
        let (gain, loss) = if change >= 0.0 {
            (change, 0.0)
        } else {
            (0.0, -change)
        };

        self.count += 1;
        if self.count <= self.period {
            // Seed with a simple average over the first `period` changes.
            self.avg_gain += gain / self.period as f64;
            self.avg_loss += loss / self.period as f64;
            if self.count < self.period {
                return None;
            }
        } else {
            // Wilder's smoothing.
            let n = self.period as f64;
            self.avg_gain = (self.avg_gain * (n - 1.0) + gain) / n;
            self.avg_loss = (self.avg_loss * (n - 1.0) + loss) / n;
        }

        if self.avg_loss == 0.0 {
            return Some(100.0);
        }
        let rs = self.avg_gain / self.avg_loss;
        Some(100.0 - 100.0 / (1.0 + rs))
    }

    fn reset(&mut self) {
        self.prev = None;
        self.avg_gain = 0.0;
        self.avg_loss = 0.0;
        self.count = 0;
    }
}

/// Constructor signature: build an indicator from JSON params (e.g. `{"period":14}`).
pub type Constructor = fn(&serde_json::Value) -> Result<Box<dyn Indicator>>;

/// Registry of indicators by name. Extend with [`IndicatorRegistry::register`].
#[derive(Default)]
pub struct IndicatorRegistry {
    builders: std::collections::HashMap<String, Constructor>,
}

impl IndicatorRegistry {
    pub fn new() -> Self {
        IndicatorRegistry::default()
    }

    /// Registry with the built-in reference indicators plus a sample of the
    /// `yata` catalog (EMA, WMA) wrapped behind the same trait. Registering the
    /// rest of yata's indicators is one line each.
    pub fn with_builtins() -> Self {
        use yata::core::PeriodType;
        use yata::methods::{
            Derivative, HighestLowestDelta, Integral, LinReg, LinearVolatility, MeanAbsDev,
            MedianAbsDev, Momentum, RateOfChange, StDev, Vidya, CCI, EMA, HMA, RMA, SMM, SWMA,
            TRIMA, WMA, WSMA,
        };

        let mut r = IndicatorRegistry::new();

        // Pure-Rust reference indicators (the teaching implementations).
        r.register("sma", |p| Ok(Box::new(Sma::new(period(p)?)?)));
        r.register("rsi", |p| Ok(Box::new(Rsi::new(period(p)?)?)));

        // The yata catalog, wrapped behind the same `Indicator` trait via the
        // generic adapter. `reg!(name, Type)` registers one period-parameterised
        // yata method.
        macro_rules! reg {
            ($name:literal, $ty:ty) => {
                r.register($name, |p| {
                    Ok(Box::new(yata_adapter::YataMethod::<$ty>::new(
                        $name,
                        period(p)? as PeriodType,
                    )))
                });
            };
        }

        // Moving averages / smoothers.
        reg!("ema", EMA);
        reg!("wma", WMA);
        reg!("rma", RMA);
        reg!("swma", SWMA);
        reg!("wsma", WSMA);
        reg!("hma", HMA);
        reg!("trima", TRIMA);
        reg!("smm", SMM); // simple moving median
        reg!("vidya", Vidya);
        reg!("lin-reg", LinReg);

        // Momentum / rate-of-change family.
        reg!("momentum", Momentum);
        reg!("roc", RateOfChange);
        reg!("derivative", Derivative);
        reg!("integral", Integral);
        reg!("cci", CCI);

        // Volatility / dispersion.
        reg!("st-dev", StDev);
        reg!("mean-abs-dev", MeanAbsDev);
        reg!("median-abs-dev", MedianAbsDev);
        reg!("hl-delta", HighestLowestDelta);
        reg!("lin-volatility", LinearVolatility);

        r
    }

    pub fn register(&mut self, name: &str, constructor: Constructor) {
        self.builders.insert(name.to_string(), constructor);
    }

    pub fn build(&self, name: &str, params: &serde_json::Value) -> Result<Box<dyn Indicator>> {
        let ctor = self
            .builders
            .get(name)
            .ok_or_else(|| anyhow!("unknown indicator '{}'", name))?;
        ctor(params)
    }

    pub fn available(&self) -> Vec<&str> {
        self.builders.keys().map(String::as_str).collect()
    }
}

/// Wraps any `yata` moving-average-style [`Method`](yata::core::Method) (those
/// with `Params = PeriodType`, `Input = Output = f64`) behind [`Indicator`], so
/// the whole yata catalog is available through one interface.
///
/// yata methods seed from their first input and emit a value immediately; we add
/// a warm-up of `period` so behavior matches the native indicators here.
mod yata_adapter {
    use super::Indicator;
    use yata::core::{Method, PeriodType, ValueType};

    pub struct YataMethod<M>
    where
        M: Method<Params = PeriodType, Input = ValueType, Output = ValueType> + Send,
    {
        name: &'static str,
        period: PeriodType,
        warmup: usize,
        inner: Option<M>,
        seen: usize,
    }

    impl<M> YataMethod<M>
    where
        M: Method<Params = PeriodType, Input = ValueType, Output = ValueType> + Send,
    {
        pub fn new(name: &'static str, period: PeriodType) -> Self {
            YataMethod {
                name,
                period,
                warmup: period as usize,
                inner: None,
                seen: 0,
            }
        }
    }

    impl<M> Indicator for YataMethod<M>
    where
        M: Method<Params = PeriodType, Input = ValueType, Output = ValueType> + Send,
    {
        fn name(&self) -> &str {
            self.name
        }

        fn next(&mut self, input: f64) -> Option<f64> {
            let out = match self.inner.as_mut() {
                None => match M::new(self.period, &input) {
                    Ok(m) => {
                        self.inner = Some(m);
                        input
                    }
                    Err(_) => return None,
                },
                Some(m) => m.next(&input),
            };
            self.seen += 1;
            if self.seen >= self.warmup {
                Some(out)
            } else {
                None
            }
        }

        fn reset(&mut self) {
            self.inner = None;
            self.seen = 0;
        }
    }
}

/// Helper: read a `period` field from JSON params.
fn period(params: &serde_json::Value) -> Result<usize> {
    params
        .get("period")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .ok_or_else(|| anyhow!("indicator params missing integer 'period'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sma_warms_up_then_averages() {
        let mut sma = Sma::new(3).unwrap();
        assert_eq!(sma.next(1.0), None);
        assert_eq!(sma.next(2.0), None);
        assert_eq!(sma.next(3.0), Some(2.0));
        assert_eq!(sma.next(4.0), Some(3.0)); // (2+3+4)/3
    }

    #[test]
    fn rsi_is_bounded() {
        let mut rsi = Rsi::new(14).unwrap();
        let mut last = None;
        for i in 0..50 {
            // noisy upward series
            let v = i as f64 + ((i % 3) as f64);
            last = rsi.next(v);
        }
        let v = last.expect("warmed up");
        assert!((0.0..=100.0).contains(&v));
    }

    #[test]
    fn registry_builds_from_params() {
        let reg = IndicatorRegistry::with_builtins();
        let mut ind = reg.build("sma", &serde_json::json!({"period": 2})).unwrap();
        assert_eq!(ind.next(2.0), None);
        assert_eq!(ind.next(4.0), Some(3.0));
        assert!(reg.build("nope", &serde_json::Value::Null).is_err());
    }

    #[test]
    fn yata_ema_is_available_and_warms_up() {
        let reg = IndicatorRegistry::with_builtins();
        let mut ema = reg.build("ema", &serde_json::json!({"period": 3})).unwrap();
        let mut last = None;
        for v in [1.0, 2.0, 3.0, 4.0, 5.0] {
            last = ema.next(v);
        }
        // After warm-up the EMA produces a value within the data's range.
        let v = last.expect("warmed up");
        assert!((1.0..=5.0).contains(&v));
    }

    #[test]
    fn catalog_is_broad_and_every_indicator_warms_up() {
        let reg = IndicatorRegistry::with_builtins();
        // We expose the full period-parameterised yata catalog plus native ones.
        assert!(
            reg.available().len() >= 20,
            "expected a broad catalog, got {}",
            reg.available().len()
        );
        // Every registered indicator builds and eventually produces a value.
        for name in reg.available() {
            let mut ind = reg
                .build(name, &serde_json::json!({ "period": 5 }))
                .unwrap_or_else(|_| panic!("indicator '{name}' should build"));
            let mut last = None;
            for v in [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0] {
                if let Some(x) = ind.next(v) {
                    last = Some(x);
                }
            }
            assert!(last.is_some(), "indicator '{name}' never produced a value");
        }
    }
}
