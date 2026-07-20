//! Position and P&L accounting.

use std::collections::HashMap;

use rust_decimal::Decimal;

use crate::core::event::{Fill, Side};
use crate::core::{Currency, FxRates, Price, Symbol};

/// One instrument's holding: signed quantity, average entry (basis), and the
/// realized P&L and fees accrued on it. Cash lives on the [`Portfolio`] — a
/// position tracks only what is specific to the instrument.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Position {
    pub qty: Decimal,
    pub avg_price: Decimal,
    pub realized: Decimal,
    pub fees_paid: Decimal,
}

impl Position {
    /// Apply a fill, on either side, from any starting position, and return the
    /// **change to cash** (negative = cash out) so the owning `Portfolio` can
    /// move its single balance.
    ///
    /// Split into a CLOSING portion (when the fill opposes the current position)
    /// and an OPENING portion (the remainder). Handling only the long side is a
    /// bug that hides until the first short: without an opening basis,
    /// `unrealized` on a short of 1 @ 100 marked at 110 reports -110 rather than
    /// -10, and every drawdown and daily-loss check downstream inherits the error.
    fn apply(&mut self, fill: &Fill) -> Decimal {
        let signed = match fill.side {
            Side::Buy => fill.qty.0,
            Side::Sell => -fill.qty.0,
        };
        let price = fill.price.0;

        // Cash and fees move the same way regardless of direction.
        let cash_delta = -signed * price - fill.fee.0;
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
                return cash_delta;
            }
            if (new_qty > Decimal::ZERO) != (self.qty > Decimal::ZERO) {
                // Flipped past flat: the remainder OPENS at this price.
                self.avg_price = price;
            }
            self.qty = new_qty;
            return cash_delta;
        }

        // Same direction (or opening from flat): re-average the basis.
        let new_qty = self.qty + signed;
        if new_qty.is_zero() {
            self.qty = Decimal::ZERO;
            self.avg_price = Decimal::ZERO;
            return cash_delta;
        }
        self.avg_price = (self.avg_price * self.qty + price * signed) / new_qty;
        self.qty = new_qty;
        cash_delta
    }

    /// Unrealized P&L against a mark `price`.
    pub fn unrealized(&self, price: Price) -> Decimal {
        if self.qty.is_zero() {
            Decimal::ZERO
        } else {
            (price.0 - self.avg_price) * self.qty
        }
    }
}

/// Cash plus a position per instrument.
///
/// M1 was single-instrument; the book now holds a `Position` per [`Symbol`], so
/// one account can carry several instruments at once (the account view, and the
/// substrate for sleeves/shadow books). Cash is a **single balance** in the
/// account's currency — per-currency balances arrive with the FX ingress source
/// (see docs/planning/multi-asset.md); until then every instrument shares the
/// one quote currency and valuation is unchanged.
#[derive(Debug, Clone, Default)]
pub struct Portfolio {
    pub cash: Decimal,
    pub starting_cash: Decimal,
    positions: HashMap<Symbol, Position>,
}

impl Portfolio {
    pub fn new(starting_cash: Decimal) -> Self {
        Portfolio {
            cash: starting_cash,
            starting_cash,
            positions: HashMap::new(),
        }
    }

    /// Apply a fill to the position for `fill.symbol`, moving cash by the same
    /// amount. The instrument is taken from the fill, so a single book routes
    /// each fill to the right position with no caller plumbing.
    pub fn apply(&mut self, fill: &Fill) {
        let delta = self
            .positions
            .entry(fill.symbol.clone())
            .or_default()
            .apply(fill);
        self.cash += delta;
    }

    /// The position for `symbol` — a zeroed position if the book has never
    /// traded it (so callers can read `.qty`/`.avg_price` without an `Option`).
    pub fn position(&self, symbol: &Symbol) -> Position {
        self.positions.get(symbol).copied().unwrap_or_default()
    }

    /// Every held position, for callers that need to sweep the whole book
    /// (exposure, reporting). Includes positions that have returned to flat.
    pub fn positions(&self) -> impl Iterator<Item = (&Symbol, &Position)> {
        self.positions.iter()
    }

    /// Seed a position directly — used to reconstruct a book from a known
    /// holding (e.g. the supervisor's per-bot sleeve) rather than by replaying
    /// fills. Overwrites any existing position for `symbol`.
    pub fn seed_position(&mut self, symbol: Symbol, qty: Decimal, avg_price: Decimal) {
        self.positions.insert(
            symbol,
            Position {
                qty,
                avg_price,
                ..Position::default()
            },
        );
    }

    /// Mark-to-market equity: cash plus every position valued at the price the
    /// `mark` function returns for its symbol.
    ///
    /// A single-instrument book passes `|_| price` — every position (there is one)
    /// marks at that price, so this equals `cash + qty * price` exactly as before.
    /// A multi-instrument book passes a real per-symbol lookup.
    pub fn equity(&self, mark: impl Fn(&Symbol) -> Price) -> Decimal {
        self.cash
            + self
                .positions
                .iter()
                .map(|(symbol, pos)| pos.qty * mark(symbol).0)
                .sum::<Decimal>()
    }

    /// Equity converted into a reporting `base` currency, given that every
    /// position is quoted in `quote`.
    ///
    /// When `quote == base` — every instrument today is `*-USD` with a USD
    /// account — this is exactly [`equity`](Self::equity) and no rate is
    /// consulted, so the single-currency money path is unchanged. Otherwise it
    /// converts via `fx`, returning `None` when the rate is unknown rather than
    /// misreporting at an assumed 1. Per-position quote currencies (a mixed-quote
    /// book) arrive with the FX ingress source.
    pub fn equity_in(
        &self,
        mark: impl Fn(&Symbol) -> Price,
        quote: &Currency,
        base: &Currency,
        fx: &FxRates,
    ) -> Option<Decimal> {
        fx.convert(self.equity(mark), quote, base)
    }

    /// Realized P&L summed across all positions.
    pub fn realized(&self) -> Decimal {
        self.positions.values().map(|p| p.realized).sum()
    }

    /// Fees paid summed across all positions.
    pub fn fees_paid(&self) -> Decimal {
        self.positions.values().map(|p| p.fees_paid).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Quantity, Symbol};
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;

    fn btc() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    fn fill(side: Side, qty: Decimal, price: Decimal, fee: Decimal) -> Fill {
        Fill {
            ts: Utc.timestamp_opt(0, 0).unwrap(),
            symbol: btc(),
            side,
            qty: Quantity(qty),
            price: Price(price),
            fee: Price(fee),
        }
    }

    /// Mark every position at one price — the single-instrument book's view.
    fn at(price: Decimal) -> impl Fn(&Symbol) -> Price {
        move |_| Price(price)
    }

    #[test]
    fn a_buy_moves_cash_into_position() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(1), dec!(100), dec!(0.6)));

        let pos = p.position(&btc());
        assert_eq!(pos.qty, dec!(1));
        assert_eq!(pos.avg_price, dec!(100));
        assert_eq!(p.cash, dec!(9899.4)); // 10000 - 100 - 0.6
        assert_eq!(pos.fees_paid, dec!(0.6));
    }

    /// Equity must be continuous across a trade, less the fee. If it jumps,
    /// the accounting is wrong and every metric downstream is fiction.
    #[test]
    fn equity_is_continuous_across_a_trade_except_for_fees() {
        let mut p = Portfolio::new(dec!(10000));
        let before = p.equity(at(dec!(100)));
        p.apply(&fill(Side::Buy, dec!(1), dec!(100), dec!(0.6)));
        let after = p.equity(at(dec!(100)));
        assert_eq!(before - after, dec!(0.6), "only the fee should be lost");
    }

    #[test]
    fn a_round_trip_realizes_the_move() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(1), dec!(100), dec!(0)));
        p.apply(&fill(Side::Sell, dec!(1), dec!(110), dec!(0)));

        assert_eq!(p.position(&btc()).qty, dec!(0));
        assert_eq!(p.position(&btc()).realized, dec!(10));
        assert_eq!(p.cash, dec!(10010));
        assert_eq!(p.equity(at(dec!(110))), dec!(10010));
    }

    #[test]
    fn averaging_up_weights_by_quantity() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(1), dec!(100), dec!(0)));
        p.apply(&fill(Side::Buy, dec!(1), dec!(200), dec!(0)));
        assert_eq!(p.position(&btc()).avg_price, dec!(150));
    }

    /// Opening a SHORT must record a basis. Without it, unrealized on a short
    /// of 1 @ 100 marked at 110 reports -110 instead of -10, and every
    /// drawdown and daily-loss check inherits the error.
    #[test]
    fn opening_a_short_records_its_basis() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Sell, dec!(1), dec!(100), dec!(0)));
        let pos = p.position(&btc());
        assert_eq!(pos.qty, dec!(-1));
        assert_eq!(pos.avg_price, dec!(100), "a short needs a basis too");
        assert_eq!(pos.unrealized(Price(dec!(110))), dec!(-10));
        assert_eq!(pos.unrealized(Price(dec!(90))), dec!(10));
    }

    #[test]
    fn covering_a_short_realizes_the_gain() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Sell, dec!(2), dec!(100), dec!(0)));
        p.apply(&fill(Side::Buy, dec!(1), dec!(90), dec!(0)));
        let pos = p.position(&btc());
        assert_eq!(pos.qty, dec!(-1));
        assert_eq!(pos.realized, dec!(10), "bought back 10 cheaper");
        assert_eq!(pos.avg_price, dec!(100), "basis unchanged by a partial cover");
    }

    #[test]
    fn covering_a_short_fully_returns_to_flat() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Sell, dec!(1), dec!(100), dec!(0)));
        p.apply(&fill(Side::Buy, dec!(1), dec!(90), dec!(0)));
        let pos = p.position(&btc());
        assert_eq!(pos.qty, dec!(0));
        assert_eq!(pos.avg_price, dec!(0));
        assert_eq!(pos.realized, dec!(10));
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

        let pos = p.position(&btc());
        assert_eq!(pos.qty, dec!(-1), "long 1 -> short 1");
        assert_eq!(pos.realized, dec!(10), "the long leg realized +10");
        assert_eq!(pos.avg_price, dec!(110), "the short opened at 110, not 100");
        assert_eq!(
            pos.unrealized(Price(dec!(110))),
            dec!(0),
            "a position opened at the mark has no unrealized P&L"
        );
    }

    #[test]
    fn averaging_down_a_short_weights_by_quantity() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Sell, dec!(1), dec!(100), dec!(0)));
        p.apply(&fill(Side::Sell, dec!(1), dec!(200), dec!(0)));
        let pos = p.position(&btc());
        assert_eq!(pos.qty, dec!(-2));
        assert_eq!(pos.avg_price, dec!(150));
    }

    #[test]
    fn a_short_round_trip_leaves_cash_correct() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Sell, dec!(2), dec!(100), dec!(0)));
        assert_eq!(p.cash, dec!(10200));
        p.apply(&fill(Side::Buy, dec!(2), dec!(90), dec!(0)));
        assert_eq!(p.cash, dec!(10020), "+20 profit on 2 units");
        assert_eq!(p.equity(at(dec!(90))), dec!(10020));
    }

    #[test]
    fn unrealized_tracks_the_mark() {
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(2), dec!(100), dec!(0)));
        assert_eq!(p.position(&btc()).unrealized(Price(dec!(110))), dec!(20));
        assert_eq!(p.position(&btc()).unrealized(Price(dec!(90))), dec!(-20));
    }

    /// Two instruments in one book: equity sums both legs plus cash, and each
    /// position keeps its own basis.
    #[test]
    fn two_instruments_share_cash_and_sum_into_equity() {
        let eth = Symbol::new("ETH-USD").unwrap();
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(1), dec!(100), dec!(0))); // BTC-USD
        p.apply(&Fill {
            ts: Utc.timestamp_opt(0, 0).unwrap(),
            symbol: eth.clone(),
            side: Side::Buy,
            qty: Quantity(dec!(2)),
            price: Price(dec!(50)),
            fee: Price(dec!(0)),
        });
        // cash: 10000 - 100 - 100 = 9800; positions independent.
        assert_eq!(p.cash, dec!(9800));
        assert_eq!(p.position(&btc()).qty, dec!(1));
        assert_eq!(p.position(&eth).qty, dec!(2));
        // Mark BTC at 120, ETH at 60: 9800 + 1*120 + 2*60 = 10040.
        let marks: HashMap<Symbol, Price> =
            [(btc(), Price(dec!(120))), (eth.clone(), Price(dec!(60)))].into();
        assert_eq!(p.equity(|s| marks[s]), dec!(10040));
    }

    #[test]
    fn seed_position_reconstructs_a_holding() {
        let mut p = Portfolio::new(dec!(5000));
        p.seed_position(btc(), dec!(3), dec!(100));
        let pos = p.position(&btc());
        assert_eq!(pos.qty, dec!(3));
        assert_eq!(pos.avg_price, dec!(100));
        assert_eq!(p.equity(at(dec!(100))), dec!(5300));
    }

    #[test]
    fn equity_in_matches_equity_when_quote_is_the_base() {
        // The crypto-spot case today: BTC-USD, USD account. Identity, no rate.
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(2), dec!(100), dec!(0)));
        let usd = Currency::new("USD").unwrap();
        let fx = FxRates::new();
        assert_eq!(
            p.equity_in(at(dec!(110)), &usd, &usd, &fx),
            Some(p.equity(at(dec!(110)))),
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
        let quote_equity = p.equity(at(dec!(110))); // total in EUR
        assert_eq!(
            p.equity_in(at(dec!(110)), &eur, &usd, &fx),
            Some(quote_equity * dec!(1.10)),
        );
    }

    #[test]
    fn equity_in_is_none_when_the_rate_is_missing() {
        let p = Portfolio::new(dec!(10000));
        let (eur, usd) = (Currency::new("EUR").unwrap(), Currency::new("USD").unwrap());
        let fx = FxRates::new();
        assert_eq!(p.equity_in(at(dec!(110)), &eur, &usd, &fx), None);
    }
}
