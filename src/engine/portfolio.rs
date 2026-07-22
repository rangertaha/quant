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
/// The book holds a `Position` per [`Symbol`] and a **cash balance per
/// currency**: a fill in `BTC-USD` moves USD cash, one in `ETH-EUR` moves EUR
/// cash, keyed on the symbol's quote currency. A single account can therefore
/// carry instruments settled in different currencies at once.
///
/// [`equity`](Self::equity) still returns one number for the single-currency
/// case (all cash + positions in the account's currency), unchanged. Valuing a
/// *mixed-currency* book in one reporting currency needs FX rates —
/// [`equity_in`](Self::equity_in) does that, returning `None` when a rate is
/// missing rather than misreporting at an assumed 1.
#[derive(Debug, Clone)]
pub struct Portfolio {
    /// Balance per currency. Single-currency books have one entry.
    cash: HashMap<Currency, Decimal>,
    /// The account's reporting currency — where `starting_cash` sits and what
    /// `equity_in` converts to.
    base: Currency,
    pub starting_cash: Decimal,
    positions: HashMap<Symbol, Position>,
}

impl Default for Portfolio {
    fn default() -> Self {
        Self::new(Decimal::ZERO)
    }
}

/// The default reporting currency when none is given (every instrument is
/// `*-USD` today).
fn usd() -> Currency {
    Currency::new("USD").expect("USD is a valid currency")
}

/// The quote currency a symbol settles in — its cash currency. Falls back to the
/// base for a symbol whose quote segment is not a valid currency (e.g. a
/// prediction-market token), which cannot occur on the crypto-spot path.
fn quote_currency(symbol: &Symbol, base: &Currency) -> Currency {
    Currency::new(symbol.quote_str()).unwrap_or_else(|_| base.clone())
}

impl Portfolio {
    /// A USD-reporting account with `starting_cash` USD.
    pub fn new(starting_cash: Decimal) -> Self {
        Self::new_in(starting_cash, usd())
    }

    /// An account reporting in `base`, holding `starting_cash` of it.
    pub fn new_in(starting_cash: Decimal, base: Currency) -> Self {
        let mut cash = HashMap::new();
        cash.insert(base.clone(), starting_cash);
        Portfolio {
            cash,
            base,
            starting_cash,
            positions: HashMap::new(),
        }
    }

    /// Apply a fill to the position for `fill.symbol`, moving cash in that
    /// symbol's quote currency by the same amount. The instrument is taken from
    /// the fill, so a single book routes each fill to the right position and the
    /// right cash currency with no caller plumbing.
    pub fn apply(&mut self, fill: &Fill) {
        let delta = self
            .positions
            .entry(fill.symbol.clone())
            .or_default()
            .apply(fill);
        let cur = quote_currency(&fill.symbol, &self.base);
        *self.cash.entry(cur).or_default() += delta;
    }

    /// The account's reporting currency.
    pub fn base_currency(&self) -> &Currency {
        &self.base
    }

    /// Cash in one currency (zero if none held there).
    pub fn cash_in(&self, currency: &Currency) -> Decimal {
        self.cash.get(currency).copied().unwrap_or_default()
    }

    /// Total cash summed across currencies. Meaningful as a single figure only
    /// for a single-currency book (where it is that book's balance); a
    /// mixed-currency total needs FX — see [`equity_in`](Self::equity_in).
    pub fn cash(&self) -> Decimal {
        self.cash.values().copied().sum()
    }

    /// Set the base-currency cash balance, clearing any other currency. A
    /// seed/reset helper (tests, book reconstruction).
    pub fn set_cash(&mut self, amount: Decimal) {
        self.cash.clear();
        self.cash.insert(self.base.clone(), amount);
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
    ///
    /// **Single-currency only.** This adds cash balances and position values
    /// with no FX, so it is correct only when everything is in the account's base
    /// currency — the crypto-spot reality today (all `*-USD`). A book with cash
    /// or positions in another currency must use [`equity_in`](Self::equity_in),
    /// which converts via `FxRates`; `equity` would otherwise sum currencies at an
    /// implicit 1:1. Wiring `equity_in` into the reporting path is the follow-up.
    pub fn equity(&self, mark: impl Fn(&Symbol) -> Price) -> Decimal {
        self.cash()
            + self
                .positions
                .iter()
                .map(|(symbol, pos)| pos.qty * mark(symbol).0)
                .sum::<Decimal>()
    }

    /// Equity valued in the account's base currency, converting each cash
    /// balance and each position's value (in ITS quote currency) via `fx`.
    ///
    /// Correct for a mixed-currency book: USD cash + a BTC-USD position stay in
    /// USD, while EUR cash + an ETH-EUR position convert from EUR. Returns `None`
    /// if any needed rate is missing — the caller decides how to treat that,
    /// rather than silently assuming 1 across currencies and misreporting equity.
    /// For a single-currency book (everything in `base`) no rate is consulted and
    /// this equals [`equity`](Self::equity).
    pub fn equity_in(&self, mark: impl Fn(&Symbol) -> Price, fx: &FxRates) -> Option<Decimal> {
        let mut total = Decimal::ZERO;
        for (currency, amount) in &self.cash {
            // A zero balance contributes nothing and needs no rate — mirror the
            // positions loop below, which skips a zero-valued holding. Otherwise a
            // leftover `EUR = 0` residual (e.g. a round-tripped foreign position
            // that netted to zero cash) in a currency with no rate feed would make
            // the WHOLE account unvaluable (`None` → kill switch), even though the
            // book is trivially valuable in the base currency.
            if amount.is_zero() {
                continue;
            }
            total += fx.convert(*amount, currency, &self.base)?;
        }
        for (symbol, pos) in &self.positions {
            let value = pos.qty * mark(symbol).0;
            if value.is_zero() {
                continue;
            }
            let quote = quote_currency(symbol, &self.base);
            total += fx.convert(value, &quote, &self.base)?;
        }
        Some(total)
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
        assert_eq!(p.cash(), dec!(9899.4)); // 10000 - 100 - 0.6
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
        assert_eq!(p.cash(), dec!(10010));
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
        assert_eq!(
            pos.avg_price,
            dec!(100),
            "basis unchanged by a partial cover"
        );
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
        assert_eq!(p.cash(), dec!(10010));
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
        assert_eq!(p.cash(), dec!(10200));
        p.apply(&fill(Side::Buy, dec!(2), dec!(90), dec!(0)));
        assert_eq!(p.cash(), dec!(10020), "+20 profit on 2 units");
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
        assert_eq!(p.cash(), dec!(9800));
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

    fn ccy(s: &str) -> Currency {
        Currency::new(s).unwrap()
    }

    /// A fill in an arbitrary symbol (not the BTC-USD default).
    fn fill_sym(symbol: Symbol, side: Side, qty: Decimal, price: Decimal) -> Fill {
        Fill {
            ts: Utc.timestamp_opt(0, 0).unwrap(),
            symbol,
            side,
            qty: Quantity(qty),
            price: Price(price),
            fee: Price(Decimal::ZERO),
        }
    }

    #[test]
    fn cash_is_tracked_per_quote_currency() {
        let mut p = Portfolio::new(dec!(10000)); // 10000 USD
        p.apply(&fill(Side::Buy, dec!(1), dec!(100), dec!(0))); // BTC-USD: -100 USD
        p.apply(&fill_sym(
            Symbol::new("ETH-EUR").unwrap(),
            Side::Buy,
            dec!(2),
            dec!(50),
        )); // ETH-EUR: -100 EUR
        assert_eq!(p.cash_in(&ccy("USD")), dec!(9900));
        assert_eq!(p.cash_in(&ccy("EUR")), dec!(-100));
        assert_eq!(p.base_currency(), &ccy("USD"));
    }

    #[test]
    fn equity_in_matches_equity_for_a_single_currency_book() {
        // The crypto-spot case today: BTC-USD, USD account. Identity, no rate.
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill(Side::Buy, dec!(2), dec!(100), dec!(0)));
        let fx = FxRates::new();
        assert_eq!(
            p.equity_in(at(dec!(110)), &fx),
            Some(p.equity(at(dec!(110)))),
        );
    }

    #[test]
    fn equity_in_converts_a_mixed_currency_book_to_base() {
        // USD account. Buy 2 ETH-EUR @ 100 EUR: EUR cash -200, position qty 2.
        let mut p = Portfolio::new(dec!(10000)); // 10000 USD
        let eth = Symbol::new("ETH-EUR").unwrap();
        p.apply(&fill_sym(eth.clone(), Side::Buy, dec!(2), dec!(100)));
        let mut fx = FxRates::new();
        fx.set(ccy("EUR"), ccy("USD"), dec!(1.10)); // 1 EUR = 1.10 USD

        // Mark ETH-EUR at 110 EUR -> position value 220 EUR. EUR side nets
        // (-200 + 220) = 20 EUR = 22 USD; plus the untouched 10000 USD = 10022.
        let mark = |s: &Symbol| {
            if s.as_str() == "ETH-EUR" {
                Price(dec!(110))
            } else {
                Price(dec!(0))
            }
        };
        assert_eq!(p.equity_in(mark, &fx), Some(dec!(10022.00)));
    }

    #[test]
    fn equity_in_ignores_a_zero_foreign_cash_residual_with_no_rate() {
        // Round-trip a EUR-quoted position: buy 1 ETH-EUR @ 100, then sell it @
        // 100. EUR cash nets to exactly 0 (a residual `EUR = 0` entry lingers in
        // the map) and the position qty is 0. The USD side is untouched. With NO
        // EUR->USD rate configured, the book is still trivially valuable — the
        // zero EUR balance needs no conversion. It must read as the USD equity,
        // not None (a spurious None would engage the kill switch).
        let mut p = Portfolio::new(dec!(10000)); // 10000 USD
        let eth = Symbol::new("ETH-EUR").unwrap();
        p.apply(&fill_sym(eth.clone(), Side::Buy, dec!(1), dec!(100)));
        p.apply(&fill_sym(eth.clone(), Side::Sell, dec!(1), dec!(100)));
        assert_eq!(p.cash_in(&ccy("EUR")), Decimal::ZERO); // residual is present
        let fx = FxRates::new(); // no EUR->USD rate
        assert_eq!(p.equity_in(|_| Price(dec!(0)), &fx), Some(dec!(10000)));
    }

    #[test]
    fn equity_in_is_none_when_a_needed_rate_is_missing() {
        // A EUR-quoted fill puts cash + a position in EUR, but no EUR->USD rate.
        let mut p = Portfolio::new(dec!(10000));
        p.apply(&fill_sym(
            Symbol::new("ETH-EUR").unwrap(),
            Side::Buy,
            dec!(1),
            dec!(100),
        ));
        let fx = FxRates::new();
        assert_eq!(p.equity_in(|_| Price(dec!(100)), &fx), None);
    }
}
