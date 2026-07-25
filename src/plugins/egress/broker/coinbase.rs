//! Coinbase Exchange live broker.
//!
//! **Disarmed by default.** Every gate below must pass before a single byte
//! reaches the venue; `submit` short-circuits *before* the HTTP call otherwise.
//! The gates are a separate, testable type rather than a chain of `if`s inside
//! the submit path, because "did we check everything?" should be answerable by
//! reading one function.

use base64::Engine as _;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use sha2::Sha256;

use crate::core::event::{Fill, Side};
use crate::core::{Error, Price, Result, Venue};
use crate::engine::broker::{Broker, Order};
use crate::server::secrets::Secret;

const BASE: &str = "https://api.exchange.coinbase.com";

/// Credentials. Held as `Secret`, so a stray `Debug` cannot leak them.
#[derive(Debug, Clone)]
pub struct Credentials {
    pub key: Secret,
    pub secret: Secret,
    pub passphrase: Secret,
}

/// Everything that must be true before a real order is sent.
///
/// Four independent switches, each of which must be flipped deliberately. Any
/// one of them being wrong means nothing is sent — and the reason is reported
/// as a status code, not a bare failure.
#[derive(Debug, Clone)]
pub struct ArmingGates {
    /// Global halt. `true` blocks everything.
    pub kill_switch: bool,
    /// Must be explicitly enabled in config.
    pub live_enabled: bool,
    /// Must be explicitly disarmed. Defaults to true = simulate only.
    pub dry_run: bool,
    /// Credentials present AND tested against the venue.
    pub credentials_tested: bool,
}

impl Default for ArmingGates {
    fn default() -> Self {
        // A freshly constructed broker cannot trade. That is the point.
        ArmingGates {
            kill_switch: true,
            live_enabled: false,
            dry_run: true,
            credentials_tested: false,
        }
    }
}

impl ArmingGates {
    /// `Ok(())` only when every gate permits a real order.
    pub fn check(&self) -> std::result::Result<(), &'static str> {
        if self.kill_switch {
            return Err("LIVE.KILL_SWITCH_ENGAGED");
        }
        if !self.live_enabled {
            return Err("LIVE.NOT_ENABLED");
        }
        if self.dry_run {
            return Err("LIVE.DRY_RUN");
        }
        if !self.credentials_tested {
            return Err("LIVE.NO_CREDENTIALS");
        }
        Ok(())
    }

    pub fn is_armed(&self) -> bool {
        self.check().is_ok()
    }
}

pub struct CoinbaseBroker {
    http: reqwest::Client,
    base: String,
    credentials: Option<Credentials>,
    pub gates: ArmingGates,
    /// Orders that would have been sent. In dry-run this is the whole output.
    pub simulated: Vec<Order>,
}

impl CoinbaseBroker {
    pub fn new() -> Self {
        CoinbaseBroker {
            http: crate::net::http_client(crate::net::Profile::Egress),
            base: BASE.to_string(),
            credentials: None,
            gates: ArmingGates::default(),
            simulated: Vec::new(),
        }
    }

    pub fn with_base(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    pub fn with_credentials(mut self, credentials: Credentials) -> Self {
        self.credentials = Some(credentials);
        self
    }

    /// Sign a request per Coinbase Exchange auth.
    ///
    /// `base64(HMAC_SHA256(base64_decode(secret), timestamp + method + path + body))`
    ///
    /// The secret is base64 and must be DECODED before use as the key — signing
    /// with the literal string produces a valid-looking signature the venue
    /// rejects, which is a genuinely confusing hour to lose.
    pub fn sign(
        secret_b64: &str,
        timestamp: &str,
        method: &str,
        path: &str,
        body: &str,
    ) -> Result<String> {
        let key = base64::engine::general_purpose::STANDARD
            .decode(secret_b64)
            .map_err(|e| Error::Other(anyhow::anyhow!("secret is not valid base64: {e}")))?;

        let mut mac = Hmac::<Sha256>::new_from_slice(&key)
            .map_err(|e| Error::Other(anyhow::anyhow!("hmac key: {e}")))?;
        mac.update(format!("{timestamp}{method}{path}{body}").as_bytes());

        Ok(base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes()))
    }

    fn order_body(order: &Order) -> String {
        let side = match order.side {
            Side::Buy => "buy",
            Side::Sell => "sell",
        };
        serde_json::json!({
            "type": "market",
            "side": side,
            "product_id": order.symbol.as_str(),
            "size": order.qty.0.to_string(),
        })
        .to_string()
    }

    /// Venue-reported balances. Used by startup reconciliation.
    ///
    /// Read-only, so it runs whenever credentials exist — reconciliation must
    /// work before the account is armed for trading, not after.
    pub async fn balances(&self) -> Result<Vec<(String, Decimal)>> {
        let creds = self
            .credentials
            .as_ref()
            .ok_or_else(|| Error::Other(anyhow::anyhow!("LIVE.NO_CREDENTIALS")))?;

        let path = "/accounts";
        let ts = Utc::now().timestamp().to_string();
        let sign = Self::sign(creds.secret.expose(), &ts, "GET", path, "")?;

        let resp = self
            .http
            .get(format!("{}{}", self.base, path))
            .header("CB-ACCESS-KEY", creds.key.expose())
            .header("CB-ACCESS-SIGN", sign)
            .header("CB-ACCESS-TIMESTAMP", ts)
            .header("CB-ACCESS-PASSPHRASE", creds.passphrase.expose())
            .send()
            .await
            .map_err(|e| Error::VenueUnavailable(e.to_string()))?;

        match resp.status().as_u16() {
            200..=299 => {}
            // A rate-limited read is retryable — surface VenueRateLimited (which
            // `Error::retryable()` says to back off on) rather than folding it into
            // the non-retryable VenueRejected, matching the Polymarket broker and
            // the candle adapters so reconciliation backs off instead of aborting.
            429 => return Err(Error::VenueRateLimited),
            other => {
                return Err(Error::VenueRejected {
                    status: other,
                    body: resp.text().await.unwrap_or_default(),
                });
            }
        }

        let rows: Vec<serde_json::Value> = resp
            .json()
            .await
            .map_err(|e| Error::VenueUnavailable(e.to_string()))?;

        Ok(rows
            .iter()
            .filter_map(|r| {
                Some((
                    r.get("currency")?.as_str()?.to_string(),
                    r.get("balance")?.as_str()?.parse().ok()?,
                ))
            })
            .collect())
    }

    /// Resting orders. **Reconciliation must read these BEFORE positions.**
    ///
    /// On spot a resting stop holds the base balance, so an unknown open order
    /// makes both `flatten` and position reconciliation wrong.
    ///
    /// Two ways that invariant used to break silently, both fixed here:
    ///
    /// - **A non-success response must be an error, never an empty book.** The
    ///   old code parsed the body without checking the status, so a 401/403/5xx
    ///   (an error object, not an array) at best surfaced as a parse error and at
    ///   worst as an empty list — reconciliation would then believe nothing is
    ///   resting. `balances()` already guards this way; `open_orders` now does too.
    /// - **The Exchange API cursor-paginates.** `/orders` returns at most one
    ///   page and a `cb-after` header pointing at the next; reading only the first
    ///   page hides every resting order beyond it. We follow the cursor to the end.
    pub async fn open_orders(&self) -> Result<Vec<String>> {
        let creds = self
            .credentials
            .as_ref()
            .ok_or_else(|| Error::Other(anyhow::anyhow!("LIVE.NO_CREDENTIALS")))?;

        let mut ids = Vec::new();
        let mut after: Option<String> = None;
        // Backstop against a venue that never stops handing back a cursor: a real
        // resting-order set is tiny, so 1000 pages (100k orders) can only be a bug.
        for _ in 0..1000 {
            let path = match &after {
                Some(cursor) => format!("/orders?status=open&limit=100&after={cursor}"),
                None => "/orders?status=open&limit=100".to_string(),
            };
            let ts = Utc::now().timestamp().to_string();
            let sign = Self::sign(creds.secret.expose(), &ts, "GET", &path, "")?;

            let resp = self
                .http
                .get(format!("{}{}", self.base, path))
                .header("CB-ACCESS-KEY", creds.key.expose())
                .header("CB-ACCESS-SIGN", sign)
                .header("CB-ACCESS-TIMESTAMP", ts)
                .header("CB-ACCESS-PASSPHRASE", creds.passphrase.expose())
                .send()
                .await
                .map_err(|e| Error::VenueUnavailable(e.to_string()))?;

            // Fail loud on a non-success status — an empty book here is dangerous.
            // A 429 is retryable (VenueRateLimited), not a hard rejection, so a
            // paginated walk that trips the rate limit can back off and resume.
            match resp.status().as_u16() {
                200..=299 => {}
                429 => return Err(Error::VenueRateLimited),
                other => {
                    return Err(Error::VenueRejected {
                        status: other,
                        body: resp.text().await.unwrap_or_default(),
                    });
                }
            }

            // The next-page cursor is a response header, read before the body is
            // consumed by `.json()`.
            let next = resp
                .headers()
                .get("cb-after")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());

            let rows: Vec<serde_json::Value> = resp
                .json()
                .await
                .map_err(|e| Error::VenueUnavailable(e.to_string()))?;
            let page_len = rows.len();
            ids.extend(Self::order_ids(&rows));

            // Stop when the venue offers no further cursor, the cursor stops
            // advancing, or the page came back empty.
            match next {
                Some(cursor) if page_len > 0 && Some(&cursor) != after.as_ref() => {
                    after = Some(cursor)
                }
                _ => break,
            }
        }
        Ok(ids)
    }

    /// Extract order ids from an Exchange `/orders` page. Split out so the
    /// id-shape handling (skip rows without a string `id`) is unit-testable
    /// without a live venue.
    fn order_ids(rows: &[serde_json::Value]) -> Vec<String> {
        rows.iter()
            .filter_map(|r| Some(r.get("id")?.as_str()?.to_string()))
            .collect()
    }

    /// Probe the credentials without placing anything.
    ///
    /// This is what `POST /secrets/{name}/test` should call before arming, so a
    /// wrong key is found deliberately rather than at the first order.
    pub async fn test_credentials(&self) -> Result<bool> {
        match self.balances().await {
            Ok(_) => Ok(true),
            Err(Error::VenueRejected { status, .. }) if status == 401 || status == 403 => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Place a live MARKET order and return the resulting fill.
    ///
    /// **The real order path — built and unit-tested, but deliberately OPT-IN:
    /// [`Broker::submit`] (the engine's dispatch path) never calls this.** So
    /// arming the gates alone still cannot trade — wiring `submit` to `place_order`
    /// is an explicit, separate step (and needs an async dispatch path, since
    /// `submit` is sync). This keeps the "no engine code path places a real order"
    /// invariant while the signing/request/fill-parse logic exists and is proven.
    ///
    /// Signs and POSTs the market order to `/orders`, then reads the executed
    /// size / value / fees back as a [`Fill`]. A 429 is retryable
    /// (`VenueRateLimited`); any other non-2xx is `VenueRejected`; a response
    /// reporting zero filled is surfaced as an error, never a phantom zero fill.
    pub async fn place_order(&self, order: &Order, ts: DateTime<Utc>) -> Result<Fill> {
        let creds = self
            .credentials
            .as_ref()
            .ok_or_else(|| Error::Other(anyhow::anyhow!("LIVE.NO_CREDENTIALS")))?;

        let path = "/orders";
        let body = Self::order_body(order);
        let tsig = Utc::now().timestamp().to_string();
        let sign = Self::sign(creds.secret.expose(), &tsig, "POST", path, &body)?;

        let resp = self
            .http
            .post(format!("{}{}", self.base, path))
            .header("CB-ACCESS-KEY", creds.key.expose())
            .header("CB-ACCESS-SIGN", sign)
            .header("CB-ACCESS-TIMESTAMP", tsig)
            .header("CB-ACCESS-PASSPHRASE", creds.passphrase.expose())
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| Error::VenueUnavailable(e.to_string()))?;

        match resp.status().as_u16() {
            200..=299 => {}
            429 => return Err(Error::VenueRateLimited),
            other => {
                return Err(Error::VenueRejected {
                    status: other,
                    body: resp.text().await.unwrap_or_default(),
                });
            }
        }

        let v: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| Error::VenueUnavailable(e.to_string()))?;
        Self::fill_from_order(order, ts, &v)
    }

    /// Parse a *settled* Coinbase order response into a [`Fill`]: qty =
    /// `filled_size`, price = `executed_value` / `filled_size`, fee = `fill_fees`.
    ///
    /// **Requires a settled response.** Coinbase Exchange fills a market order
    /// ASYNCHRONOUSLY — the `POST /orders` response is commonly `status: "pending"`
    /// with `filled_size: "0"`, and the executed values land afterward. So before
    /// `submit` is ever wired to `place_order`, `place_order` must poll
    /// `GET /orders/{id}` until `settled: true` and parse THAT — otherwise an
    /// accepted, filling order reads back here as `LIVE.NOT_FILLED`. Parsing the
    /// immediate response is only correct against a mock/settled body today.
    ///
    /// Both `filled_size` AND `executed_value` must be positive: a zero on either
    /// axis is a rejected / not-yet-executed / malformed response, surfaced as an
    /// error — never a phantom fill (`filled` 0 would claim a trade that did not
    /// happen; `value` 0 would record a fill at price 0, corrupting P&L). A
    /// missing or unparseable field is likewise an error rather than a
    /// defaulted zero: silently treating a malformed `executed_value` as 0
    /// would otherwise produce that same phantom zero-price fill by a
    /// different route (a non-zero `filled_size` alongside a defaulted-0
    /// value).
    fn fill_from_order(order: &Order, ts: DateTime<Utc>, v: &serde_json::Value) -> Result<Fill> {
        let field = |k: &str| -> Result<Decimal> {
            v.get(k)
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| {
                    Error::Other(anyhow::anyhow!(
                        "LIVE.MALFORMED_FILL: missing or unparseable {k}: {v}"
                    ))
                })
        };
        let filled = field("filled_size")?;
        let value = field("executed_value")?;
        let fee = field("fill_fees")?;
        if filled <= Decimal::ZERO || value <= Decimal::ZERO {
            return Err(Error::Other(anyhow::anyhow!(
                "LIVE.NOT_FILLED: order response reports no executed fill \
                 (filled_size={filled}, executed_value={value}) — pending/rejected or \
                 needs settlement polling: {v}"
            )));
        }
        Ok(Fill {
            ts,
            symbol: order.symbol.clone(),
            side: order.side,
            qty: crate::core::Quantity(filled),
            // CHECKED: `Decimal`'s Div panics on overflow, and both operands
            // are venue-supplied. A dust `filled_size` against a large
            // `executed_value` overflows and would unwind the order task with
            // an order of unknown state in flight — the worst moment to panic.
            price: Price(value.checked_div(filled).ok_or_else(|| {
                crate::core::Error::VenueUnavailable(format!(
                    "coinbase: fill price {value}/{filled} is not representable"
                ))
            })?),
            fee: Price(fee),
        })
    }
}

impl Default for CoinbaseBroker {
    fn default() -> Self {
        Self::new()
    }
}

impl Broker for CoinbaseBroker {
    /// Submit — or, unless every gate passes, record what WOULD have been sent.
    ///
    /// The gate check happens before the request is even built, so a disarmed
    /// broker cannot reach the network by any path through this function.
    fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill> {
        if let Err(code) = self.gates.check() {
            self.simulated.push(order.clone());
            tracing::info!(
                %code,
                symbol = order.symbol.as_str(),
                side = ?order.side,
                qty = %order.qty,
                "DRY RUN — order not sent"
            );
            // A synthetic fill at the reference, so the rest of the engine
            // behaves identically to a live session.
            return Ok(Fill {
                ts,
                symbol: order.symbol.clone(),
                side: order.side,
                qty: order.qty,
                price: reference,
                fee: Price(Decimal::ZERO),
            });
        }

        // Armed. Reaching here requires all four gates deliberately flipped —
        // and STILL the engine's dispatch path does not place a real order. The
        // live order logic exists as the opt-in async `place_order`, deliberately
        // NOT invoked here: wiring `submit` to it (and making dispatch async) is a
        // separate, explicit step, so arming the gates alone cannot trade.
        Err(Error::Other(anyhow::anyhow!(
            "LIVE.NOT_WIRED: armed, but submit does not auto-place orders — the live \
             path is the opt-in place_order (built + tested); wiring it is deliberate. \
             Body would be: {}",
            Self::order_body(order)
        )))
    }
}

/// The venue this broker serves.
pub const VENUE: Venue = Venue::Coinbase;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Quantity, Symbol};
    use crate::engine::SimulatedBroker;
    use chrono::TimeZone;
    use rust_decimal_macros::dec;

    fn order() -> Order {
        Order {
            venue: Venue::Coinbase,
            symbol: Symbol::new("BTC-USD").unwrap(),
            side: Side::Buy,
            qty: Quantity(dec!(0.01)),
        }
    }

    fn ts() -> DateTime<Utc> {
        Utc.timestamp_opt(1_704_117_600, 0).unwrap()
    }

    fn creds() -> Credentials {
        Credentials {
            // "test-secret" base64-encoded.
            key: Secret::new("test-key"),
            secret: Secret::new("dGVzdC1zZWNyZXQ="),
            passphrase: Secret::new("test-pass"),
        }
    }

    // -- arming ------------------------------------------------------------

    /// A freshly built broker cannot trade. Every gate must be flipped
    /// deliberately.
    #[test]
    fn a_new_broker_is_disarmed() {
        let g = ArmingGates::default();
        assert!(!g.is_armed());
        assert_eq!(g.check(), Err("LIVE.KILL_SWITCH_ENGAGED"));
    }

    /// Each gate blocks independently, and reports WHICH one.
    #[test]
    fn every_gate_blocks_on_its_own() {
        let armed = ArmingGates {
            kill_switch: false,
            live_enabled: true,
            dry_run: false,
            credentials_tested: true,
        };
        assert!(armed.is_armed(), "the fully-armed case must pass");

        type Break = fn(&mut ArmingGates);
        let cases: [(Break, &str); 4] = [
            (|g| g.kill_switch = true, "LIVE.KILL_SWITCH_ENGAGED"),
            (|g| g.live_enabled = false, "LIVE.NOT_ENABLED"),
            (|g| g.dry_run = true, "LIVE.DRY_RUN"),
            (|g| g.credentials_tested = false, "LIVE.NO_CREDENTIALS"),
        ];
        for (break_it, expected) in cases {
            let mut g = armed.clone();
            break_it(&mut g);
            assert_eq!(g.check(), Err(expected), "gate did not block");
        }
    }

    /// **A disarmed broker cannot reach the network by any path.**
    ///
    /// The base URL points at a closed port: if `submit` attempted a request it
    /// would error. It returns a synthetic fill instead, proving the gate
    /// short-circuits before the HTTP call is even built.
    #[test]
    fn dry_run_never_contacts_the_venue() {
        let mut broker = CoinbaseBroker::new()
            .with_base("http://127.0.0.1:1")
            .with_credentials(creds());

        let fill = broker
            .submit(&order(), Price(dec!(42000)), ts())
            .expect("dry run must succeed without a venue");

        assert_eq!(fill.price, Price(dec!(42000)));
        assert_eq!(fill.qty, Quantity(dec!(0.01)));
        assert_eq!(
            broker.simulated.len(),
            1,
            "the order was recorded, not sent"
        );
    }

    #[test]
    fn dry_run_fills_match_the_simulated_broker() {
        let mut live = CoinbaseBroker::new();
        let mut sim = SimulatedBroker::new(crate::engine::FillConfig {
            fee_bps: 0,
            slippage_bps: 0,
        });

        let a = live.submit(&order(), Price(dec!(42000)), ts()).unwrap();
        let b = sim.submit(&order(), Price(dec!(42000)), ts()).unwrap();
        assert_eq!(a.price, b.price);
        assert_eq!(a.qty, b.qty);
        assert_eq!(a.side, b.side);
    }

    /// Even fully armed, the ENGINE dispatch path (`submit`) still does not place
    /// a real order — the live logic (`place_order`) is opt-in and never invoked
    /// here, so arming the gates alone cannot trade. This preserves the "no engine
    /// code path auto-places a real order" invariant even now that the order logic
    /// exists.
    #[test]
    fn an_armed_broker_submit_still_does_not_auto_place_a_real_order() {
        let mut broker = CoinbaseBroker::new().with_credentials(creds());
        broker.gates = ArmingGates {
            kill_switch: false,
            live_enabled: true,
            dry_run: false,
            credentials_tested: true,
        };
        let err = broker
            .submit(&order(), Price(dec!(42000)), ts())
            .expect_err("must not send");
        assert!(err.to_string().contains("LIVE.NOT_WIRED"));
    }

    // -- signing -----------------------------------------------------------

    /// The secret is base64 and must be DECODED before use as the HMAC key.
    /// Signing with the literal string yields a plausible signature the venue
    /// rejects — a confusing hour to lose.
    #[test]
    fn signing_decodes_the_base64_secret() {
        let sig =
            CoinbaseBroker::sign("dGVzdC1zZWNyZXQ=", "1704117600", "GET", "/accounts", "").unwrap();
        assert!(!sig.is_empty());
        // Deterministic for a fixed input.
        let again =
            CoinbaseBroker::sign("dGVzdC1zZWNyZXQ=", "1704117600", "GET", "/accounts", "").unwrap();
        assert_eq!(sig, again);
    }

    #[test]
    fn a_non_base64_secret_is_a_clear_error() {
        let err = CoinbaseBroker::sign("not!valid!base64", "1", "GET", "/x", "")
            .expect_err("must reject");
        assert!(err.to_string().contains("base64"));
    }

    /// Every component of the prehash must affect the signature, or a replay
    /// across methods or paths would verify.
    #[test]
    fn each_signed_component_changes_the_signature() {
        let base =
            CoinbaseBroker::sign("dGVzdC1zZWNyZXQ=", "1704117600", "GET", "/accounts", "").unwrap();

        for (ts, method, path, body) in [
            ("1704117601", "GET", "/accounts", ""),
            ("1704117600", "POST", "/accounts", ""),
            ("1704117600", "GET", "/orders", ""),
            ("1704117600", "GET", "/accounts", "{}"),
        ] {
            let other = CoinbaseBroker::sign("dGVzdC1zZWNyZXQ=", ts, method, path, body).unwrap();
            assert_ne!(base, other, "changing {method} {path} {body} did nothing");
        }
    }

    #[test]
    fn the_order_body_is_well_formed() {
        let body = CoinbaseBroker::order_body(&order());
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["type"], "market");
        assert_eq!(v["side"], "buy");
        assert_eq!(v["product_id"], "BTC-USD");
        assert_eq!(v["size"], "0.01");
    }

    #[test]
    fn a_sell_order_body_says_sell() {
        let mut o = order();
        o.side = Side::Sell;
        let v: serde_json::Value = serde_json::from_str(&CoinbaseBroker::order_body(&o)).unwrap();
        assert_eq!(v["side"], "sell");
    }

    /// Credentials must not leak through Debug.
    #[test]
    fn credentials_do_not_leak_in_debug_output() {
        let printed = format!("{:?}", creds());
        assert!(!printed.contains("test-key"));
        assert!(!printed.contains("dGVzdC1zZWNyZXQ="));
        assert!(!printed.contains("test-pass"));
    }

    /// Reconciliation reads are refused without credentials, rather than
    /// silently returning an empty book that would look like a flat account.
    #[tokio::test]
    async fn reconciliation_without_credentials_is_an_error_not_an_empty_book() {
        let broker = CoinbaseBroker::new();
        assert!(broker.balances().await.is_err());
        assert!(broker.open_orders().await.is_err());
    }

    /// Order-id extraction pulls every string `id` and skips malformed rows,
    /// across pages — the pure part of the paginated `open_orders` walk.
    #[test]
    fn order_ids_collects_string_ids_and_skips_malformed_rows() {
        let page = serde_json::json!([
            { "id": "a1", "status": "open" },
            { "status": "open" },              // no id → skipped
            { "id": 42 },                       // non-string id → skipped
            { "id": "b2" },
        ]);
        let rows = page.as_array().unwrap();
        assert_eq!(CoinbaseBroker::order_ids(rows), vec!["a1", "b2"]);
        // An empty page yields no ids (the pagination loop's stop condition).
        assert!(CoinbaseBroker::order_ids(&[]).is_empty());
    }

    // -- networked reconciliation paths, against an API-doc-shaped mock --------
    //
    // These exercise `balances`, `open_orders`, and `test_credentials` against a
    // wiremock server standing in for api.exchange.coinbase.com, following the
    // same pattern as the ingress Coinbase adapter's tests.
    use wiremock::matchers::{
        header, header_exists, method, path, query_param, query_param_is_missing,
    };
    use wiremock::{Mock, MockBuilder, MockServer, ResponseTemplate};

    /// Every authenticated request carries the four CB-ACCESS-* headers: the key
    /// and passphrase verbatim, and a signature and timestamp that are present
    /// (their exact values are time-dependent, so only presence is asserted).
    fn signed_request(m: MockBuilder) -> MockBuilder {
        m.and(header("CB-ACCESS-KEY", "test-key"))
            .and(header("CB-ACCESS-PASSPHRASE", "test-pass"))
            .and(header_exists("CB-ACCESS-SIGN"))
            .and(header_exists("CB-ACCESS-TIMESTAMP"))
    }

    /// `balances` parses the documented `/accounts` array of
    /// `{"currency","balance",...}` rows into `(currency, Decimal)` pairs, and
    /// signs the request with the four CB-ACCESS-* headers.
    #[tokio::test]
    async fn balances_parses_documented_accounts_and_signs_the_request() {
        let server = MockServer::start().await;
        let body = serde_json::json!([
            { "currency": "BTC", "balance": "1.5", "available": "1.5", "hold": "0" },
            { "currency": "USD", "balance": "1000.00", "available": "1000.00", "hold": "0" },
        ]);
        signed_request(Mock::given(method("GET")).and(path("/accounts")))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let broker = CoinbaseBroker::new()
            .with_base(server.uri())
            .with_credentials(creds());
        let bal = broker.balances().await.unwrap();

        assert_eq!(bal.len(), 2);
        assert!(bal.contains(&("BTC".to_string(), dec!(1.5))));
        assert!(bal.contains(&("USD".to_string(), dec!(1000.00))));
    }

    /// A non-success `/accounts` status is a rejection carrying the venue body,
    /// never a silently-empty balance set (which would look like a flat account).
    #[tokio::test]
    async fn balances_maps_non_success_to_a_rejection_with_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/accounts"))
            .respond_with(ResponseTemplate::new(500).set_body_string("upstream boom"))
            .mount(&server)
            .await;

        let broker = CoinbaseBroker::new()
            .with_base(server.uri())
            .with_credentials(creds());
        match broker.balances().await.unwrap_err() {
            Error::VenueRejected { status, body } => {
                assert_eq!(status, 500);
                assert!(body.contains("boom"), "body carried: {body}");
            }
            other => panic!("expected VenueRejected, got {other:?}"),
        }
    }

    /// `open_orders` parses a documented `/orders` page of `{"id","status",...}`
    /// rows into the resting order ids.
    #[tokio::test]
    async fn open_orders_parses_a_single_page() {
        let server = MockServer::start().await;
        let body = serde_json::json!([
            { "id": "o1", "status": "open" },
            { "id": "o2", "status": "open" },
        ]);
        signed_request(Mock::given(method("GET")).and(path("/orders")))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let broker = CoinbaseBroker::new()
            .with_base(server.uri())
            .with_credentials(creds());
        assert_eq!(broker.open_orders().await.unwrap(), vec!["o1", "o2"]);
    }

    /// **The cursor walk.** `/orders` cursor-paginates: the first page returns a
    /// `cb-after` response header pointing at the next page, and the follow-up
    /// request must carry that cursor as `after=`. Reading only page one would
    /// hide every resting order beyond it — so BOTH pages' ids must be collected.
    #[tokio::test]
    async fn open_orders_follows_the_cb_after_cursor_across_pages() {
        let server = MockServer::start().await;

        // Page 1: no `after` query param, hands back a cb-after cursor.
        signed_request(
            Mock::given(method("GET"))
                .and(path("/orders"))
                .and(query_param("status", "open"))
                .and(query_param_is_missing("after")),
        )
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("cb-after", "cursor123")
                .set_body_json(serde_json::json!([{ "id": "page1", "status": "open" }])),
        )
        .mount(&server)
        .await;

        // Page 2: carries `after=cursor123`, and returns NO cb-after → walk ends.
        signed_request(
            Mock::given(method("GET"))
                .and(path("/orders"))
                .and(query_param("after", "cursor123")),
        )
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!([{ "id": "page2", "status": "open" }])),
        )
        .mount(&server)
        .await;

        let broker = CoinbaseBroker::new()
            .with_base(server.uri())
            .with_credentials(creds());
        assert_eq!(
            broker.open_orders().await.unwrap(),
            vec!["page1", "page2"],
            "both pages' ids must be collected across the cursor"
        );
    }

    /// **The critical invariant.** A 401/403 on `/orders` must be an ERROR, never
    /// an empty book — an empty book would tell reconciliation nothing is resting.
    #[tokio::test]
    async fn open_orders_on_auth_failure_errors_rather_than_returning_empty() {
        for status in [401u16, 403] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/orders"))
                .respond_with(
                    ResponseTemplate::new(status).set_body_string("{\"message\":\"Unauthorized\"}"),
                )
                .mount(&server)
                .await;

            let broker = CoinbaseBroker::new()
                .with_base(server.uri())
                .with_credentials(creds());
            match broker.open_orders().await {
                Err(Error::VenueRejected { status: s, .. }) => assert_eq!(s, status),
                other => panic!("a {status} must be an error, got {other:?}"),
            }
        }
    }

    /// A 429 on a reconciliation read is retryable — `VenueRateLimited`, not the
    /// non-retryable `VenueRejected` — so backoff logic engages instead of a hard
    /// abort. Covers both `balances` and the paginated `open_orders`, and
    /// `test_credentials` (which probes via `balances`) propagates it as an error
    /// rather than mis-reading a rate limit as an auth failure.
    #[tokio::test]
    async fn a_429_on_a_read_is_retryable_not_a_hard_rejection() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/accounts"))
            .respond_with(ResponseTemplate::new(429).set_body_string("rate limited"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/orders"))
            .respond_with(ResponseTemplate::new(429).set_body_string("rate limited"))
            .mount(&server)
            .await;

        let broker = CoinbaseBroker::new()
            .with_base(server.uri())
            .with_credentials(creds());

        assert!(matches!(
            broker.balances().await,
            Err(Error::VenueRateLimited)
        ));
        assert!(matches!(
            broker.open_orders().await,
            Err(Error::VenueRateLimited)
        ));
        // A rate-limited probe must not read as "bad credentials" (Ok(false)).
        assert!(matches!(
            broker.test_credentials().await,
            Err(Error::VenueRateLimited)
        ));
    }

    /// `test_credentials` maps a working `/accounts` read to `Ok(true)`.
    #[tokio::test]
    async fn test_credentials_true_on_success() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/accounts"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .mount(&server)
            .await;

        let broker = CoinbaseBroker::new()
            .with_base(server.uri())
            .with_credentials(creds());
        assert!(broker.test_credentials().await.unwrap());
    }

    /// `test_credentials` maps 401/403 to `Ok(false)` — a wrong key is a clean
    /// negative, not a hard error, so arming can report it plainly.
    #[tokio::test]
    async fn test_credentials_false_on_401_or_403() {
        for status in [401u16, 403] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/accounts"))
                .respond_with(ResponseTemplate::new(status).set_body_string("nope"))
                .mount(&server)
                .await;

            let broker = CoinbaseBroker::new()
                .with_base(server.uri())
                .with_credentials(creds());
            assert!(
                !broker.test_credentials().await.unwrap(),
                "a {status} means bad credentials, not a crash"
            );
        }
    }

    /// A non-auth failure (e.g. 500) surfaces from `test_credentials` as an error,
    /// distinct from the `Ok(false)` a bad key produces.
    #[tokio::test]
    async fn test_credentials_propagates_non_auth_errors() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/accounts"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let broker = CoinbaseBroker::new()
            .with_base(server.uri())
            .with_credentials(creds());
        assert!(broker.test_credentials().await.is_err());
    }

    /// `place_order` signs a POST /orders and parses the executed market order
    /// into a Fill: qty = filled_size, price = executed_value / filled_size, fee =
    /// fill_fees. (This is the opt-in live path — never reached via `submit`.)
    #[tokio::test]
    async fn place_order_signs_and_parses_the_executed_fill() {
        let server = MockServer::start().await;
        // Buy 0.01 BTC filled for 420.00 with 2.52 fee → avg 42000.
        let body = serde_json::json!({
            "id": "o1", "status": "done", "settled": true,
            "filled_size": "0.01", "executed_value": "420.00", "fill_fees": "2.52",
        });
        signed_request(Mock::given(method("POST")).and(path("/orders")))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let broker = CoinbaseBroker::new()
            .with_base(server.uri())
            .with_credentials(creds());
        let fill = broker.place_order(&order(), ts()).await.unwrap();

        assert_eq!(fill.qty, Quantity(dec!(0.01)));
        assert_eq!(fill.price, Price(dec!(42000)));
        assert_eq!(fill.fee, Price(dec!(2.52)));
        assert_eq!(fill.side, Side::Buy);
    }

    /// A response reporting zero filled is an error, not a phantom zero fill that
    /// would tell the engine a trade happened when none did.
    #[tokio::test]
    async fn place_order_zero_filled_is_an_error_not_a_phantom_fill() {
        let server = MockServer::start().await;
        let body = serde_json::json!({
            "id": "o2", "status": "rejected",
            "filled_size": "0", "executed_value": "0", "fill_fees": "0",
        });
        Mock::given(method("POST"))
            .and(path("/orders"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let broker = CoinbaseBroker::new()
            .with_base(server.uri())
            .with_credentials(creds());
        let err = broker.place_order(&order(), ts()).await.unwrap_err();
        assert!(err.to_string().contains("LIVE.NOT_FILLED"), "got {err}");
    }

    /// A filled_size > 0 but an explicit zero executed_value must be an error,
    /// NOT a fill recorded at price 0 (which would corrupt P&L). The zero-guard
    /// covers the value axis, not just the size axis.
    #[tokio::test]
    async fn place_order_zero_value_is_not_a_price_zero_fill() {
        let server = MockServer::start().await;
        // filled_size present and positive, executed_value present but zero.
        let body = serde_json::json!({
            "id": "o3", "status": "done",
            "filled_size": "0.01", "executed_value": "0", "fill_fees": "0",
        });
        Mock::given(method("POST"))
            .and(path("/orders"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let broker = CoinbaseBroker::new()
            .with_base(server.uri())
            .with_credentials(creds());
        let err = broker.place_order(&order(), ts()).await.unwrap_err();
        assert!(err.to_string().contains("LIVE.NOT_FILLED"), "got {err}");
    }

    /// A non-zero `filled_size` with a missing/unparseable `executed_value` must
    /// error, not silently default to a phantom zero price — a real quantity
    /// filled at price 0 would corrupt the position's average cost and equity.
    /// Distinct from the explicit-zero case above: a missing/malformed field is
    /// a wire-format problem (`LIVE.MALFORMED_FILL`), not a legitimate
    /// not-yet-filled state (`LIVE.NOT_FILLED`).
    #[tokio::test]
    async fn place_order_malformed_executed_value_is_an_error_not_a_zero_price() {
        let server = MockServer::start().await;
        let body = serde_json::json!({
            "id": "o3", "status": "done", "settled": true,
            "filled_size": "0.01", "executed_value": null, "fill_fees": "2.52",
        });
        Mock::given(method("POST"))
            .and(path("/orders"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let broker = CoinbaseBroker::new()
            .with_base(server.uri())
            .with_credentials(creds());
        let err = broker.place_order(&order(), ts()).await.unwrap_err();
        assert!(err.to_string().contains("LIVE.MALFORMED_FILL"), "got {err}");
    }

    /// A 429 on an order is retryable (matching the read paths), not a hard reject.
    #[tokio::test]
    async fn place_order_429_is_retryable() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/orders"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;

        let broker = CoinbaseBroker::new()
            .with_base(server.uri())
            .with_credentials(creds());
        assert!(matches!(
            broker.place_order(&order(), ts()).await,
            Err(Error::VenueRateLimited)
        ));
    }
}
