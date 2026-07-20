//! Currency and the multi-asset `Instrument` model.
//!
//! Phase 2 of [multi-asset](../../docs/planning/multi-asset.md): the domain
//! generalizes from a bare `BASE-QUOTE` `Symbol` string to an `Instrument` that
//! carries its asset class and the attributes that class needs. Today the
//! catalogue is entirely **crypto spot**, so `Instrument::from_symbol` fills the
//! spot shape (base/quote currencies split from the symbol, unit multiplier);
//! futures/options add `expiry`/`strike`/`right`/`underlying` in later phases.
//!
//! This is additive — `Symbol` stays the identifier everywhere; nothing on the
//! money path consumes `Instrument` yet, so behaviour is unchanged.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::core::types::{AssetClass, Symbol};
use crate::core::{Error, Result};

/// A currency code — the unit a `Price` is denominated in (quote) or a position
/// is held in (base). Open-ended (USD, EUR, BTC, ETH, …), so a validated newtype
/// rather than an enum.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Currency(String);

impl Currency {
    /// Validate and normalize a currency code (uppercased; alphanumeric only).
    pub fn new(s: impl Into<String>) -> Result<Self> {
        let s = s.into().to_uppercase();
        if s.is_empty() || !s.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(Error::InvalidCurrency(s));
        }
        Ok(Currency(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Currency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// An instrument: the identifier plus its asset class and class attributes.
///
/// Only the spot fields are populated today; the option/future fields arrive
/// with their phases (they'd extend this struct behind `Option`), keeping the
/// spot path unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instrument {
    pub symbol: Symbol,
    pub class: AssetClass,
    /// The asset held (BTC in `BTC-USD`).
    pub base: Currency,
    /// The currency the price is quoted in (USD in `BTC-USD`).
    pub quote: Currency,
    /// Contract multiplier — 1 for spot; contract size for futures/options.
    pub multiplier: Decimal,
}

impl Instrument {
    /// Derive the spot instrument from a `BASE-QUOTE` symbol — the only shape the
    /// catalogue holds today. `base`/`quote` come from the two sides of the `-`,
    /// the class from [`Symbol::asset_class`], and the multiplier is 1.
    pub fn from_symbol(symbol: Symbol) -> Result<Self> {
        let s = symbol.as_str();
        let (base, quote) = s
            .split_once('-')
            .ok_or_else(|| Error::InvalidSymbol(s.to_string()))?;
        let class = symbol.asset_class();
        Ok(Instrument {
            base: Currency::new(base)?,
            quote: Currency::new(quote)?,
            multiplier: Decimal::ONE,
            class,
            symbol,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn currency_validates_and_normalizes() {
        assert_eq!(Currency::new("usd").unwrap().as_str(), "USD");
        assert_eq!(Currency::new("BTC").unwrap().as_str(), "BTC");
        assert!(Currency::new("").is_err());
        assert!(Currency::new("US$").is_err(), "non-alphanumeric rejected");
    }

    #[test]
    fn instrument_from_a_spot_symbol() {
        let inst = Instrument::from_symbol(Symbol::new("BTC-USD").unwrap()).unwrap();
        assert_eq!(inst.class, AssetClass::Crypto);
        assert_eq!(inst.base.as_str(), "BTC");
        assert_eq!(inst.quote.as_str(), "USD");
        assert_eq!(inst.multiplier, Decimal::ONE);
    }
}
