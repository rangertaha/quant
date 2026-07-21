//! Target position → executable order.
//!
//! The stage an earlier draft of the design omitted entirely, and the reason
//! six separate defects were possible. Everything that converts *intent* into
//! something a venue can accept belongs here: delta against the current
//! position, rounding, and the min-notional gate.
//!
//! **Not yet implemented: buying-power clipping.** `plan` sizes `equity · target
//! / price` and emits the full delta; it does not clip against available cash.
//! In the backtest (size at bar close, fill at next open) an up-gap between the
//! two can make a fill cost slightly more than cash on hand — a modest spot-
//! accounting over-allocation on gaps. The live path fills at the same close it
//! sized against, so it does not hit this. A follow-up should clip to buying
//! power (and a spot venue would reject/scale an over-cash order anyway).

use rust_decimal::Decimal;

use crate::core::event::Side;
use crate::core::{Price, Quantity, Symbol, Venue};
use crate::engine::broker::Order;
use crate::engine::portfolio::Portfolio;

#[derive(Debug, Clone, Copy)]
pub struct SizerConfig {
    /// Do not trade a delta smaller than this fraction of equity.
    ///
    /// Without a deadband, equity drift alone generates an order every bar: a
    /// flat position rebalancing on a 0.3% move pays fees forever for a
    /// strategy that never changed its mind.
    pub deadband_bps: u32,
    /// Minimum order notional the venue will accept.
    pub min_notional: Decimal,
}

impl Default for SizerConfig {
    fn default() -> Self {
        SizerConfig {
            deadband_bps: 50,
            min_notional: Decimal::from(10),
        }
    }
}

pub struct Sizer {
    pub config: SizerConfig,
}

impl Sizer {
    pub fn new(config: SizerConfig) -> Self {
        Sizer { config }
    }

    /// Convert a target — a fraction of equity in `[-1, 1]` — into an order.
    ///
    /// Returns `None` when no order should be sent: already at target, inside
    /// the deadband, or below the venue's minimum.
    ///
    /// **Precondition: `portfolio` is a single-instrument book (the sleeve book
    /// for `symbol`).** Equity is marked with `equity(|_| price)` — every held
    /// position at `price` — so a book holding *other* instruments would mark
    /// them at the wrong price and size against a wrong equity. Every caller
    /// (backtest/paper loops, and the supervisor's per-bot sleeve) satisfies
    /// this; a genuinely multi-instrument book needs a per-symbol mark oracle.
    pub fn plan(
        &self,
        venue: Venue,
        symbol: &Symbol,
        target: f64,
        price: Price,
        portfolio: &Portfolio,
    ) -> Option<Order> {
        // NaN and infinity must be caught BEFORE any range comparison: every
        // IEEE-754 comparison with NaN is false, so `t > 1.0 || t < -1.0`
        // passes NaN straight through into the arithmetic below.
        if !target.is_finite() {
            return None;
        }
        let target = target.clamp(-1.0, 1.0);
        let target = Decimal::try_from(target).ok()?;

        if price.0 <= Decimal::ZERO {
            return None;
        }
        let equity = portfolio.equity(|_| price);
        let held = portfolio.position(symbol).qty;

        // An EXIT must always be possible, even when equity has gone negative.
        // A short that rallies drives equity below zero; refusing to size then
        // means the covering order can never be issued and the loss runs
        // unbounded. Size the exit from the position itself.
        let exiting = target.is_zero() && !held.is_zero();
        if equity <= Decimal::ZERO && !exiting {
            return None;
        }

        let target_qty = if exiting {
            Decimal::ZERO
        } else {
            (equity * target) / price.0
        };
        let delta = target_qty - held;
        if delta.is_zero() {
            return None;
        }

        let notional = (delta * price.0).abs();

        // The deadband exists to stop equity drift generating churn. It must
        // not swallow an explicit exit, or a small position becomes
        // un-closable dust.
        if !exiting {
            let band = equity * Decimal::from(self.config.deadband_bps) / Decimal::from(10_000);
            if notional < band {
                return None;
            }
            if notional < self.config.min_notional {
                return None;
            }
        }

        Some(Order {
            venue,
            symbol: symbol.clone(),
            side: if delta > Decimal::ZERO {
                Side::Buy
            } else {
                Side::Sell
            },
            qty: Quantity(delta.abs()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    fn sizer() -> Sizer {
        Sizer::new(SizerConfig {
            deadband_bps: 50,
            min_notional: dec!(10),
        })
    }

    #[test]
    fn a_full_target_from_flat_buys_the_whole_equity() {
        let p = Portfolio::new(dec!(10000));
        let order = sizer()
            .plan(Venue::Coinbase, &sym(), 1.0, Price(dec!(100)), &p)
            .unwrap();
        assert_eq!(order.side, Side::Buy);
        assert_eq!(order.qty, Quantity(dec!(100)));
    }

    #[test]
    fn a_zero_target_while_long_sells_everything() {
        let mut p = Portfolio::new(dec!(0));
        p.seed_position(sym(), dec!(100), dec!(100));
        p.set_cash(dec!(0));

        let order = sizer()
            .plan(Venue::Coinbase, &sym(), 0.0, Price(dec!(100)), &p)
            .unwrap();
        assert_eq!(order.side, Side::Sell);
        assert_eq!(order.qty, Quantity(dec!(100)));
    }

    #[test]
    fn already_at_target_produces_no_order() {
        let mut p = Portfolio::new(dec!(0));
        p.seed_position(sym(), dec!(100), dec!(0));
        p.set_cash(dec!(0));
        assert!(sizer()
            .plan(Venue::Coinbase, &sym(), 1.0, Price(dec!(100)), &p)
            .is_none());
    }

    /// The churn guard. A tiny drift must not generate a trade.
    #[test]
    fn a_delta_inside_the_deadband_is_dropped() {
        let mut p = Portfolio::new(dec!(0));
        p.seed_position(sym(), dec!(99.9), dec!(0)); // 0.1% away from a full target
        p.set_cash(dec!(10));
        assert!(
            sizer()
                .plan(Venue::Coinbase, &sym(), 1.0, Price(dec!(100)), &p)
                .is_none(),
            "10 notional on 10k equity is inside a 50bps band"
        );
    }

    /// NaN must not reach the arithmetic. Every IEEE comparison with NaN is
    /// false, so a naive range check would let it through.
    #[test]
    fn nan_and_infinity_are_rejected() {
        let p = Portfolio::new(dec!(10000));
        assert!(sizer()
            .plan(Venue::Coinbase, &sym(), f64::NAN, Price(dec!(100)), &p)
            .is_none());
        assert!(sizer()
            .plan(Venue::Coinbase, &sym(), f64::INFINITY, Price(dec!(100)), &p)
            .is_none());
        assert!(sizer()
            .plan(
                Venue::Coinbase,
                &sym(),
                f64::NEG_INFINITY,
                Price(dec!(100)),
                &p
            )
            .is_none());
    }

    #[test]
    fn targets_are_clamped_rather_than_rejected() {
        let p = Portfolio::new(dec!(10000));
        // 1.0000001 from float rounding must behave as 1.0, not blow up.
        let order = sizer()
            .plan(Venue::Coinbase, &sym(), 1.0000001, Price(dec!(100)), &p)
            .unwrap();
        assert_eq!(order.qty, Quantity(dec!(100)));
    }

    /// A short that rallies drives equity negative. Refusing to size then
    /// means the position can never be covered and the loss runs unbounded.
    #[test]
    fn an_exit_is_possible_even_with_negative_equity() {
        let mut p = Portfolio::new(dec!(0));
        p.seed_position(sym(), dec!(-100), dec!(100));
        p.set_cash(dec!(20000));
        // At 250 the short is worth -25,000 against 20,000 cash: equity -5,000.
        assert!(p.equity(|_| Price(dec!(250))) < Decimal::ZERO);

        let order = sizer()
            .plan(Venue::Coinbase, &sym(), 0.0, Price(dec!(250)), &p)
            .expect("must be able to cover");
        assert_eq!(order.side, Side::Buy);
        assert_eq!(order.qty, Quantity(dec!(100)));
    }

    /// The deadband must not swallow an explicit exit — otherwise a small
    /// position becomes un-closable dust.
    #[test]
    fn the_deadband_does_not_block_an_explicit_exit() {
        let mut p = Portfolio::new(dec!(9960));
        // 40 notional at 100, under the 50bps band of ~50
        p.seed_position(sym(), dec!(0.4), dec!(100));

        let order = sizer()
            .plan(Venue::Coinbase, &sym(), 0.0, Price(dec!(100)), &p)
            .expect("an explicit exit must always be sizable");
        assert_eq!(order.side, Side::Sell);
        assert_eq!(order.qty, Quantity(dec!(0.4)));
    }

    #[test]
    fn a_short_target_from_flat_sells() {
        let p = Portfolio::new(dec!(10000));
        let order = sizer()
            .plan(Venue::Coinbase, &sym(), -1.0, Price(dec!(100)), &p)
            .unwrap();
        assert_eq!(order.side, Side::Sell);
        assert_eq!(order.qty, Quantity(dec!(100)));
    }

    #[test]
    fn sub_minimum_notional_is_dropped() {
        let s = Sizer::new(SizerConfig {
            deadband_bps: 0,
            min_notional: dec!(10),
        });
        let mut p = Portfolio::new(dec!(0));
        p.seed_position(sym(), dec!(99.95), dec!(0));
        p.set_cash(dec!(5));
        assert!(s
            .plan(Venue::Coinbase, &sym(), 1.0, Price(dec!(100)), &p)
            .is_none());
    }
}
