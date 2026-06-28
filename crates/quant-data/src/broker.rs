//! Real Coinbase execution — implemented with **safety first**.
//!
//! [`CoinbaseBroker`] implements the [`Broker`] trait, so it drops into the same
//! engine/strategy code as the backtest and paper brokers. But it defaults to
//! **dry-run**: it builds and *logs* the exact order it would send, returns a
//! synthetic id, and **never touches the network**. Real orders require all of:
//! `dry_run = false`, credentials present, and (enforced by callers) the risk
//! kill switch off and `live.enabled = true`.
//!
//! Order requests are signed with HMAC-SHA256 per Coinbase Exchange's scheme.
//!
//! ## What this crate teaches (Rust)
//! - HMAC signing (`hmac` + `sha2` + `base64`).
//! - Gating dangerous side effects behind explicit, layered checks.
//! - `AtomicU64` for a lock-free counter.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use hmac::{Hmac, Mac};
use quant_core::{Broker, Error, OrderId, OrderRequest, OrderSize, Position, Side};
use rust_decimal::prelude::ToPrimitive;
use sha2::Sha256;

use crate::COINBASE_BASE;

/// Coinbase Exchange API credentials. The secret is base64-encoded (as Coinbase
/// issues it). Loaded from the environment, never the config file.
#[derive(Clone)]
pub struct CoinbaseCredentials {
    pub api_key: String,
    pub api_secret: String,
    pub api_passphrase: String,
}

/// A live Coinbase broker that defaults to safe dry-run mode.
pub struct CoinbaseBroker {
    http: reqwest::Client,
    base: String,
    creds: Option<CoinbaseCredentials>,
    dry_run: bool,
    /// Defense-in-depth: reject any single order larger than this size.
    max_order_size: f64,
    seq: AtomicU64,
}

impl CoinbaseBroker {
    pub fn new(creds: Option<CoinbaseCredentials>, dry_run: bool, max_order_size: f64) -> Self {
        CoinbaseBroker {
            http: reqwest::Client::builder()
                .user_agent("quant/0.1")
                .timeout(Duration::from_secs(15))
                .build()
                .expect("reqwest client builds"),
            base: COINBASE_BASE.to_string(),
            creds,
            dry_run,
            max_order_size,
            seq: AtomicU64::new(0),
        }
    }

    /// Real orders are sent only when armed: not dry-run AND credentials present.
    pub fn is_armed(&self) -> bool {
        !self.dry_run && self.creds.is_some()
    }

    /// A safe pre-flight check: verify venue connectivity (public endpoint) and
    /// report the safety posture. Does not place orders.
    pub async fn reconcile(&self) -> String {
        let reachable = self
            .http
            .get(format!("{}/time", self.base))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false);
        format!(
            "venue_reachable={reachable} armed={} dry_run={} credentials={}",
            self.is_armed(),
            self.dry_run,
            self.creds.is_some()
        )
    }
}

#[async_trait]
impl Broker for CoinbaseBroker {
    async fn place(&self, order: OrderRequest) -> quant_core::Result<OrderId> {
        let side = match order.side {
            Side::Buy => "buy",
            Side::Sell => "sell",
        };

        // Coinbase market orders take either `size` (base units) or `funds` (quote
        // notional). Map our explicit OrderSize onto the right field.
        let mut body = serde_json::json!({
            "type": "market",
            "side": side,
            "product_id": order.symbol.as_str(),
        });
        match order.size {
            OrderSize::Base(units) => {
                let size = units
                    .to_f64()
                    .ok_or_else(|| Error::Invalid("order size not representable".into()))?;
                if size <= 0.0 {
                    return Err(Error::Invalid("order size must be positive".into()));
                }
                // Defense-in-depth: cap base size (notional is capped upstream).
                if size > self.max_order_size {
                    return Err(Error::Venue(format!(
                        "order size {size} exceeds cap {}",
                        self.max_order_size
                    )));
                }
                body["size"] = serde_json::json!(format!("{size}"));
            }
            OrderSize::Quote(notional) => {
                let funds = notional
                    .to_f64()
                    .ok_or_else(|| Error::Invalid("order funds not representable".into()))?;
                if funds <= 0.0 {
                    return Err(Error::Invalid("order funds must be positive".into()));
                }
                body["funds"] = serde_json::json!(format!("{funds}"));
            }
        }
        let path = "/orders";

        // --- the safety gate ---
        if !self.is_armed() {
            tracing::warn!(path, %body, "DRY-RUN: order constructed but NOT sent");
            let n = self.seq.fetch_add(1, Ordering::SeqCst);
            return Ok(OrderId(format!("dryrun-{n}")));
        }

        // --- armed: sign and send a real order ---
        let creds = self.creds.as_ref().expect("armed implies credentials");
        let timestamp = chrono::Utc::now().timestamp().to_string();
        let body_str = body.to_string();
        let signature = sign_request(&creds.api_secret, &timestamp, "POST", path, &body_str)?;

        let resp = self
            .http
            .post(format!("{}{}", self.base, path))
            .header("CB-ACCESS-KEY", &creds.api_key)
            .header("CB-ACCESS-SIGN", signature)
            .header("CB-ACCESS-TIMESTAMP", timestamp)
            .header("CB-ACCESS-PASSPHRASE", &creds.api_passphrase)
            .header("Content-Type", "application/json")
            .body(body_str)
            .send()
            .await
            .map_err(|e| Error::Venue(format!("order request failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(Error::Venue(format!("Coinbase {status}: {text}")));
        }

        #[derive(serde::Deserialize)]
        struct OrderResponse {
            id: String,
        }
        let placed: OrderResponse = resp
            .json()
            .await
            .map_err(|e| Error::Venue(format!("bad order response: {e}")))?;
        Ok(OrderId(placed.id))
    }

    async fn cancel(&self, id: &OrderId) -> quant_core::Result<()> {
        if !self.is_armed() {
            tracing::warn!(order = %id.0, "DRY-RUN: cancel not sent");
            return Ok(());
        }
        // Armed cancel would DELETE /orders/{id}; omitted here pending live tests.
        Err(Error::NotImplemented("CoinbaseBroker::cancel (armed)"))
    }

    async fn positions(&self) -> quant_core::Result<Vec<Position>> {
        // Coinbase spot has balances, not positions matching our model; the live
        // reconciliation reads balances separately. Return empty for now.
        Ok(Vec::new())
    }
}

/// Coinbase Exchange request signature: base64( HMAC-SHA256( secret,
/// timestamp + method + path + body ) ), where `secret` is base64-decoded first.
fn sign_request(
    secret_b64: &str,
    timestamp: &str,
    method: &str,
    path: &str,
    body: &str,
) -> quant_core::Result<String> {
    let key = STANDARD
        .decode(secret_b64)
        .map_err(|e| Error::Invalid(format!("api secret is not valid base64: {e}")))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&key)
        .map_err(|e| Error::Invalid(format!("hmac key error: {e}")))?;
    mac.update(format!("{timestamp}{method}{path}{body}").as_bytes());
    Ok(STANDARD.encode(mac.finalize().into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quant_core::{OrderType, Symbol};
    use rust_decimal_macros::dec;

    fn order(side: Side, qty: rust_decimal::Decimal) -> OrderRequest {
        OrderRequest {
            symbol: Symbol::new("BTC-USD"),
            side,
            size: OrderSize::Base(qty),
            order_type: OrderType::Market,
            limit_price: None,
        }
    }

    #[test]
    fn signature_is_deterministic_and_well_formed() {
        // secret = base64("secret")
        let sig = sign_request("c2VjcmV0", "1700000000", "POST", "/orders", "{}").unwrap();
        // Same inputs -> same signature.
        let sig2 = sign_request("c2VjcmV0", "1700000000", "POST", "/orders", "{}").unwrap();
        assert_eq!(sig, sig2);
        // HMAC-SHA256 is 32 bytes -> 44 base64 chars, and decodes back to 32 bytes.
        assert_eq!(STANDARD.decode(&sig).unwrap().len(), 32);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dry_run_never_sends_and_returns_synthetic_id() {
        let broker = CoinbaseBroker::new(None, true, 1.0);
        assert!(!broker.is_armed());
        let id = broker.place(order(Side::Buy, dec!(0.01))).await.unwrap();
        assert!(id.0.starts_with("dryrun-"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn enforces_size_cap() {
        let broker = CoinbaseBroker::new(None, true, 0.5);
        // 1.0 > cap 0.5 -> rejected before any send.
        assert!(broker.place(order(Side::Buy, dec!(1.0))).await.is_err());
    }
}
