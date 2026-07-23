//! Polymarket CLOB live broker — **disarmed by default**.
//!
//! Mirrors [`super::coinbase::CoinbaseBroker`]: every arming gate must be flipped
//! deliberately before a single byte reaches the venue, and `submit`
//! short-circuits to a dry-run otherwise. Credentials are read *by name* — from
//! the environment (`from_env`, the `POLYMARKET_*` variables) — and held as
//! [`Secret`], never hardcoded and never logged.
//!
//! **Order SIGNING is built and vector-verified; order SENDING is not.**
//! Polymarket orders are EIP-712 structs signed by the funding wallet's private
//! key. That signing path now exists here ([`PolymarketBroker::sign_order`], on
//! the vector-verified [`super::eip712`] module): even fully armed, `submit`
//! builds and signs the order but deliberately does NOT POST it, returning
//! `LIVE.SANDBOX_VALIDATION_REQUIRED`. Sending is gated on an operator validating
//! the exact CLOB order schema + `verifyingContract` against the venue sandbox —
//! a wrong constant silently rejects real orders, and it cannot be checked
//! without a live wallet. CLOB **L2 auth** (the HMAC scheme authenticating reads)
//! is also wired, so `test_credentials` can confirm a connection without trading.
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

use crate::core::event::{Fill, Side};
use crate::core::{Error, Price, Result, Venue};
use crate::engine::broker::{Broker, Order};
use crate::server::secrets::Secret;

use super::eip712::{self, ClobOrder, Eip712Domain};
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

/// Venue-specific EIP-712 constants for order signing — **operator-configurable,
/// never baked**. A wrong `chain_id` or `verifying_contract` makes the exchange
/// re-derive a different digest and SILENTLY REJECT the signature, so these are
/// read by name (env/config) and the operator must confirm them against
/// Polymarket's authoritative spec. `verifying_contract = None` means "not
/// configured" → signing refuses, keeping an unconfigured broker disarmed-safe.
#[derive(Debug, Clone)]
pub struct OrderDomain {
    /// Polygon mainnet is 137 (the documented default). Confirm per venue.
    pub chain_id: u64,
    /// The CTF-Exchange contract address. There are DISTINCT addresses for the
    /// standard and neg-risk exchanges — the operator supplies the right one.
    pub verifying_contract: Option<[u8; 20]>,
    /// 0 = EOA, 1 = POLY_PROXY, 2 = POLY_GNOSIS_SAFE.
    pub signature_type: u8,
}

impl Default for OrderDomain {
    fn default() -> Self {
        // chain 137 (Polygon) is Polymarket's documented default; the contract is
        // deliberately unset so nothing can sign until an operator configures it.
        OrderDomain {
            chain_id: 137,
            verifying_contract: None,
            signature_type: 0,
        }
    }
}

/// A signed CLOB order: the typed-data order plus its `0x`-hex signature. In this
/// build it is PRODUCED but NOT sent — sending is gated on operator sandbox
/// validation (see [`PolymarketBroker::submit`]).
#[derive(Debug, Clone)]
pub struct SignedOrder {
    pub order: ClobOrder,
    pub signature: String,
}

pub struct PolymarketBroker {
    http: reqwest::Client,
    base: String,
    venue: Venue,
    credentials: Option<Credentials>,
    /// The funding wallet's secp256k1 PRIVATE key, read BY NAME
    /// (`POLYMARKET_WALLET_PRIVATE_KEY`) and held as [`Secret`] — never written to
    /// a file/test/log. `None` → cannot sign. This is the one secret that lets an
    /// armed broker place orders; the assistant never supplies its value.
    wallet_key: Option<Secret>,
    /// EIP-712 signing constants (operator-configurable).
    domain: OrderDomain,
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
            wallet_key: None,
            domain: OrderDomain::default(),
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

    /// Set the wallet signing key (held as a [`Secret`]). Tests pass a fabricated
    /// key; in production it is read by name via [`from_env`](Self::from_env).
    pub fn with_wallet_key(mut self, key: impl Into<String>) -> Self {
        self.wallet_key = Some(Secret::new(key.into()));
        self
    }

    /// Set the EIP-712 signing domain (chain id, verifying contract, sig type).
    pub fn with_domain(mut self, domain: OrderDomain) -> Self {
        self.domain = domain;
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
        // The wallet signing key + the EIP-712 domain, all read BY NAME. The key
        // is the one secret that arms real placement; it is never stored back.
        let wallet_key = var("POLYMARKET_WALLET_PRIVATE_KEY");
        let chain_id = std::env::var("POLYMARKET_CHAIN_ID")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(137);
        let verifying_contract = std::env::var("POLYMARKET_EXCHANGE_ADDRESS")
            .ok()
            .and_then(|s| eip712::parse_address(&s).ok());
        let signature_type = std::env::var("POLYMARKET_SIGNATURE_TYPE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);

        let mut b = Self::new(venue);
        b.credentials = credentials;
        b.wallet_key = wallet_key;
        b.domain = OrderDomain {
            chain_id,
            verifying_contract,
            signature_type,
        };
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

    /// The EIP-712 domain for this broker, erroring if the verifying contract is
    /// not configured (so an unconfigured broker cannot sign).
    fn eip712_domain(&self) -> Result<Eip712Domain> {
        let verifying_contract = self.domain.verifying_contract.ok_or_else(|| {
            Error::Other(anyhow::anyhow!(
                "LIVE.NO_EXCHANGE_ADDRESS: set POLYMARKET_EXCHANGE_ADDRESS to the \
                 CTF-Exchange verifying contract (operator must confirm the correct address)"
            ))
        })?;
        Ok(Eip712Domain {
            name: "Polymarket CTF Exchange".to_string(),
            version: "1".to_string(),
            chain_id: self.domain.chain_id,
            verifying_contract,
        })
    }

    /// Map our [`Order`] + reference price into the exchange's [`ClobOrder`].
    ///
    /// Amounts are in the venue's 1e6 base units. For a BUY the maker gives USDC
    /// (`price·qty`) and takes shares (`qty`); a SELL is the mirror. **This
    /// mapping — rounding, fee handling, and the salt/expiration/nonce policy —
    /// is exactly what the operator must validate against the CLOB sandbox before
    /// arming.**
    fn build_clob_order(
        &self,
        order: &Order,
        reference: Price,
        ts: DateTime<Utc>,
        maker: [u8; 20],
        signer: [u8; 20],
    ) -> Result<ClobOrder> {
        let token_id = order
            .symbol
            .as_str()
            .strip_prefix("PM-")
            .ok_or_else(|| {
                Error::Other(anyhow::anyhow!(
                    "symbol is not PM-<tokenId>: {}",
                    order.symbol.as_str()
                ))
            })?
            .to_string();

        let shares = to_base_units(order.qty.0)?;
        let usdc = to_base_units(reference.0 * order.qty.0)?;
        let (side, maker_amount, taker_amount) = match order.side {
            Side::Buy => (0u8, usdc, shares),
            Side::Sell => (1u8, shares, usdc),
        };

        Ok(ClobOrder {
            // A real placement needs a random salt; deterministic-from-timestamp
            // is fine here because this order is signed for validation, not sent.
            salt: ts.timestamp().max(0) as u128,
            maker,
            signer,
            taker: [0u8; 20],
            token_id,
            maker_amount,
            taker_amount,
            expiration: 0,
            nonce: 0,
            fee_rate_bps: 0,
            side,
            signature_type: self.domain.signature_type,
        })
    }

    /// Build and EIP-712-sign a CLOB order with the wallet key (read by name).
    /// Errors if the key/credentials/domain are not configured. Does NOT send.
    pub fn sign_order(
        &self,
        order: &Order,
        reference: Price,
        ts: DateTime<Utc>,
    ) -> Result<SignedOrder> {
        let key = self.wallet_key.as_ref().ok_or_else(|| {
            Error::Other(anyhow::anyhow!(
                "LIVE.NO_WALLET_KEY: set POLYMARKET_WALLET_PRIVATE_KEY (read by name, never stored)"
            ))
        })?;
        let private_key = eip712::parse_private_key(key.expose())?;
        let signer = eip712::address_of(&private_key)?;

        let creds = self
            .credentials
            .as_ref()
            .ok_or_else(|| Error::Other(anyhow::anyhow!("LIVE.NO_CREDENTIALS")))?;
        let maker = eip712::parse_address(creds.address.expose())?;

        let clob = self.build_clob_order(order, reference, ts, maker, signer)?;
        let digest = clob.digest(&self.eip712_domain()?)?;
        let signature = eip712::sig_hex(&eip712::sign_digest(&private_key, &digest)?);
        Ok(SignedOrder {
            order: clob,
            signature,
        })
    }
}

/// Convert a decimal amount to the venue's 1e6 base units (integer), rejecting
/// negatives and out-of-range magnitudes.
fn to_base_units(v: Decimal) -> Result<u128> {
    use rust_decimal::prelude::ToPrimitive;
    let scaled = (v * Decimal::from(1_000_000u64)).round();
    if scaled.is_sign_negative() {
        return Err(Error::Other(anyhow::anyhow!("negative amount: {v}")));
    }
    scaled
        .to_u128()
        .ok_or_else(|| Error::Other(anyhow::anyhow!("amount out of range: {v}")))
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

        // Armed. The EIP-712 signing path is now BUILT (see `sign_order` and the
        // vector-verified `eip712` module): we build and sign the order here to
        // prove the whole path end-to-end. But we deliberately DO NOT POST it. The
        // exact CLOB order schema + verifyingContract can only be confirmed against
        // Polymarket's sandbox with a live wallet — an OPERATOR step — and a
        // subtly-wrong constant silently rejects real orders. So sending stays
        // gated behind that validation: no byte reaches the venue from here.
        let signed = self.sign_order(order, reference, ts)?;
        tracing::warn!(
            symbol = order.symbol.as_str(),
            side = ?order.side,
            qty = %order.qty,
            "Polymarket order SIGNED but NOT sent — sending is gated on operator sandbox validation"
        );
        // Keep the signed order out of logs; the signature and amounts are not
        // secrets, but they are noise and could leak the wallet address.
        let _ = signed;
        Err(Error::Other(anyhow::anyhow!(
            "LIVE.SANDBOX_VALIDATION_REQUIRED: the order was EIP-712 signed, but sending is \
             gated until the CLOB order schema + verifyingContract are validated against the \
             venue sandbox (an operator step). No order was sent."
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

    /// A 32-byte secp256k1 key (privkey = 1) whose address is the canonical
    /// `0x7e5f…395bdf`. Fabricated — never a real funding key.
    const TEST_WALLET_KEY: &str =
        "0x0000000000000000000000000000000000000000000000000000000000000001";

    fn signing_broker() -> PolymarketBroker {
        PolymarketBroker::new(Venue::PolymarketUs)
            .with_credentials(creds())
            .with_wallet_key(TEST_WALLET_KEY)
            .with_domain(OrderDomain {
                chain_id: 137,
                verifying_contract: Some([0x11; 20]),
                signature_type: 0,
            })
    }

    fn fully_armed() -> ArmingGates {
        ArmingGates {
            kill_switch: false,
            live_enabled: true,
            dry_run: false,
            credentials_tested: true,
        }
    }

    #[test]
    fn sign_order_signs_with_the_wallet_and_maps_a_buy() {
        let signed = signing_broker()
            .sign_order(&order(), Price(dec!(0.52)), ts())
            .unwrap();

        // The signer field is the wallet's derived address (privkey 1).
        let mut pk1 = [0u8; 32];
        pk1[31] = 1;
        assert_eq!(signed.order.signer, eip712::address_of(&pk1).unwrap());

        // A 65-byte signature → `0x` + 130 hex chars.
        assert!(signed.signature.starts_with("0x"));
        assert_eq!(signed.signature.len(), 2 + 130);

        // BUY: side 0; maker gives USDC (0.52·10 = 5.2 → 5_200_000), takes shares
        // (10 → 10_000_000). tokenId is the symbol minus the PM- prefix.
        assert_eq!(signed.order.side, 0);
        assert_eq!(signed.order.maker_amount, 5_200_000);
        assert_eq!(signed.order.taker_amount, 10_000_000);
        assert_eq!(signed.order.token_id, "71321045");
    }

    #[test]
    fn a_sell_mirrors_the_amounts() {
        let mut o = order();
        o.side = Side::Sell;
        let signed = signing_broker()
            .sign_order(&o, Price(dec!(0.52)), ts())
            .unwrap();
        assert_eq!(signed.order.side, 1);
        assert_eq!(signed.order.maker_amount, 10_000_000, "gives shares");
        assert_eq!(signed.order.taker_amount, 5_200_000, "takes USDC");
    }

    #[test]
    fn signing_requires_the_wallet_key() {
        let b = PolymarketBroker::new(Venue::PolymarketUs)
            .with_credentials(creds())
            .with_domain(OrderDomain {
                chain_id: 137,
                verifying_contract: Some([0x11; 20]),
                signature_type: 0,
            });
        let err = b
            .sign_order(&order(), Price(dec!(0.52)), ts())
            .unwrap_err()
            .to_string();
        assert!(err.contains("NO_WALLET_KEY"), "got: {err}");
    }

    #[test]
    fn signing_requires_the_exchange_address() {
        // Default domain leaves verifying_contract unset.
        let b = PolymarketBroker::new(Venue::PolymarketUs)
            .with_credentials(creds())
            .with_wallet_key(TEST_WALLET_KEY);
        let err = b
            .sign_order(&order(), Price(dec!(0.52)), ts())
            .unwrap_err()
            .to_string();
        assert!(err.contains("NO_EXCHANGE_ADDRESS"), "got: {err}");
    }

    /// The safety property: even FULLY ARMED, submit signs but never sends — it
    /// returns the sandbox-validation gate and records no fill.
    #[test]
    fn an_armed_submit_signs_but_never_sends() {
        let mut b = signing_broker();
        b.gates = fully_armed();
        assert!(b.gates.is_armed(), "the test broker is armed");

        let err = b
            .submit(&order(), Price(dec!(0.52)), ts())
            .unwrap_err()
            .to_string();
        assert!(err.contains("SANDBOX_VALIDATION_REQUIRED"), "got: {err}");
        assert!(
            b.simulated.is_empty(),
            "armed path sends nothing and records no simulated fill"
        );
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
