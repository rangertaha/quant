//! Domain vocabulary. Every other module speaks these types.
//!
//! TEACHES (Rust): the *newtype* pattern — wrapping a primitive in a struct so
//! the compiler can tell two things apart that would otherwise both be
//! `String` or `f64`. It costs nothing at runtime (the wrapper is erased) and
//! turns a whole class of mix-up into a compile error.

use std::fmt;

use chrono::{DateTime, TimeZone, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::core::error::{Error, Result};

// ---------------------------------------------------------------------------
// Money
// ---------------------------------------------------------------------------

/// A price, in quote currency.
///
/// TEACHES (Rust): `Decimal` is base-10 fixed point, not binary floating point.
/// `0.1 + 0.2 != 0.3` in `f64`, and accumulated error produces order quantities
/// that violate a venue's tick size — silently rounded to something you did not
/// intend, or rejected outright. Money arithmetic is exact here by construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Price(pub Decimal);

/// A quantity, in base units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Quantity(pub Decimal);

impl fmt::Display for Price {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Display for Quantity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

// ---------------------------------------------------------------------------
// Identifiers
// ---------------------------------------------------------------------------

/// A venue-qualified instrument, e.g. `BTC-USD`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Symbol(String);

impl Symbol {
    pub fn new(s: impl Into<String>) -> Result<Self> {
        let s = s.into().to_uppercase();
        // Instruments are `BASE-QUOTE`: a '-' with non-empty text on BOTH sides,
        // so `-USD` / `AB-` (an empty base or quote) are rejected rather than
        // persisted as a structurally-invalid identifier. The '-' also lets the
        // CLI tell an instrument from a reserved subcommand word (`quant backfill
        // status` vs `quant backfill BTC-USD`) — see docs/cli/index.md.
        let paired = s
            .split_once('-')
            .is_some_and(|(base, quote)| !base.is_empty() && !quote.is_empty());
        if !paired || s.len() < 3 {
            return Err(Error::InvalidSymbol(s));
        }
        // Defense-in-depth: a Symbol is used verbatim as a path component (the
        // catalogue and object-store directories key on it), so reject
        // path-traversal characters at the boundary even though the object-store
        // layer normalizes too. No real BASE-QUOTE instrument contains `/`, `\`,
        // or `..`, so this constrains nothing legitimate.
        if s.contains('/') || s.contains('\\') || s.contains("..") {
            return Err(Error::InvalidSymbol(s));
        }
        Ok(Symbol(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The quote side of a `BASE-QUOTE` symbol — the text after the first `-`
    /// (`USD` in `BTC-USD`). For a **single-dash spot pair** (the money path
    /// today) this is the settlement / cash currency, used to key per-currency
    /// cash and to value a position for FX. For a multi-dash symbol (a
    /// prediction-market ticker like `INXD-23DEC29-B5000`, not yet on the money
    /// path) it returns the rest of the string, which is not a currency —
    /// `Portfolio` falls back to the base currency in that case. `Symbol::new`
    /// guarantees a non-empty quote, so this never returns an empty string.
    pub fn quote_str(&self) -> &str {
        self.0.split_once('-').map(|(_, q)| q).unwrap_or(&self.0)
    }

    /// The instrument's asset class. Today the catalogue is entirely crypto
    /// spot, so this returns `Crypto`; per-class symbology parsing (option OCC
    /// symbols, futures expiries, …) lands with each phase — see
    /// docs/planning/multi-asset.md.
    pub fn asset_class(&self) -> AssetClass {
        AssetClass::Crypto
    }
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which venue a piece of data or an order belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Venue {
    Coinbase,
    Kraken,
    Binance,
    Massive,
    /// Kalshi — US-regulated event-contract exchange (prediction markets).
    Kalshi,
    /// Polymarket US — the US entity (distinct from International: different
    /// regulatory/registration and, in general, endpoints/settlement).
    #[serde(rename = "polymarket_us")]
    PolymarketUs,
    /// Polymarket International — the non-US entity.
    #[serde(rename = "polymarket_intl")]
    PolymarketIntl,
}

impl Venue {
    pub fn as_str(&self) -> &'static str {
        match self {
            Venue::Coinbase => "coinbase",
            Venue::Kraken => "kraken",
            Venue::Binance => "binance",
            Venue::Massive => "massive",
            Venue::Kalshi => "kalshi",
            Venue::PolymarketUs => "polymarket_us",
            Venue::PolymarketIntl => "polymarket_intl",
        }
    }

    /// Whether this venue is a prediction / event-contract market — the seam a
    /// class-aware adapter (and `AssetClass::PredictionMarket`) keys on.
    pub fn is_prediction_market(&self) -> bool {
        matches!(
            self,
            Venue::Kalshi | Venue::PolymarketUs | Venue::PolymarketIntl
        )
    }
}

impl fmt::Display for Venue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Venue {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_lowercase().as_str() {
            "coinbase" => Ok(Venue::Coinbase),
            "kraken" => Ok(Venue::Kraken),
            "binance" => Ok(Venue::Binance),
            "massive" => Ok(Venue::Massive),
            "kalshi" => Ok(Venue::Kalshi),
            "polymarket_us" => Ok(Venue::PolymarketUs),
            "polymarket_intl" => Ok(Venue::PolymarketIntl),
            other => Err(Error::UnknownVenue(other.to_string())),
        }
    }
}

/// The asset class of an instrument.
///
/// The seam the domain generalizes along — today every catalogued instrument is
/// **crypto spot**, and this is *descriptive only*: nothing dispatches on it
/// yet, so behaviour is unchanged. Forex/Futures/Options/Equities/Prediction
/// markets add their own attributes and class-aware valuation in later phases.
/// See docs/planning/multi-asset.md.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum AssetClass {
    /// Spot crypto (BASE-QUOTE) — the only class the catalogue holds today.
    #[default]
    Crypto,
    Forex,
    Future,
    Option,
    Equity,
    /// Prediction / event-contract markets (e.g. Polymarket, Kalshi): a contract
    /// that settles to a **bounded** payout — a binary resolves to 0 or 1, a
    /// scalar to a value within a fixed range. Valuation is the payout, not a
    /// price × size, so it gets its own class-aware handling (see multi-asset.md).
    #[serde(rename = "prediction_market")]
    PredictionMarket,
}

impl AssetClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            AssetClass::Crypto => "crypto",
            AssetClass::Forex => "forex",
            AssetClass::Future => "future",
            AssetClass::Option => "option",
            AssetClass::Equity => "equity",
            AssetClass::PredictionMarket => "prediction_market",
        }
    }
}

impl fmt::Display for AssetClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------

/// A bar interval.
///
/// TEACHES (Rust): an `enum` makes the set of valid timeframes closed. A
/// `&str` would let `"1hour"`, `"1H"` and `"60m"` all exist as distinct,
/// silently-wrong values; here they either parse into one variant or fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Timeframe {
    M1,
    M5,
    M15,
    H1,
    H6,
    D1,
}

impl Timeframe {
    /// Duration in seconds.
    pub const fn seconds(self) -> i64 {
        match self {
            Timeframe::M1 => 60,
            Timeframe::M5 => 300,
            Timeframe::M15 => 900,
            Timeframe::H1 => 3_600,
            Timeframe::H6 => 21_600,
            Timeframe::D1 => 86_400,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Timeframe::M1 => "1m",
            Timeframe::M5 => "5m",
            Timeframe::M15 => "15m",
            Timeframe::H1 => "1h",
            Timeframe::H6 => "6h",
            Timeframe::D1 => "1d",
        }
    }

    /// The bucket start containing `ts`, aligned to the Unix epoch.
    ///
    /// Alignment is to the epoch rather than to the local day, so that a bar
    /// built from ticks and a bar fetched from the venue land on the same
    /// boundary. Disagreement here is the silent divergence described in
    /// docs/architecture/index.md.
    pub fn bucket_start(self, ts: DateTime<Utc>) -> DateTime<Utc> {
        let secs = ts.timestamp();
        let aligned = secs - secs.rem_euclid(self.seconds());
        Utc.timestamp_opt(aligned, 0).single().expect("valid epoch")
    }
}

impl fmt::Display for Timeframe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Timeframe {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_lowercase().as_str() {
            "1m" | "m1" => Ok(Timeframe::M1),
            "5m" | "m5" => Ok(Timeframe::M5),
            "15m" | "m15" => Ok(Timeframe::M15),
            "1h" | "h1" => Ok(Timeframe::H1),
            "6h" | "h6" => Ok(Timeframe::H6),
            "1d" | "d1" => Ok(Timeframe::D1),
            other => Err(Error::UnknownTimeframe(other.to_string())),
        }
    }
}

/// A half-open time range `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeRange {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl TimeRange {
    pub fn new(start: DateTime<Utc>, end: DateTime<Utc>) -> Result<Self> {
        if end <= start {
            return Err(Error::EmptyRange { start, end });
        }
        Ok(TimeRange { start, end })
    }

    pub fn contains(&self, ts: DateTime<Utc>) -> bool {
        ts >= self.start && ts < self.end
    }
}

// ---------------------------------------------------------------------------
// Bar
// ---------------------------------------------------------------------------

/// One OHLCV bar.
///
/// **Two timestamps, deliberately.** Venues (Coinbase included) key candles by
/// the bucket's *start*. If that were used as the event time, a guard of
/// `bar.ts <= now` would admit a bar at 14:00:00 that already contains the
/// close, high and low for the whole 14:00–15:00 hour — a full hour of
/// lookahead, invisible to every downstream check, producing an excellent
/// backtest and no live performance.
///
/// So `ts_close` is the event time. `ts_open` is retained because it is what
/// the venue returns and what the catalogue is partitioned by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bar {
    pub venue: Venue,
    pub symbol: Symbol,
    pub timeframe: Timeframe,
    /// Bucket start — what the venue reports.
    pub ts_open: DateTime<Utc>,
    /// Bucket end — **the event timestamp**. Never use `ts_open` for ordering.
    pub ts_close: DateTime<Utc>,
    pub open: Price,
    pub high: Price,
    pub low: Price,
    pub close: Price,
    pub volume: Quantity,
}

impl Bar {
    /// Build a bar from a bucket start, deriving `ts_close` from the timeframe.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        venue: Venue,
        symbol: Symbol,
        timeframe: Timeframe,
        ts_open: DateTime<Utc>,
        open: Price,
        high: Price,
        low: Price,
        close: Price,
        volume: Quantity,
    ) -> Self {
        let ts_close = ts_open + chrono::Duration::seconds(timeframe.seconds());
        Bar {
            venue,
            symbol,
            timeframe,
            ts_open,
            ts_close,
            open,
            high,
            low,
            close,
            volume,
        }
    }

    /// Structural sanity, per `DATA.BAD_OHLC`.
    ///
    /// Venues do return malformed bars. Finding that during a backtest is
    /// confusing; finding it in `quant backfill verify` takes seconds.
    pub fn is_well_formed(&self) -> bool {
        // Prices must be POSITIVE. Ordering alone lets an all-zero (or all-
        // negative) bar pass — and since this is the ingress accept/reject
        // filter, such a bar reaches the catalogue and later marks a position at
        // 0, a silent catastrophic mark. `low > 0` forces all four prices
        // positive given the ordering below. (Every catalogued instrument is
        // crypto spot; a future class allowing negatives would gate this.)
        self.low.0 > Decimal::ZERO
            && self.high >= self.low
            && self.high >= self.open
            && self.high >= self.close
            && self.low <= self.open
            && self.low <= self.close
            && self.volume.0 >= Decimal::ZERO
            && self.ts_close > self.ts_open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn px(v: Decimal) -> Price {
        Price(v)
    }

    #[test]
    fn symbol_requires_a_pair_separator() {
        assert!(Symbol::new("BTC-USD").is_ok());
        assert!(Symbol::new("btc-usd").is_ok(), "case is normalized");
        assert_eq!(Symbol::new("btc-usd").unwrap().as_str(), "BTC-USD");
        assert!(Symbol::new("BTC").is_err(), "no separator");
        assert!(Symbol::new("status").is_err(), "reserved CLI word");
        assert!(Symbol::new("-USD").is_err(), "empty base side");
        assert!(Symbol::new("AB-").is_err(), "empty quote side");
        assert!(
            Symbol::new("INXD-23DEC29-B5000").is_ok(),
            "a multi-dash prediction-market ticker still has non-empty sides"
        );
    }

    #[test]
    fn symbol_rejects_path_traversal() {
        // A Symbol is a path component, so `/`, `\`, and `..` must not survive
        // the constructor even though they satisfy the BASE-QUOTE shape.
        assert!(Symbol::new("AB/../CD-USD").is_err(), "slash + dot-dot");
        assert!(Symbol::new("../ETH-USD").is_err(), "leading traversal");
        assert!(Symbol::new("BTC-..").is_err(), "dot-dot quote");
        assert!(Symbol::new("BTC-US/D").is_err(), "embedded slash");
        assert!(Symbol::new("BTC\\-USD").is_err(), "backslash");
    }

    #[test]
    fn asset_class_defaults_to_crypto() {
        assert_eq!(AssetClass::default(), AssetClass::Crypto);
        // Every catalogued instrument is crypto spot today.
        assert_eq!(
            Symbol::new("BTC-USD").unwrap().asset_class(),
            AssetClass::Crypto
        );
    }

    #[test]
    fn venue_str_serde_and_predicate_agree() {
        use std::str::FromStr;
        for (v, s, pm) in [
            (Venue::Coinbase, "coinbase", false),
            (Venue::Kalshi, "kalshi", true),
            (Venue::PolymarketUs, "polymarket_us", true),
            (Venue::PolymarketIntl, "polymarket_intl", true),
        ] {
            // as_str, FromStr, and serde all agree on the wire name — so the
            // catalogue path (as_str) and the API (serde) never disagree.
            assert_eq!(v.as_str(), s);
            assert_eq!(Venue::from_str(s).unwrap(), v);
            assert_eq!(serde_json::to_string(&v).unwrap(), format!("\"{s}\""));
            assert_eq!(
                serde_json::from_str::<Venue>(&format!("\"{s}\"")).unwrap(),
                v
            );
            assert_eq!(v.is_prediction_market(), pm);
        }
        assert!(Venue::from_str("nope").is_err());
    }

    #[test]
    fn asset_class_serde_and_str_round_trip() {
        for (c, s) in [
            (AssetClass::Crypto, "crypto"),
            (AssetClass::Forex, "forex"),
            (AssetClass::Future, "future"),
            (AssetClass::Option, "option"),
            (AssetClass::Equity, "equity"),
            (AssetClass::PredictionMarket, "prediction_market"),
        ] {
            assert_eq!(c.as_str(), s);
            assert_eq!(serde_json::to_string(&c).unwrap(), format!("\"{s}\""));
            assert_eq!(
                serde_json::from_str::<AssetClass>(&format!("\"{s}\"")).unwrap(),
                c
            );
        }
    }

    #[test]
    fn timeframe_round_trips() {
        for tf in [
            Timeframe::M1,
            Timeframe::M5,
            Timeframe::M15,
            Timeframe::H1,
            Timeframe::H6,
            Timeframe::D1,
        ] {
            assert_eq!(tf.as_str().parse::<Timeframe>().unwrap(), tf);
        }
    }

    #[test]
    fn bucket_start_aligns_to_the_epoch() {
        // 2024-01-01T14:37:12Z -> 14:00:00Z for H1
        let ts = Utc.timestamp_opt(1_704_119_832, 0).unwrap();
        let start = Timeframe::H1.bucket_start(ts);
        assert_eq!(start.timestamp() % 3_600, 0);
        assert!(start <= ts);
        assert!(ts < start + chrono::Duration::hours(1));
    }

    #[test]
    fn bucket_start_is_idempotent() {
        let ts = Utc.timestamp_opt(1_704_119_832, 0).unwrap();
        let once = Timeframe::H1.bucket_start(ts);
        assert_eq!(Timeframe::H1.bucket_start(once), once);
    }

    /// The invariant the whole lookahead argument rests on.
    #[test]
    fn ts_close_is_one_interval_after_ts_open() {
        let open = Utc.timestamp_opt(1_704_117_600, 0).unwrap();
        let bar = Bar::new(
            Venue::Coinbase,
            Symbol::new("BTC-USD").unwrap(),
            Timeframe::H1,
            open,
            px(dec!(100)),
            px(dec!(110)),
            px(dec!(90)),
            px(dec!(105)),
            Quantity(dec!(1)),
        );
        assert_eq!(bar.ts_close, open + chrono::Duration::hours(1));
        assert!(bar.ts_close > bar.ts_open);
    }

    #[test]
    fn malformed_bars_are_rejected() {
        let open = Utc.timestamp_opt(1_704_117_600, 0).unwrap();
        let sym = Symbol::new("BTC-USD").unwrap();
        let mk = |o, h, l, c| {
            Bar::new(
                Venue::Coinbase,
                sym.clone(),
                Timeframe::H1,
                open,
                px(o),
                px(h),
                px(l),
                px(c),
                Quantity(dec!(1)),
            )
        };

        assert!(mk(dec!(100), dec!(110), dec!(90), dec!(105)).is_well_formed());
        assert!(
            !mk(dec!(100), dec!(90), dec!(95), dec!(105)).is_well_formed(),
            "high below low"
        );
        assert!(
            !mk(dec!(100), dec!(101), dec!(90), dec!(105)).is_well_formed(),
            "close above high"
        );
        // Prices must be POSITIVE — an all-zero (or well-ordered negative) bar
        // satisfies every ordering clause but would mark a position at 0.
        assert!(
            !mk(dec!(0), dec!(0), dec!(0), dec!(0)).is_well_formed(),
            "a zero-price bar is malformed"
        );
        assert!(
            !mk(dec!(-100), dec!(-90), dec!(-110), dec!(-95)).is_well_formed(),
            "negative prices are malformed for a spot instrument"
        );
    }

    #[test]
    fn empty_ranges_are_rejected() {
        let a = Utc.timestamp_opt(1_704_117_600, 0).unwrap();
        assert!(TimeRange::new(a, a).is_err());
        assert!(TimeRange::new(a + chrono::Duration::hours(1), a).is_err());
        assert!(TimeRange::new(a, a + chrono::Duration::hours(1)).is_ok());
    }
}
