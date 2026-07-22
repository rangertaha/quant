//! FX conversion for reporting equity across currencies.
//!
//! Phase 2 of [multi-asset](../../docs/planning/multi-asset.md): a position is
//! valued in its instrument's **quote** currency; the account reports in a single
//! **base** currency (`[account].base_currency`). Converting between them needs a
//! rate table. `FxRates` is that table — a pure value populated by an FX ingress
//! source (a future plugin), with the conversion arithmetic in one place.
//!
//! Behaviour-preserving for the crypto-spot case: when quote == base (every
//! instrument today is `*-USD` and the account reports USD), [`FxRates::convert`]
//! returns the amount unchanged and no rate is ever consulted.

use std::collections::HashMap;

use rust_decimal::Decimal;

use crate::core::instrument::Currency;

/// A table of FX rates. A stored rate for `(from, to)` means **1 `from` = rate
/// `to`**. Setting a rate also stores its inverse, so a single feed of `EUR→USD`
/// answers `USD→EUR` too. Same-currency conversion is always identity and needs
/// no stored rate.
#[derive(Debug, Clone, Default)]
pub struct FxRates {
    rates: HashMap<(Currency, Currency), Decimal>,
}

impl FxRates {
    pub fn new() -> Self {
        Self::default()
    }

    /// An FX table pre-seeded with the USD-pegged stablecoins Coinbase quotes in
    /// (`USDT`, `USDC`) at 1:1 to `USD`.
    ///
    /// A `*-USDT` / `*-USDC` book then values correctly against a USD base — a
    /// Coinbase USD stablecoin is a dollar for accounting, the same 1:1 the
    /// account always applied to it. What this deliberately does NOT seed is a
    /// genuinely foreign quote (`EUR`, `GBP`, or a crypto quote like `ETH-BTC`):
    /// those have no rate, so `equity_in` returns `None` and the account halts
    /// (fail-safe) until a real rate feed exists — rather than silently valuing
    /// them 1:1, which is wrong by the whole exchange rate.
    pub fn with_usd_pegged() -> Self {
        let mut fx = Self::new();
        if let Ok(usd) = Currency::new("USD") {
            for peg in ["USDT", "USDC"] {
                if let Ok(c) = Currency::new(peg) {
                    fx.set(c, usd.clone(), Decimal::ONE);
                }
            }
        }
        fx
    }

    /// Record `1 from = rate to` (and the inverse `1 to = 1/rate from`). A
    /// zero or negative rate is meaningless as a price and is ignored — a bad
    /// tick must not poison the table with a rate that would zero out equity.
    ///
    /// The stored inverse is `1/rate` rounded to `Decimal`'s precision, so for a
    /// rate whose reciprocal does not terminate in base-10 (e.g. `3`) a
    /// round-trip is not exactly identity (`3 → 0.333… → 0.999…`). This is
    /// inherent to fixed-point division and sub-1e-27 in magnitude — immaterial to
    /// equity reporting; treat converted equity as accurate to that tolerance, not
    /// bit-exact across a round-trip.
    pub fn set(&mut self, from: Currency, to: Currency, rate: Decimal) {
        if rate <= Decimal::ZERO {
            return;
        }
        self.rates
            .insert((to.clone(), from.clone()), Decimal::ONE / rate);
        self.rates.insert((from, to), rate);
    }

    /// Convert `amount` from `from` into `to`. Same currency → unchanged.
    /// Returns `None` when no rate is known — the caller decides how to treat a
    /// missing rate rather than silently assuming 1 across currencies (which
    /// would misreport equity).
    pub fn convert(&self, amount: Decimal, from: &Currency, to: &Currency) -> Option<Decimal> {
        if from == to {
            return Some(amount);
        }
        self.rates
            .get(&(from.clone(), to.clone()))
            .map(|rate| amount * rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ccy(s: &str) -> Currency {
        Currency::new(s).unwrap()
    }

    #[test]
    fn same_currency_is_identity_without_a_rate() {
        let fx = FxRates::new();
        assert_eq!(
            fx.convert(Decimal::from(100), &ccy("USD"), &ccy("USD")),
            Some(Decimal::from(100))
        );
    }

    #[test]
    fn usd_pegged_values_stablecoins_at_one_but_not_foreign() {
        let fx = FxRates::with_usd_pegged();
        // USDT/USDC value at 1:1 to USD — a USD-denominated Coinbase product.
        for peg in ["USDT", "USDC"] {
            assert_eq!(
                fx.convert(Decimal::from(100), &ccy(peg), &ccy("USD")),
                Some(Decimal::from(100)),
                "{peg} is a dollar"
            );
        }
        // A genuinely foreign quote has NO rate — the caller (equity_in) then
        // returns None and the account halts, rather than value it 1:1.
        assert_eq!(
            fx.convert(Decimal::from(100), &ccy("EUR"), &ccy("USD")),
            None
        );
        assert_eq!(fx.convert(Decimal::from(1), &ccy("BTC"), &ccy("USD")), None);
    }

    #[test]
    fn missing_rate_is_none_not_one() {
        let fx = FxRates::new();
        assert_eq!(
            fx.convert(Decimal::from(100), &ccy("EUR"), &ccy("USD")),
            None
        );
    }

    #[test]
    fn set_stores_the_rate_and_its_inverse() {
        let mut fx = FxRates::new();
        // 1 EUR = 1.10 USD
        fx.set(ccy("EUR"), ccy("USD"), Decimal::new(110, 2));
        assert_eq!(
            fx.convert(Decimal::from(100), &ccy("EUR"), &ccy("USD")),
            Some(Decimal::from(110))
        );
        // inverse: 110 USD back to EUR = 100
        assert_eq!(
            fx.convert(Decimal::from(110), &ccy("USD"), &ccy("EUR")),
            Some(Decimal::from(100))
        );
    }

    #[test]
    fn nonpositive_rate_is_ignored() {
        let mut fx = FxRates::new();
        fx.set(ccy("EUR"), ccy("USD"), Decimal::ZERO);
        fx.set(ccy("EUR"), ccy("USD"), Decimal::from(-1));
        assert_eq!(
            fx.convert(Decimal::from(100), &ccy("EUR"), &ccy("USD")),
            None
        );
    }
}
