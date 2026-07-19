//! Order execution, and the simulated broker backtests run against.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;

use crate::core::event::{Fill, Side};
use crate::core::{Bar, Price, Quantity, Result, Symbol};

/// An order the sizer produced and risk approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    pub symbol: Symbol,
    pub side: Side,
    pub qty: Quantity,
}

/// How a backtest turns an order into a fill.
///
/// **The single place a backtest can lie.** Defaults are deliberately
/// pessimistic: a strategy that only works under optimistic fills does not
/// work.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FillConfig {
    /// Taker fee, in basis points of notional.
    pub fee_bps: u32,
    /// Slippage, in basis points, applied against you.
    pub slippage_bps: u32,
}

impl Default for FillConfig {
    fn default() -> Self {
        // Coinbase taker is ~60bps at the lowest volume tier; 5bps slippage is
        // modest for a liquid pair. Both are recorded in run metadata so two
        // runs with different assumptions cannot be compared.
        FillConfig {
            fee_bps: 60,
            slippage_bps: 5,
        }
    }
}

impl FillConfig {
    fn bps(v: u32) -> Decimal {
        Decimal::from(v) / Decimal::from(10_000)
    }

    /// Fill price for `side`, moved against you by the slippage assumption.
    pub fn fill_price(&self, reference: Price, side: Side) -> Price {
        let adj = Self::bps(self.slippage_bps);
        Price(match side {
            Side::Buy => reference.0 * (Decimal::ONE + adj),
            Side::Sell => reference.0 * (Decimal::ONE - adj),
        })
    }

    pub fn fee(&self, notional: Decimal) -> Price {
        Price(notional * Self::bps(self.fee_bps))
    }
}

pub trait Broker: Send {
    /// Submit an order, to be filled against `reference` at `ts`.
    fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill>;
}

/// Fills at the next bar's open, plus slippage and fees.
///
/// Filling at the *current* bar's close would be lookahead — you decided using
/// that price and then claim to have traded at it. The next open is the first
/// price genuinely available after the decision.
#[derive(Debug, Default)]
pub struct SimulatedBroker {
    pub config: FillConfig,
    pub fills: Vec<Fill>,
}

impl SimulatedBroker {
    pub fn new(config: FillConfig) -> Self {
        SimulatedBroker {
            config,
            fills: Vec::new(),
        }
    }
}

impl Broker for SimulatedBroker {
    fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill> {
        let price = self.config.fill_price(reference, order.side);
        let notional = price.0 * order.qty.0;
        let fill = Fill {
            ts,
            symbol: order.symbol.clone(),
            side: order.side,
            qty: order.qty,
            price,
            fee: self.config.fee(notional),
        };
        self.fills.push(fill.clone());
        Ok(fill)
    }
}

/// The reference price an order fills against: the next bar's open.
pub fn next_open(bars: &[Bar], i: usize) -> Option<Price> {
    bars.get(i + 1).map(|b| b.open)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn slippage_always_moves_against_you() {
        let c = FillConfig {
            fee_bps: 0,
            slippage_bps: 10,
        };
        let mid = Price(dec!(100));
        assert!(c.fill_price(mid, Side::Buy).0 > mid.0, "buys fill higher");
        assert!(c.fill_price(mid, Side::Sell).0 < mid.0, "sells fill lower");
    }

    #[test]
    fn fees_are_proportional_to_notional() {
        let c = FillConfig {
            fee_bps: 60,
            slippage_bps: 0,
        };
        assert_eq!(c.fee(dec!(10000)), Price(dec!(60)));
    }

    #[test]
    fn paper_and_simulated_fill_identically() {
        use crate::core::Symbol;
        use chrono::TimeZone;
        let c = FillConfig {
            fee_bps: 60,
            slippage_bps: 5,
        };
        let order = Order {
            symbol: Symbol::new("BTC-USD").unwrap(),
            side: Side::Buy,
            qty: Quantity(dec!(0.5)),
        };
        let ts = Utc.timestamp_opt(1_704_117_600, 0).unwrap();

        let a = SimulatedBroker::new(c)
            .submit(&order, Price(dec!(42000)), ts)
            .unwrap();
        let b = PaperBroker::new(c)
            .submit(&order, Price(dec!(42000)), ts)
            .unwrap();
        assert_eq!(a, b, "paper must not differ from backtest fills");
    }

    #[test]
    fn a_scaled_broker_reduces_size_without_touching_price() {
        use crate::core::Symbol;
        use chrono::TimeZone;
        let c = FillConfig {
            fee_bps: 0,
            slippage_bps: 0,
        };
        let order = Order {
            symbol: Symbol::new("BTC-USD").unwrap(),
            side: Side::Buy,
            qty: Quantity(dec!(1)),
        };
        let ts = Utc.timestamp_opt(0, 0).unwrap();
        let mut b = ScaledBroker::new(SimulatedBroker::new(c), dec!(0.1));
        let fill = b.submit(&order, Price(dec!(100)), ts).unwrap();
        assert_eq!(fill.qty, Quantity(dec!(0.1)));
        assert_eq!(fill.price, Price(dec!(100)), "scaling must not move price");
    }

    #[test]
    fn zero_config_fills_at_the_reference() {
        let c = FillConfig {
            fee_bps: 0,
            slippage_bps: 0,
        };
        assert_eq!(c.fill_price(Price(dec!(100)), Side::Buy), Price(dec!(100)));
        assert_eq!(c.fee(dec!(10000)), Price(dec!(0)));
    }
}

/// Paper trading: real prices, simulated fills, no venue contact.
///
/// The same `Broker` the backtest uses, driven by a live feed instead of
/// Parquet. That is the whole of "same code, three modes" — only the clock and
/// this trait object differ.
#[derive(Debug, Default)]
pub struct PaperBroker {
    inner: SimulatedBroker,
}

impl PaperBroker {
    pub fn new(config: FillConfig) -> Self {
        PaperBroker {
            inner: SimulatedBroker::new(config),
        }
    }

    pub fn fills(&self) -> &[Fill] {
        &self.inner.fills
    }
}

impl Broker for PaperBroker {
    fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill> {
        self.inner.submit(order, reference, ts)
    }
}

/// Wraps a broker, scaling every order down.
///
/// A live-only `size_multiplier` FLAG would be a third axis of difference
/// between modes — and one that changes which risk branches fire, so live
/// would exercise paths the backtest never validated. As a broker it stays
/// inside the "clock + broker" seam.
pub struct ScaledBroker<B: Broker> {
    inner: B,
    multiplier: Decimal,
}

impl<B: Broker> ScaledBroker<B> {
    pub fn new(inner: B, multiplier: Decimal) -> Self {
        ScaledBroker { inner, multiplier }
    }
}

impl<B: Broker> Broker for ScaledBroker<B> {
    fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill> {
        let scaled = Order {
            symbol: order.symbol.clone(),
            side: order.side,
            qty: Quantity(order.qty.0 * self.multiplier),
        };
        self.inner.submit(&scaled, reference, ts)
    }
}
