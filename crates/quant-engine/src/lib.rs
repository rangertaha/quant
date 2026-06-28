//! # quant-engine
//!
//! The deterministic authority. The LLM agent only ever *proposes* trades; this
//! engine decides what actually happens: it applies hard risk limits, sizes the
//! order, and routes it to a [`Broker`]. Because it is plain, testable Rust (no
//! model, no randomness), its behavior is reproducible and auditable.
//!
//! The engine is generic over its [`Broker`] — backtest, paper, and live all
//! plug in here behind the same trait.
//!
//! ## What this crate teaches (Rust)
//! - Holding a **trait object** (`Box<dyn Broker>`) as a field for runtime polymorphism.
//! - Returning a decision as an `enum` instead of booleans + out-params.
//! - Keeping side-effect-free logic ([`Engine::evaluate`]) separate from I/O
//!   ([`Engine::submit`]) so the hard part is unit-testable.

mod paper;
pub use paper::PaperBroker;

use quant_core::{Broker, OrderId, OrderRequest, OrderSize, OrderType, TradeProposal};
use rust_decimal::Decimal;

/// Hard limits enforced on every proposal before anything reaches a broker.
#[derive(Debug, Clone)]
pub struct RiskLimits {
    /// Reject orders whose notional exceeds this.
    pub max_order_notional: Decimal,
    /// Reject agent proposals below this confidence.
    pub min_confidence: f64,
    /// When `true`, refuse to route *any* order (panic button).
    pub kill_switch: bool,
}

/// The outcome of evaluating a proposal: either a concrete order to route, or a
/// rejection with a human-readable reason (which we persist for audit).
#[derive(Debug, Clone)]
pub enum Decision {
    Route(OrderRequest),
    Reject(String),
}

/// Pure risk decision, independent of any broker — usable by the agent to gate a
/// proposal before there's a venue to route to. Same logic [`Engine`] applies.
pub fn evaluate(limits: &RiskLimits, proposal: &TradeProposal) -> Decision {
    if limits.kill_switch {
        return Decision::Reject("kill switch engaged".into());
    }
    if proposal.confidence < limits.min_confidence {
        return Decision::Reject(format!(
            "confidence {:.2} below minimum {:.2}",
            proposal.confidence, limits.min_confidence
        ));
    }
    if proposal.target_size.abs() > limits.max_order_notional {
        return Decision::Reject(format!(
            "size {} exceeds max order notional {}",
            proposal.target_size, limits.max_order_notional
        ));
    }
    Decision::Route(OrderRequest {
        symbol: proposal.symbol.clone(),
        side: proposal.side,
        // The proposal's target_size is a quote notional; mark it as such so the
        // broker converts to base units at the right price.
        size: OrderSize::Quote(proposal.target_size),
        order_type: OrderType::Market,
        limit_price: None,
    })
}

/// Wraps a broker with risk control. One engine per active venue/mode.
pub struct Engine {
    broker: Box<dyn Broker>,
    limits: RiskLimits,
}

impl Engine {
    pub fn new(broker: Box<dyn Broker>, limits: RiskLimits) -> Self {
        Engine { broker, limits }
    }

    /// Pure decision logic — no I/O, fully unit-testable.
    pub fn evaluate(&self, proposal: &TradeProposal) -> Decision {
        evaluate(&self.limits, proposal)
    }

    /// Evaluate, then (if accepted) route to the broker. Returns the broker's
    /// order id on success, or `None` if the proposal was rejected.
    pub async fn submit(&self, proposal: &TradeProposal) -> anyhow::Result<Option<OrderId>> {
        match self.evaluate(proposal) {
            Decision::Route(order) => {
                let id = self.broker.place(order).await?;
                Ok(Some(id))
            }
            Decision::Reject(reason) => {
                tracing::warn!(%reason, "proposal rejected");
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quant_core::{Side, Symbol};
    use rust_decimal_macros::dec;

    fn limits() -> RiskLimits {
        RiskLimits {
            max_order_notional: dec!(1000),
            min_confidence: 0.6,
            kill_switch: false,
        }
    }

    fn proposal(size: Decimal, confidence: f64) -> TradeProposal {
        TradeProposal {
            symbol: Symbol::new("BTC-USD"),
            side: Side::Buy,
            target_size: size,
            confidence,
            rationale: "test".into(),
        }
    }

    // A no-op broker so we can test `evaluate` without any I/O.
    struct NullBroker;
    #[async_trait::async_trait]
    impl Broker for NullBroker {
        async fn place(&self, _o: OrderRequest) -> quant_core::Result<OrderId> {
            Ok(OrderId("test".into()))
        }
        async fn cancel(&self, _id: &OrderId) -> quant_core::Result<()> {
            Ok(())
        }
        async fn positions(&self) -> quant_core::Result<Vec<quant_core::Position>> {
            Ok(vec![])
        }
    }

    #[test]
    fn rejects_low_confidence() {
        let engine = Engine::new(Box::new(NullBroker), limits());
        assert!(matches!(
            engine.evaluate(&proposal(dec!(100), 0.3)),
            Decision::Reject(_)
        ));
    }

    #[test]
    fn rejects_oversize() {
        let engine = Engine::new(Box::new(NullBroker), limits());
        assert!(matches!(
            engine.evaluate(&proposal(dec!(5000), 0.9)),
            Decision::Reject(_)
        ));
    }

    #[test]
    fn routes_valid_proposal() {
        let engine = Engine::new(Box::new(NullBroker), limits());
        assert!(matches!(
            engine.evaluate(&proposal(dec!(100), 0.9)),
            Decision::Route(_)
        ));
    }
}
