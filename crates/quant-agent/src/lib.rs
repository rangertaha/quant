//! # quant-agent
//!
//! The LLM reasoner. It is **propose-only**: it never places orders. Given a
//! symbol and recent candles it (1) computes a small market summary, (2) asks the
//! [`LlmProvider`] for a structured view, (3) turns that into a [`TradeProposal`],
//! and (4) runs it through the deterministic risk check ([`quant_engine::evaluate`]).
//!
//! ```text
//!   candles ─► indicators ─► prompt+context ─► LLM ─► {side,confidence}
//!                                                       │
//!                                       size + build TradeProposal
//!                                                       │
//!                                          risk check ─► Decision
//! ```
//!
//! The LLM only decides **direction + conviction + rationale**; sizing and the
//! final accept/reject are deterministic. With the default `heuristic` provider
//! this whole loop runs offline with no model.
//!
//! ## What this crate teaches (Rust)
//! - Composing crates behind traits (provider, indicators, risk).
//! - Defensive parsing of model output into a typed struct.

use anyhow::{anyhow, Result};
use quant_core::{Candle, Side, Symbol, TradeProposal};
use quant_engine::{evaluate, Decision, RiskLimits};
use quant_llm::{LlmProvider, LlmRequest};
use quant_ta::{Indicator, IndicatorRegistry};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use serde::Deserialize;

/// What the agent reacts to (kept for the broader design; `propose` is the M4 path).
pub enum AgentInput {
    Prompt(String),
    BatchRequest(serde_json::Value),
    StreamEvent(Box<quant_core::MarketEvent>),
}

/// The outcome of a reasoning pass.
pub struct ProposalOutcome {
    /// The agent's proposed trade.
    pub proposal: TradeProposal,
    /// The deterministic engine's accept/reject decision.
    pub decision: Decision,
    /// The market summary the LLM reasoned over (kept for audit).
    pub context: serde_json::Value,
}

/// Holds the chosen LLM backend. Provider-agnostic by construction.
pub struct Agent {
    provider: Box<dyn LlmProvider>,
    /// Base notional a full-conviction (confidence 1.0) trade targets.
    base_notional: f64,
}

impl Agent {
    pub fn new(provider: Box<dyn LlmProvider>) -> Self {
        Agent {
            provider,
            base_notional: 1_000.0,
        }
    }

    pub fn provider_name(&self) -> &str {
        self.provider.name()
    }

    /// Answer a free-form prompt directly via the provider (no trading).
    pub async fn answer(&self, prompt: &str) -> Result<String> {
        Ok(self
            .provider
            .complete(&LlmRequest::prompt(prompt))
            .await?
            .text)
    }

    /// Reason about `symbol` from `candles` and produce a risk-checked proposal.
    pub async fn propose(
        &self,
        symbol: &Symbol,
        candles: &[Candle],
        limits: &RiskLimits,
    ) -> Result<ProposalOutcome> {
        if candles.is_empty() {
            return Err(anyhow!("no candles to reason over"));
        }

        // 1. Market summary from indicators.
        let closes: Vec<f64> = candles.iter().filter_map(|c| c.close.to_f64()).collect();
        let last_price = closes.last().copied().unwrap_or(0.0);
        let context = serde_json::json!({
            "symbol": symbol.as_str(),
            "last_price": last_price,
            "sma_fast": last_indicator(&closes, "sma", 10),
            "sma_slow": last_indicator(&closes, "sma", 30),
            "rsi": last_indicator(&closes, "rsi", 14),
            "candles": candles.len(),
        });

        // 2. Ask the model for a structured view.
        let request = LlmRequest::prompt(format!(
            "You are a disciplined trading analyst. Based on the market context, \
             decide whether to be long (buy) or flat/short (sell) {symbol}, with a \
             confidence in [0,1]. Respond ONLY as JSON: \
             {{\"side\":\"buy\"|\"sell\",\"confidence\":0.0,\"rationale\":\"...\"}}."
        ))
        .with_context(context.clone());
        let response = self.provider.complete(&request).await?;

        // 3. Parse + size into a proposal.
        let view = parse_view(&response.text)?;
        let confidence = view.confidence.clamp(0.0, 1.0);
        let target_size = Decimal::from_f64(self.base_notional * confidence).unwrap_or_default();
        let proposal = TradeProposal {
            symbol: symbol.clone(),
            side: view.side,
            target_size,
            confidence,
            rationale: view.rationale,
        };

        // 4. Deterministic risk gate.
        let decision = evaluate(limits, &proposal);
        tracing::info!(
            provider = self.provider.name(),
            symbol = symbol.as_str(),
            ?proposal.side,
            confidence,
            "agent produced a proposal"
        );
        Ok(ProposalOutcome {
            proposal,
            decision,
            context,
        })
    }
}

/// The structured view we ask the model for.
#[derive(Debug, Deserialize)]
struct ModelView {
    side: Side,
    confidence: f64,
    #[serde(default)]
    rationale: String,
}

/// Parse the model's JSON, tolerating any chatter around it (some models wrap
/// JSON in prose). We grab the outermost `{...}` and deserialize that.
fn parse_view(text: &str) -> Result<ModelView> {
    let json = extract_json(text).unwrap_or(text);
    serde_json::from_str(json)
        .map_err(|e| anyhow!("could not parse model decision ({e}); raw output: {text}"))
}

fn extract_json(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    (end > start).then(|| &s[start..=end])
}

/// Build a fresh indicator by name+period and return its last value over `closes`.
fn last_indicator(closes: &[f64], name: &str, period: u64) -> Option<f64> {
    let mut indicator: Box<dyn Indicator> = IndicatorRegistry::with_builtins()
        .build(name, &serde_json::json!({ "period": period }))
        .ok()?;
    let mut last = None;
    for &c in closes {
        if let Some(v) = indicator.next(c) {
            last = Some(v);
        }
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use quant_core::{Timeframe, Venue};
    use quant_llm::Registry;
    use rust_decimal_macros::dec;

    fn limits(kill: bool) -> RiskLimits {
        RiskLimits {
            max_order_notional: dec!(100000),
            min_confidence: 0.1,
            kill_switch: kill,
        }
    }

    // A rising price series so the fast SMA sits above the slow SMA -> "buy".
    fn rising_candles(n: usize) -> Vec<Candle> {
        let start = Utc::now() - Duration::minutes(n as i64);
        (0..n)
            .map(|i| {
                let price = 100.0 + i as f64; // monotonic uptrend
                let c = Decimal::from_f64(price).unwrap();
                Candle {
                    venue: Venue::Coinbase,
                    symbol: Symbol::new("BTC-USD"),
                    timeframe: Timeframe::M1,
                    ts: start + Duration::minutes(i as i64),
                    open: c,
                    high: c,
                    low: c,
                    close: c,
                    volume: Decimal::ONE,
                }
            })
            .collect()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn proposes_buy_in_uptrend_and_routes() {
        let provider = Registry::with_builtins().build("heuristic").unwrap();
        let agent = Agent::new(provider);
        let candles = rising_candles(60);
        let out = agent
            .propose(&Symbol::new("BTC-USD"), &candles, &limits(false))
            .await
            .unwrap();
        assert_eq!(out.proposal.side, Side::Buy);
        assert!(matches!(out.decision, Decision::Route(_)));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn kill_switch_rejects_even_a_good_proposal() {
        let provider = Registry::with_builtins().build("heuristic").unwrap();
        let agent = Agent::new(provider);
        let candles = rising_candles(60);
        let out = agent
            .propose(&Symbol::new("BTC-USD"), &candles, &limits(true))
            .await
            .unwrap();
        assert!(matches!(out.decision, Decision::Reject(_)));
    }
}
