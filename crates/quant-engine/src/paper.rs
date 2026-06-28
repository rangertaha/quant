//! A **paper** (simulated) broker: implements the [`Broker`] trait but fills
//! orders against a remembered market price instead of a real venue. This is the
//! execution side of *forward testing* — run a real strategy on **live** data,
//! but with make-believe money.
//!
//! Because it implements the same [`Broker`] trait as a real venue, the exact
//! same engine/strategy code runs in backtest, paper, and live modes — only the
//! broker behind the trait changes. That's the parity guarantee, made concrete.
//!
//! TEACHES (Rust): interior mutability with `Mutex` so a `&self` async method
//! (the trait requires `&self`) can still update internal state safely across
//! tasks; and implementing an async trait for a stateful type.

use std::sync::Mutex;

use async_trait::async_trait;
use quant_core::{Broker, Error, OrderId, OrderRequest, Position, Side, Symbol};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;

/// A simulated broker holding a paper account.
pub struct PaperBroker {
    state: Mutex<PaperState>,
    fee_rate: f64,
    slippage: f64,
}

struct PaperState {
    cash: f64,
    qty: f64,
    avg_price: f64,
    last_price: f64,
    symbol: Option<Symbol>,
    order_seq: u64,
}

impl PaperBroker {
    /// Create a paper account funded with `starting_cash`.
    pub fn new(starting_cash: f64, fee_rate: f64, slippage: f64) -> Self {
        PaperBroker {
            state: Mutex::new(PaperState {
                cash: starting_cash,
                qty: 0.0,
                avg_price: 0.0,
                last_price: 0.0,
                symbol: None,
                order_seq: 0,
            }),
            fee_rate,
            slippage,
        }
    }

    /// Update the market price used to fill subsequent orders and to value the
    /// account. The forward-test loop calls this on every new candle/tick.
    pub fn set_price(&self, price: f64) {
        self.lock().last_price = price;
    }

    /// Current account value: cash + position marked to market.
    pub fn equity(&self) -> f64 {
        let s = self.lock();
        s.cash + s.qty * s.last_price
    }

    pub fn cash(&self) -> f64 {
        self.lock().cash
    }

    /// Units of the asset currently held.
    pub fn quantity(&self) -> f64 {
        self.lock().qty
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PaperState> {
        self.state.lock().expect("paper broker mutex poisoned")
    }
}

#[async_trait]
impl Broker for PaperBroker {
    async fn place(&self, order: OrderRequest) -> quant_core::Result<OrderId> {
        let mut s = self.lock();
        if s.last_price <= 0.0 {
            return Err(Error::Venue("paper broker has no market price yet".into()));
        }
        // Resolve the order's size (base or quote) to base units at the last price.
        let price = Decimal::from_f64(s.last_price).unwrap_or_default();
        let qty = order
            .size
            .base_units(price)
            .to_f64()
            .ok_or_else(|| Error::Invalid("order size not representable".into()))?;
        if qty <= 0.0 {
            return Err(Error::Invalid("order size must be positive".into()));
        }

        match order.side {
            Side::Buy => {
                let exec = s.last_price * (1.0 + self.slippage);
                let cost = qty * exec;
                let fee = cost * self.fee_rate;
                s.cash -= cost + fee;
                // Weighted-average entry price.
                let new_qty = s.qty + qty;
                s.avg_price = if new_qty > 0.0 {
                    (s.avg_price * s.qty + exec * qty) / new_qty
                } else {
                    0.0
                };
                s.qty = new_qty;
            }
            Side::Sell => {
                let exec = s.last_price * (1.0 - self.slippage);
                let proceeds = qty * exec;
                let fee = proceeds * self.fee_rate;
                s.cash += proceeds - fee;
                s.qty -= qty;
                if s.qty <= 1e-12 {
                    s.qty = 0.0;
                    s.avg_price = 0.0;
                }
            }
        }

        s.order_seq += 1;
        s.symbol = Some(order.symbol.clone());
        Ok(OrderId(format!("paper-{}", s.order_seq)))
    }

    async fn cancel(&self, _id: &OrderId) -> quant_core::Result<()> {
        // Market fills are instantaneous, so there's nothing resting to cancel.
        Ok(())
    }

    async fn positions(&self) -> quant_core::Result<Vec<Position>> {
        let s = self.lock();
        match (&s.symbol, s.qty) {
            (Some(symbol), qty) if qty != 0.0 => Ok(vec![Position {
                symbol: symbol.clone(),
                qty: Decimal::from_f64(qty).unwrap_or_default(),
                avg_price: Decimal::from_f64(s.avg_price).unwrap_or_default(),
            }]),
            _ => Ok(vec![]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn order(side: Side, qty: Decimal) -> OrderRequest {
        OrderRequest {
            symbol: Symbol::new("BTC-USD"),
            side,
            size: quant_core::OrderSize::Base(qty),
            order_type: quant_core::OrderType::Market,
            limit_price: None,
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn buy_then_sell_tracks_cash_and_position() {
        // No fees/slippage so the arithmetic is exact and easy to follow.
        let broker = PaperBroker::new(1_000.0, 0.0, 0.0);
        broker.set_price(100.0);

        broker.place(order(Side::Buy, dec!(5))).await.unwrap();
        assert_eq!(broker.quantity(), 5.0);
        assert_eq!(broker.cash(), 500.0); // spent 5 * 100
        assert_eq!(broker.equity(), 1_000.0); // 500 cash + 5*100 position

        // Price rises to 120, then we sell out.
        broker.set_price(120.0);
        assert_eq!(broker.equity(), 1_100.0); // 500 + 5*120
        broker.place(order(Side::Sell, dec!(5))).await.unwrap();
        assert_eq!(broker.quantity(), 0.0);
        assert_eq!(broker.cash(), 1_100.0); // realized +100 profit
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_when_no_price() {
        let broker = PaperBroker::new(1_000.0, 0.0, 0.0);
        assert!(broker.place(order(Side::Buy, dec!(1))).await.is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn quote_notional_converts_to_base_units() {
        // The unit fix: a $1000 *quote* order at price 100 must buy 10 *units*,
        // not 1000 units. (Before the fix this conflation was a live-trading bug.)
        let broker = PaperBroker::new(10_000.0, 0.0, 0.0);
        broker.set_price(100.0);
        let quote_order = OrderRequest {
            symbol: Symbol::new("BTC-USD"),
            side: Side::Buy,
            size: quant_core::OrderSize::Quote(dec!(1000)),
            order_type: quant_core::OrderType::Market,
            limit_price: None,
        };
        broker.place(quote_order).await.unwrap();
        assert_eq!(broker.quantity(), 10.0); // 1000 / 100
        assert_eq!(broker.cash(), 9_000.0); // spent $1000
    }
}
