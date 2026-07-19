//! Position and P&L accounting.

use rust_decimal::Decimal;

use crate::core::event::{Fill, Side};
use crate::core::{Price, Quantity};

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

    /// Mark-to-market equity at `price`.
    pub fn equity(&self, price: Price) -> Decimal {
        self.cash + self.qty * price.0
    }

    pub fn unrealized(&self, price: Price) -> Decimal {
        if self.qty.is_zero() {
            Decimal::ZERO
        } else {
            (price.0 - self.avg_price) * self.qty
        }
    }

    /// Apply a fill. Cash and position move together, so equity is continuous
    /// across a trade except for the fee.
    pub fn apply(&mut self, fill: &Fill) {
        let notional = fill.price.0 * fill.qty.0;
        self.fees_paid += fill.fee.0;
        self.cash -= fill.fee.0;

        match fill.side {
            Side::Buy => {
                // Weighted average entry.
                let new_qty = self.qty + fill.qty.0;
                if !new_qty.is_zero() {
                    self.avg_price = (self.avg_price * self.qty + notional) / new_qty;
                }
                self.qty = new_qty;
                self.cash -= notional;
            }
            Side::Sell => {
                let closing = std::cmp::min(fill.qty.0, self.qty);
                self.realized += (fill.price.0 - self.avg_price) * closing;
                self.qty -= fill.qty.0;
                self.cash += notional;
                if self.qty.is_zero() {
                    self.avg_price = Decimal::ZERO;
                }
            }
        }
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

    #[test]
    fn unrealized_tracks_the_mark() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(2), dec!(100), dec!(0)));
        assert_eq!(p.unrealized(Price(dec!(110))), dec!(20));
        assert_eq!(p.unrealized(Price(dec!(90))), dec!(-20));
    }
}
