//! Polymarket CLOB live broker — **disarmed by default**.
//!
//! Mirrors [`super::coinbase::CoinbaseBroker`]: every arming gate must be flipped
//! deliberately before a single byte reaches the venue, and `submit`
//! short-circuits to a dry-run otherwise. Credentials are read *by name* — from
//! the environment (`from_env`, the `POLYMARKET_*` variables) — and held as
//! [`Secret`], never hardcoded and never logged.
//!
//! **Order placement is intentionally unbuilt.** Polymarket orders are EIP-712
//! structs signed by the funding wallet's private key; that signing path is a
//! deliberate, un-armed follow-up. What *is* wired here is CLOB **L2 auth** — the
//! HMAC scheme that authenticates reads — so `test_credentials` can confirm a
//! connection without any ability to trade.
//!
//! Polymarket L2 request auth (per the CLOB docs) sends five headers:
//! `POLY_ADDRESS`, `POLY_API_KEY`, `POLY_PASSPHRASE`, `POLY_TIMESTAMP`, and
//! `POLY_SIGNATURE = base64url(HMAC_SHA256(base64url_decode(secret),
//! timestamp + method + path + body))`.

use base64::Engine as _;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use sha2::Sha256;

use crate::core::event::Fill;
use crate::core::{Error, Price, Result, Venue};
use crate::engine::broker::{Broker, Order};
use crate::server::secrets::Secret;

// The arming gates are the same four switches the Coinbase live broker uses;
// share the type rather than re-defining it (one place answers "are we armed?").
use super::coinbase::ArmingGates;

const BASE: &str = "https://clob.polymarket.com";

/// The four credentials Polymarket L2 auth needs. Held as [`Secret`], so a stray
/// `Debug`/log cannot leak them. The wallet PRIVATE key (for EIP-712 order
/// signing) is deliberately NOT held here — this adapter never places orders.
#[derive(Debug, Clone)]
pub struct Credentials {
    pub key: Secret,
    pub secret: Secret,
    pub passphrase: Secret,
    /// The funder/proxy wallet address (`POLY_ADDRESS`), not a secret key.
    pub address: Secret,
}

pub struct PolymarketBroker {
    http: reqwest::Client,
    base: String,
    venue: Venue,
    credentials: Option<Credentials>,
    pub gates: ArmingGates,
    /// Orders that would have been sent. In dry-run this is the whole output.
    pub simulated: Vec<Order>,
}

impl PolymarketBroker {
    pub fn new(venue: Venue) -> Self {
        PolymarketBroker {
            http: reqwest::Client::builder()
                .user_agent(concat!("quant/", env!("CARGO_PKG_VERSION")))
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .expect("client builds"),
            base: BASE.to_string(),
            venue,
            credentials: None,
            gates: ArmingGates::default(),
            simulated: Vec::new(),
        }
    }

    /// Point at a mock server, for tests.
    pub fn with_base(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    pub fn with_credentials(mut self, credentials: Credentials) -> Self {
        self.credentials = Some(credentials);
        self
    }

    /// Load credentials from the environment — all four of `POLYMARKET_API_KEY`,
    /// `POLYMARKET_API_SECRET`, `POLYMARKET_API_PASSPHRASE`, and
    /// `POLYMARKET_WALLET_ADDRESS` (see `polymarket.env.example`). Any missing or
    /// empty → no credentials, so the broker stays disarmed. Values are never
    /// read from source or written back.
    pub fn from_env(venue: Venue) -> Self {
        let var = |k: &str| {
            std::env::var(k)
                .ok()
                .filter(|v| !v.is_empty())
                .map(Secret::new)
        };
        let credentials = match (
            var("POLYMARKET_API_KEY"),
            var("POLYMARKET_API_SECRET"),
            var("POLYMARKET_API_PASSPHRASE"),
            var("POLYMARKET_WALLET_ADDRESS"),
        ) {
            (Some(key), Some(secret), Some(passphrase), Some(address)) => Some(Credentials {
                key,
                secret,
                passphrase,
                address,
            }),
            _ => None,
        };
        let mut b = Self::new(venue);
        b.credentials = credentials;
        b
    }

    pub fn venue(&self) -> Venue {
        self.venue
    }

    /// Sign per Polymarket CLOB L2 auth.
    ///
    /// `base64url(HMAC_SHA256(base64url_decode(secret), timestamp+method+path+body))`.
    /// The API secret is base64url and must be DECODED before use as the HMAC key.
    pub fn sign(
        secret_b64url: &str,
        timestamp: &str,
        method: &str,
        path: &str,
        body: &str,
    ) -> Result<String> {
        let key = base64::engine::general_purpose::URL_SAFE
            .decode(secret_b64url)
            .map_err(|e| {
                Error::Other(anyhow::anyhow!("polymarket secret is not base64url: {e}"))
            })?;
        let mut mac = Hmac::<Sha256>::new_from_slice(&key)
            .map_err(|e| Error::Other(anyhow::anyhow!("hmac key: {e}")))?;
        mac.update(format!("{timestamp}{method}{path}{body}").as_bytes());
        Ok(base64::engine::general_purpose::URL_SAFE.encode(mac.finalize().into_bytes()))
    }

    /// The five L2 auth headers for a request. Errors if no credentials are set.
    fn l2_headers(
        &self,
        method: &str,
        path: &str,
        body: &str,
    ) -> Result<[(&'static str, String); 5]> {
        let creds = self
            .credentials
            .as_ref()
            .ok_or_else(|| Error::Other(anyhow::anyhow!("LIVE.NO_CREDENTIALS")))?;
        let ts = Utc::now().timestamp().to_string();
        let sig = Self::sign(creds.secret.expose(), &ts, method, path, body)?;
        Ok([
            ("POLY_ADDRESS", creds.address.expose().to_string()),
            ("POLY_API_KEY", creds.key.expose().to_string()),
            ("POLY_PASSPHRASE", creds.passphrase.expose().to_string()),
            ("POLY_TIMESTAMP", ts),
            ("POLY_SIGNATURE", sig),
        ])
    }

    /// Probe the credentials with an authenticated READ — no trade.
    ///
    /// GETs the API keys registered for the address (an L2-authenticated
    /// endpoint). Success → `Ok(true)`; 401/403 → `Ok(false)` (bad/absent auth);
    /// anything else is a transport-level error. This is the "test the
    /// connection" path; it cannot place an order.
    pub async fn test_credentials(&self) -> Result<bool> {
        let path = "/auth/api-keys";
        let headers = self.l2_headers("GET", path, "")?;
        let mut req = self.http.get(format!("{}{}", self.base, path));
        for (name, value) in headers {
            req = req.header(name, value);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| Error::VenueUnavailable(e.to_string()))?;
        match resp.status().as_u16() {
            200..=299 => Ok(true),
            401 | 403 => Ok(false),
            // A rate-limited probe is retryable — surface it as such, matching the
            // candle adapter, so backoff logic that keys on VenueRateLimited works.
            429 => Err(Error::VenueRateLimited),
            other => Err(Error::VenueRejected {
                status: other,
                body: resp.text().await.unwrap_or_default(),
            }),
        }
    }
}

impl Broker for PolymarketBroker {
    /// Dry-run unless every gate is flipped; armed submission is deliberately
    /// unbuilt (no live trade is ever executed by this adapter).
    fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill> {
        if let Err(code) = self.gates.check() {
            self.simulated.push(order.clone());
            tracing::info!(
                %code,
                symbol = order.symbol.as_str(),
                side = ?order.side,
                qty = %order.qty,
                "DRY RUN — Polymarket order not sent"
            );
            return Ok(Fill {
                ts,
                symbol: order.symbol.clone(),
                side: order.side,
                qty: order.qty,
                price: reference,
                fee: Price(Decimal::ZERO),
            });
        }

        // Armed. Unlike the Coinbase broker (whose live order logic is built as
        // the opt-in `place_order`), Polymarket order placement needs EIP-712
        // typed-data signing with a secp256k1 wallet key — and the workspace has
        // no secp256k1 / EIP-712 crypto deps. Implementing that hash+signature
        // blind, with no way to validate it against the venue, is a money-path
        // hazard (a subtly-wrong signature = rejected orders), so it is a scoped
        // follow-up: add the crypto deps, implement the CLOB order EIP-712 hash to
        // spec, and validate against the sandbox before wiring. No trade here.
        Err(Error::Other(anyhow::anyhow!(
            "LIVE.NOT_IMPLEMENTED: Polymarket order placement needs EIP-712 signing \
             (secp256k1) — crypto deps + venue validation required, deliberately unbuilt"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::event::Side;
    use crate::core::{Quantity, Symbol};
    use rust_decimal_macros::dec;

    /// Fabricated test credentials — never a real key. The secret is a valid
    /// base64url string so signing succeeds.
    fn creds() -> Credentials {
        let secret_b64url = base64::engine::general_purpose::URL_SAFE.encode(b"test-secret");
        Credentials {
            key: Secret::new("test-key-id"),
            secret: Secret::new(secret_b64url),
            passphrase: Secret::new("test-pass"),
            address: Secret::new("0xabc0000000000000000000000000000000000000"),
        }
    }

    fn order() -> Order {
        Order {
            venue: Venue::PolymarketUs,
            symbol: Symbol::new("PM-71321045").unwrap(),
            side: Side::Buy,
            qty: Quantity(dec!(10)),
        }
    }

    fn ts() -> DateTime<Utc> {
        Utc.timestamp_opt(1_704_117_600, 0).unwrap()
    }
    use chrono::TimeZone;

    #[test]
    fn a_new_broker_is_disarmed_with_no_credentials() {
        let b = PolymarketBroker::new(Venue::PolymarketUs);
        assert!(!b.gates.is_armed(), "fresh broker cannot trade");
        assert!(b.credentials.is_none());
        assert_eq!(b.venue(), Venue::PolymarketUs);
    }

    #[test]
    fn a_disarmed_submit_is_a_dry_run_not_a_send() {
        let mut b = PolymarketBroker::new(Venue::PolymarketUs).with_credentials(creds());
        let fill = b.submit(&order(), Price(dec!(0.52)), ts()).unwrap();
        // A synthetic fill at the reference, and the order recorded as simulated.
        assert_eq!(fill.price, Price(dec!(0.52)));
        assert_eq!(fill.qty, Quantity(dec!(10)));
        assert_eq!(b.simulated.len(), 1, "the order was recorded, not sent");
    }

    #[test]
    fn signing_decodes_the_base64url_secret_and_is_deterministic() {
        let s = base64::engine::general_purpose::URL_SAFE.encode(b"k");
        let a = PolymarketBroker::sign(&s, "1", "GET", "/x", "").unwrap();
        let b = PolymarketBroker::sign(&s, "1", "GET", "/x", "").unwrap();
        assert_eq!(a, b, "same inputs -> same signature");
        assert!(!a.is_empty());
    }

    #[test]
    fn each_signed_component_changes_the_signature() {
        let s = base64::engine::general_purpose::URL_SAFE.encode(b"k");
        let base = PolymarketBroker::sign(&s, "1", "GET", "/x", "").unwrap();
        assert_ne!(
            base,
            PolymarketBroker::sign(&s, "2", "GET", "/x", "").unwrap()
        );
        assert_ne!(
            base,
            PolymarketBroker::sign(&s, "1", "POST", "/x", "").unwrap()
        );
        assert_ne!(
            base,
            PolymarketBroker::sign(&s, "1", "GET", "/y", "").unwrap()
        );
        assert_ne!(
            base,
            PolymarketBroker::sign(&s, "1", "GET", "/x", "b").unwrap()
        );
    }

    #[test]
    fn a_non_base64_secret_is_a_clear_error() {
        assert!(PolymarketBroker::sign("!!!not base64!!!", "1", "GET", "/x", "").is_err());
    }

    #[test]
    fn l2_headers_carry_the_five_poly_fields() {
        let b = PolymarketBroker::new(Venue::PolymarketUs).with_credentials(creds());
        let h = b.l2_headers("GET", "/auth/api-keys", "").unwrap();
        let names: Vec<&str> = h.iter().map(|(n, _)| *n).collect();
        assert!(names.contains(&"POLY_ADDRESS"));
        assert!(names.contains(&"POLY_API_KEY"));
        assert!(names.contains(&"POLY_PASSPHRASE"));
        assert!(names.contains(&"POLY_TIMESTAMP"));
        assert!(names.contains(&"POLY_SIGNATURE"));
        // The key id and passphrase are the fabricated values; the signature is
        // non-empty.
        let by = |k: &str| {
            h.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        assert_eq!(by("POLY_API_KEY"), "test-key-id");
        assert!(!by("POLY_SIGNATURE").is_empty());
    }

    #[test]
    fn credentials_do_not_leak_in_debug_output() {
        let secret_b64url = base64::engine::general_purpose::URL_SAFE.encode(b"super-secret-value");
        let c = Credentials {
            key: Secret::new("kid"),
            secret: Secret::new(&secret_b64url),
            passphrase: Secret::new("pass-phrase-value"),
            address: Secret::new("0xdead"),
        };
        let printed = format!("{c:?}");
        assert!(!printed.contains(&secret_b64url));
        assert!(!printed.contains("pass-phrase-value"));
        assert!(printed.contains("Secret(***)"));
    }

    #[tokio::test]
    async fn test_credentials_without_credentials_is_an_error() {
        let b = PolymarketBroker::new(Venue::PolymarketUs);
        assert!(b.test_credentials().await.is_err());
    }

    // --- networked auth path, against a mock (wiremock) ----------------------
    use wiremock::matchers::{header_exists, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn test_credentials_reports_success_and_signs_the_request() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/auth/api-keys"))
            .and(header_exists("POLY_SIGNATURE"))
            .and(header_exists("POLY_API_KEY"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"apiKeys": []})),
            )
            .mount(&server)
            .await;
        let b = PolymarketBroker::new(Venue::PolymarketUs)
            .with_base(server.uri())
            .with_credentials(creds());
        assert!(
            b.test_credentials().await.unwrap(),
            "authenticated read succeeds"
        );
    }

    #[tokio::test]
    async fn test_credentials_maps_auth_failure_to_false() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let b = PolymarketBroker::new(Venue::PolymarketUs)
            .with_base(server.uri())
            .with_credentials(creds());
        assert!(
            !b.test_credentials().await.unwrap(),
            "401 -> Ok(false), a clear no"
        );
    }

    #[tokio::test]
    async fn test_credentials_maps_429_to_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let b = PolymarketBroker::new(Venue::PolymarketUs)
            .with_base(server.uri())
            .with_credentials(creds());
        assert!(
            matches!(
                b.test_credentials().await.unwrap_err(),
                Error::VenueRateLimited
            ),
            "429 -> retryable rate-limit error"
        );
    }

    #[tokio::test]
    async fn test_credentials_propagates_a_server_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;
        let b = PolymarketBroker::new(Venue::PolymarketUs)
            .with_base(server.uri())
            .with_credentials(creds());
        assert!(
            b.test_credentials().await.is_err(),
            "5xx is a transport error"
        );
    }
}
