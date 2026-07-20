//! Position and P&L accounting.

use rust_decimal::Decimal;

use crate::core::event::{Fill, Side};
use crate::core::{Currency, FxRates, Price, Quantity};

/// Cash and one instrument's position.
///
/// M1 is single-instrument; sleeves and shadow books arrive at M3.
#[derive(Debug, Clone)]
pub struct Portfolio {
    pub cash: Decimal,
    pub qty: Decimal,
    pub avg_price: Decimal,
    pub realized: Decimal,
    pub fees_paid: Decimal,
    pub starting_cash: Decimal,
}

impl Portfolio {
    pub fn new(starting_cash: Decimal) -> Self {
        Portfolio {
            cash: starting_cash,
            qty: Decimal::ZERO,
            avg_price: Decimal::ZERO,
            realized: Decimal::ZERO,
            fees_paid: Decimal::ZERO,
            starting_cash,
        }
    }

    /// Mark-to-market equity at `price`, in the instrument's quote currency.
    pub fn equity(&self, price: Price) -> Decimal {
        self.cash + self.qty * price.0
    }

    /// Mark-to-market equity converted into a reporting `base` currency.
    ///
    /// [`equity`](Self::equity) is denominated in the instrument's `quote`
    /// currency; the account reports one base currency ([`account.base_currency`]
    /// in config). When `quote == base` — every instrument today is `*-USD` with a
    /// USD account — this is exactly `equity(price)` and no rate is consulted, so
    /// the single-currency money path is unchanged. Otherwise it converts via
    /// `fx`, returning `None` when the required rate is unknown rather than
    /// misreporting equity at an assumed 1.
    ///
    /// [`account.base_currency`]: crate::config::AccountConfig
    pub fn equity_in(
        &self,
        price: Price,
        quote: &Currency,
        base: &Currency,
        fx: &FxRates,
    ) -> Option<Decimal> {
        fx.convert(self.equity(price), quote, base)
    }

    pub fn unrealized(&self, price: Price) -> Decimal {
        if self.qty.is_zero() {
            Decimal::ZERO
        } else {
            (price.0 - self.avg_price) * self.qty
        }
    }

    /// Apply a fill, on either side, from any starting position.
    ///
    /// Split into a CLOSING portion (when the fill opposes the current
    /// position) and an OPENING portion (the remainder). Handling only the
    /// long side is a bug that hides until the first short: without an opening
    /// basis, `unrealized` on a short of 1 @ 100 marked at 110 reports -110
    /// rather than -10, and every drawdown and daily-loss check downstream
    /// inherits the error.
    pub fn apply(&mut self, fill: &Fill) {
        let signed = match fill.side {
            Side::Buy => fill.qty.0,
            Side::Sell => -fill.qty.0,
        };
        let price = fill.price.0;

        // Cash and fees move the same way regardless of direction.
        self.cash -= signed * price;
        self.cash -= fill.fee.0;
        self.fees_paid += fill.fee.0;

        let opposing =
            !self.qty.is_zero() && (signed > Decimal::ZERO) != (self.qty > Decimal::ZERO);

        if opposing {
            // Close up to the existing position, realizing against the basis.
            let closing = std::cmp::min(signed.abs(), self.qty.abs());
            let closed_signed = if self.qty > Decimal::ZERO {
                closing
            } else {
                -closing
            };
            self.realized += (price - self.avg_price) * closed_signed;

            let new_qty = self.qty + signed;

            if new_qty.is_zero() {
                self.qty = Decimal::ZERO;
                self.avg_price = Decimal::ZERO;
                return;
            }
            if (new_qty > Decimal::ZERO) != (self.qty > Decimal::ZERO) {
                // Flipped past flat: the remainder OPENS at this price.
                self.avg_price = price;
            }
            self.qty = new_qty;
            return;
        }

        // Same direction (or opening from flat): re-average the basis.
        let new_qty = self.qty + signed;
        if new_qty.is_zero() {
            self.qty = Decimal::ZERO;
            self.avg_price = Decimal::ZERO;
            return;
        }
        self.avg_price = (self.avg_price * self.qty + price * signed) / new_qty;
        self.qty = new_qty;
    }

    pub fn position(&self) -> Quantity {
        Quantity(self.qty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Symbol;
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;

    fn fill(side: Side, qty: Decimal, price: Decimal, fee: Decimal) -> Fill {
        Fill {
            ts: Utc.timestamp_opt(0, 0).unwrap(),
            symbol: Symbol::new("BTC-USD").unwrap(),
            side,
            qty: Quantity(qty),
            price: Price(price),
            fee: Price(fee),
        }
    }

    #[test]
    fn a_buy_moves_cash_into_position() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(1), dec!(100), dec!(0.6)));

        assert_eq!(p.qty, dec!(1));
        assert_eq!(p.avg_price, dec!(100));
        assert_eq!(p.cash, dec!(9899.4)); // 10000 - 100 - 0.6
        assert_eq!(p.fees_paid, dec!(0.6));
    }

    /// Equity must be continuous across a trade, less the fee. If it jumps,
    /// the accounting is wrong and every metric downstream is fiction.
    #[test]
    fn equity_is_continuous_across_a_trade_except_for_fees() {
        let mut p = Portfolio::new(dec!(10000));
        let before = p.equity(Price(dec!(100)));
        p.apply(&fill(Side::Buy, dec!(1), dec!(100), dec!(0.6)));
        let after = p.equity(Price(dec!(100)));
        assert_eq!(before - after, dec!(0.6), "only the fee should be lost");
    }

    #[test]
    fn a_round_trip_realizes_the_move() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(1), dec!(100), dec!(0)));
        p.apply(&fill(Side::Sell, dec!(1), dec!(110), dec!(0)));

        assert_eq!(p.qty, dec!(0));
        assert_eq!(p.realized, dec!(10));
        assert_eq!(p.cash, dec!(10010));
        assert_eq!(p.equity(Price(dec!(110))), dec!(10010));
    }

    #[test]
    fn averaging_up_weights_by_quantity() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(1), dec!(100), dec!(0)));
        p.apply(&fill(Side::Buy, dec!(1), dec!(200), dec!(0)));
        assert_eq!(p.avg_price, dec!(150));
    }

    /// Opening a SHORT must record a basis. Without it, unrealized on a short
    /// of 1 @ 100 marked at 110 reports -110 instead of -10, and every
    /// drawdown and daily-loss check inherits the error.
    #[test]
    fn opening_a_short_records_its_basis() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Sell, dec!(1), dec!(100), dec!(0)));
        assert_eq!(p.qty, dec!(-1));
        assert_eq!(p.avg_price, dec!(100), "a short needs a basis too");
        assert_eq!(p.unrealized(Price(dec!(110))), dec!(-10));
        assert_eq!(p.unrealized(Price(dec!(90))), dec!(10));
    }

    #[test]
    fn covering_a_short_realizes_the_gain() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Sell, dec!(2), dec!(100), dec!(0)));
        p.apply(&fill(Side::Buy, dec!(1), dec!(90), dec!(0)));
        assert_eq!(p.qty, dec!(-1));
        assert_eq!(p.realized, dec!(10), "bought back 10 cheaper");
        assert_eq!(p.avg_price, dec!(100), "basis unchanged by a partial cover");
    }

    #[test]
    fn covering_a_short_fully_returns_to_flat() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Sell, dec!(1), dec!(100), dec!(0)));
        p.apply(&fill(Side::Buy, dec!(1), dec!(90), dec!(0)));
        assert_eq!(p.qty, dec!(0));
        assert_eq!(p.avg_price, dec!(0));
        assert_eq!(p.realized, dec!(10));
        assert_eq!(p.cash, dec!(10010));
    }

    /// A flip past flat closes the old position and OPENS the new one at the
    /// fill price. Keeping the old basis reports phantom P&L on a position
    /// that was just opened at the mark.
    #[test]
    fn a_flip_closes_then_reopens_at_the_new_price() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(1), dec!(100), dec!(0)));
        p.apply(&fill(Side::Sell, dec!(2), dec!(110), dec!(0)));

        assert_eq!(p.qty, dec!(-1), "long 1 -> short 1");
        assert_eq!(p.realized, dec!(10), "the long leg realized +10");
        assert_eq!(p.avg_price, dec!(110), "the short opened at 110, not 100");
        assert_eq!(
            p.unrealized(Price(dec!(110))),
            dec!(0),
            "a position opened at the mark has no unrealized P&L"
        );
    }

    #[test]
    fn averaging_down_a_short_weights_by_quantity() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Sell, dec!(1), dec!(100), dec!(0)));
        p.apply(&fill(Side::Sell, dec!(1), dec!(200), dec!(0)));
        assert_eq!(p.qty, dec!(-2));
        assert_eq!(p.avg_price, dec!(150));
    }

    #[test]
    fn a_short_round_trip_leaves_cash_correct() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Sell, dec!(2), dec!(100), dec!(0)));
        assert_eq!(p.cash, dec!(10200));
        p.apply(&fill(Side::Buy, dec!(2), dec!(90), dec!(0)));
        assert_eq!(p.cash, dec!(10020), "+20 profit on 2 units");
        assert_eq!(p.equity(Price(dec!(90))), dec!(10020));
    }

    #[test]
    fn unrealized_tracks_the_mark() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(2), dec!(100), dec!(0)));
        assert_eq!(p.unrealized(Price(dec!(110))), dec!(20));
        assert_eq!(p.unrealized(Price(dec!(90))), dec!(-20));
    }

    #[test]
    fn equity_in_matches_equity_when_quote_is_the_base() {
        // The crypto-spot case today: BTC-USD, USD account. Identity, no rate.
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(2), dec!(100), dec!(0)));
        let usd = Currency::new("USD").unwrap();
        let fx = FxRates::new();
        assert_eq!(
            p.equity_in(Price(dec!(110)), &usd, &usd, &fx),
            Some(p.equity(Price(dec!(110)))),
        );
    }

    #[test]
    fn equity_in_converts_a_foreign_quote_to_the_base() {
        // A EUR-quoted instrument reported into a USD account at 1 EUR = 1.10 USD.
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(2), dec!(100), dec!(0)));
        let (eur, usd) = (Currency::new("EUR").unwrap(), Currency::new("USD").unwrap());
        let mut fx = FxRates::new();
        fx.set(eur.clone(), usd.clone(), dec!(1.10));
        let quote_equity = p.equity(Price(dec!(110))); // 10000 in EUR
        assert_eq!(
            p.equity_in(Price(dec!(110)), &eur, &usd, &fx),
            Some(quote_equity * dec!(1.10)),
        );
    }

    #[test]
    fn equity_in_is_none_when_the_rate_is_missing() {
        let p = Portfolio::new(dec!(10000));
        let (eur, usd) = (Currency::new("EUR").unwrap(), Currency::new("USD").unwrap());
        let fx = FxRates::new();
        assert_eq!(p.equity_in(Price(dec!(110)), &eur, &usd, &fx), None);
    }
}
