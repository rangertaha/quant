//! Kalshi live order book: maintain and normalize the yes/no book.
//!
//! Kalshi quotes a binary contract as two sides in **cents** (1..99):
//! - a **`yes`** resting order at `c`¢ is a bid to buy YES at probability
//!   `c/100`;
//! - a **`no`** resting order at `c`¢ is a bid to buy NO at `c/100` — which is
//!   the same as an **offer to sell YES at `(100−c)/100`**.
//!
//! So the natural, venue-neutral view is a single YES book in probability space:
//! `yes` levels become **bids**, `no` levels become **asks** at `1 − price`.
//! [`KalshiBook`] maintains the raw cents book from a snapshot + deltas and
//! produces a normalized [`BookSnapshot`]/[`Quote`]. That normalization is the
//! whole point of a book-first adapter, and it is fully unit-tested here; the
//! websocket loop is also covered, against an in-process server via the
//! [`stream_book_at`] URL seam (as with the other `_ws` adapters).
//!
//! Wire format (Kalshi trade-api v2 websocket):
//! - `orderbook_snapshot` → `msg.{market_ticker, yes:[[cents,size]], no:[[…]]}`
//! - `orderbook_delta`     → `msg.{market_ticker, price, delta, side}`
//!
//! **Auth (wired):** Kalshi's websocket requires authentication; `stream_book`
//! sends the signed headers (`KalshiCreds::headers`, from
//! [`kalshi_auth::KalshiCreds::from_env`]) on the upgrade. The signing is
//! verified by a sign→verify round-trip. See docs/planning/prediction-markets.md.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use rust_decimal::Decimal;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

use super::kalshi_auth::KalshiCreds;
use crate::core::{BookSnapshot, Error, Level, MarketData, Price, Quantity, Quote, Result, Symbol};

/// Default production websocket endpoint. Overridable with `KALSHI_WS_URL` (the
/// host has changed across Kalshi API generations — an operator can point it at
/// the current one without a rebuild).
const WS_URL: &str = "wss://api.elections.kalshi.com/trade-api/ws/v2";

/// A maintained Kalshi order book for one market, in raw cents.
///
/// `yes`/`no` map a price in cents (1..99) to the total resting size there. The
/// book is folded from an `orderbook_snapshot` then `orderbook_delta`s.
#[derive(Debug, Clone)]
pub struct KalshiBook {
    symbol: Symbol,
    yes: BTreeMap<u8, Decimal>,
    no: BTreeMap<u8, Decimal>,
    ts: DateTime<Utc>,
    /// The `seq` a delta must carry to be trusted. Kalshi is exempt from the
    /// crossed-book resync every other venue uses (a cross here is a real arb
    /// state, not a desync — see `stream_book_at`), so a dropped delta would
    /// otherwise have NO detection at all: it just silently and permanently
    /// mis-sizes a level with no error, no log, no resync. `None` means no
    /// baseline has been established yet (before the first snapshot/delta).
    expected_seq: Option<u64>,
    /// Set once a `seq` gap is observed; only a fresh snapshot (`reset_seq`)
    /// clears it. Checked by the stream loop after every applied message.
    desynced: bool,
}

/// Which side a Kalshi level/delta is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KalshiSide {
    Yes,
    No,
}

fn cents_to_prob(cents: u8) -> Price {
    // 60¢ -> 0.60. Cents are 1..99, so this is always a valid probability.
    Price(Decimal::new(cents as i64, 2))
}

impl KalshiBook {
    pub fn new(symbol: Symbol) -> Self {
        KalshiBook {
            symbol,
            yes: BTreeMap::new(),
            no: BTreeMap::new(),
            ts: DateTime::<Utc>::MIN_UTC,
            expected_seq: None,
            desynced: false,
        }
    }

    /// Re-establish the sequence baseline from a snapshot's `seq` (the next
    /// delta must carry `seq + 1`), and clear any prior desync — a fresh
    /// snapshot is a full repair regardless of what was lost before it.
    fn reset_seq(&mut self, seq: Option<u64>) {
        self.expected_seq = seq.map(|s| s + 1);
        self.desynced = false;
    }

    /// Check a delta's `seq` against the expected next value. A missing `seq`
    /// (a message shape Kalshi's docs don't actually specify as optional, but
    /// nothing here should panic on a wire-format surprise) cannot be checked
    /// and is passed through; the first `seq` ever seen (no baseline yet)
    /// establishes one rather than being flagged. Any other mismatch — a
    /// dropped message, a duplicate, out-of-order delivery — sets `desynced`
    /// and returns `false`, so the caller does not fold an untrustworthy delta
    /// into the book.
    fn check_delta_seq(&mut self, seq: Option<u64>) -> bool {
        let Some(seq) = seq else { return true };
        match self.expected_seq {
            Some(expected) if seq == expected => {
                self.expected_seq = Some(seq + 1);
                true
            }
            Some(_) => {
                self.desynced = true;
                false
            }
            None => {
                self.expected_seq = Some(seq + 1);
                true
            }
        }
    }

    /// Whether a `seq` gap has been observed since the last snapshot. The
    /// stream loop treats this the same as a crossed book on other venues: an
    /// error that sends the resilient driver back for a fresh snapshot, since
    /// folding further deltas onto a desynced book only compounds the error.
    pub fn is_desynced(&self) -> bool {
        self.desynced
    }

    /// Replace the book from a snapshot's `(cents, size)` levels.
    pub fn apply_snapshot(
        &mut self,
        yes: &[(u8, Decimal)],
        no: &[(u8, Decimal)],
        ts: DateTime<Utc>,
    ) {
        // Keep only valid cents (1..=99) with positive size. A cent outside the
        // range would later underflow `snapshot()`'s `100 - c` (u8) into a panic
        // or a nonsense probability, so it is rejected here at the boundary.
        let valid = |(c, s): &(u8, Decimal)| (1..=99).contains(c) && *s > Decimal::ZERO;
        self.yes = yes.iter().copied().filter(valid).collect();
        self.no = no.iter().copied().filter(valid).collect();
        self.ts = ts;
    }

    fn apply_delta(&mut self, side: KalshiSide, cents: u8, delta: Decimal, ts: DateTime<Utc>) {
        let book = match side {
            KalshiSide::Yes => &mut self.yes,
            KalshiSide::No => &mut self.no,
        };
        let entry = book.entry(cents).or_insert(Decimal::ZERO);
        *entry += delta;
        // A level that reaches zero (or below, defensively) leaves the book.
        if *entry <= Decimal::ZERO {
            book.remove(&cents);
        }
        self.ts = ts;
    }

    /// The normalized YES book: `yes` levels as bids, `no` levels as asks at
    /// `1 − price`, each side best-first.
    pub fn snapshot(&self) -> BookSnapshot {
        // Bids: highest yes cents first.
        let bids: Vec<Level> = self
            .yes
            .iter()
            .rev()
            .map(|(&c, &sz)| Level {
                price: cents_to_prob(c),
                size: Quantity(sz),
            })
            .collect();
        // Asks: a no at c¢ is an ask at (100−c)¢. Highest no cents = lowest ask
        // = best ask, so iterate no high-to-low to get asks ascending.
        let asks: Vec<Level> = self
            .no
            .iter()
            .rev()
            .map(|(&c, &sz)| Level {
                price: cents_to_prob(100 - c),
                size: Quantity(sz),
            })
            .collect();
        BookSnapshot {
            ts: self.ts,
            symbol: self.symbol.clone(),
            bids,
            asks,
        }
    }

    /// Top of book as an L1 [`Quote`], or `None` if either side is empty.
    pub fn quote(&self) -> Option<Quote> {
        self.snapshot().to_quote()
    }
}

/// Classify a failed WS upgrade: a rejected signed handshake (401/403 — a
/// revoked/expired/mistyped key) is a named, non-retryable `VENUE.AUTH_FAILED`,
/// distinct from every other failure (DNS, TCP, TLS, a non-auth HTTP status),
/// which stays the retryable `VenueUnavailable` a transient network blip is.
/// Before this, EVERY handshake failure folded into `VenueUnavailable` — the
/// resilient driver would retry a bad key forever with no named error, the
/// exact silent-forever-reconnect the Massive feed was already fixed for.
fn connect_error(e: tokio_tungstenite::tungstenite::Error) -> Error {
    if let tokio_tungstenite::tungstenite::Error::Http(resp) = &e {
        let status = resp.status();
        if status == 401 || status == 403 {
            return Error::Other(anyhow::anyhow!(
                "VENUE.AUTH_FAILED: Kalshi rejected the signed handshake ({status})"
            ));
        }
    }
    Error::VenueUnavailable(format!("kalshi connect: {e}"))
}

/// Stream one Kalshi market's live order book over `tx`.
///
/// Connects with the signed auth headers (`creds`), subscribes the
/// `orderbook_delta` channel, folds each update into a [`KalshiBook`], and emits
/// the normalized [`BookSnapshot`] (as [`MarketData::Book`]) after every applied
/// change. Signing, normalization, AND this socket loop are all covered — the
/// loop against an in-process server via the [`stream_book_at`] seam.
pub async fn stream_book(
    symbol: &Symbol,
    creds: &KalshiCreds,
    tx: mpsc::Sender<MarketData>,
) -> Result<()> {
    let url = std::env::var("KALSHI_WS_URL").unwrap_or_else(|_| WS_URL.to_string());
    stream_book_at(&url, symbol, creds, tx).await
}

/// The body of [`stream_book`] with the endpoint injected, so a test can point it
/// at an in-process server. Production callers go through `stream_book`, which
/// supplies the venue URL (overridable by `KALSHI_WS_URL`).
async fn stream_book_at(
    url: &str,
    symbol: &Symbol,
    creds: &KalshiCreds,
    tx: mpsc::Sender<MarketData>,
) -> Result<()> {
    let ts = Utc::now().timestamp_millis();

    let mut request = url
        .into_client_request()
        .map_err(|e| Error::VenueUnavailable(format!("kalshi ws request: {e}")))?;
    // Sign the path the handshake ACTUALLY uses, derived from the (possibly
    // `KALSHI_WS_URL`-overridden) URL — signing a hardcoded path would produce a
    // signature over the wrong path and a rejected upgrade if the override's path
    // differs. For the default endpoint this is `/trade-api/ws/v2`, unchanged.
    let signed_path = request.uri().path().to_string();
    {
        let headers = request.headers_mut();
        for (name, value) in creds.headers(ts, "GET", &signed_path)? {
            let value = HeaderValue::from_str(&value)
                .map_err(|e| Error::Other(anyhow::anyhow!("kalshi auth header: {e}")))?;
            headers.insert(name, value);
        }
    }

    let (mut ws, _) = tokio_tungstenite::connect_async(request)
        .await
        .map_err(connect_error)?;

    let subscribe = serde_json::json!({
        "id": 1,
        "cmd": "subscribe",
        "params": { "channels": ["orderbook_delta"], "market_tickers": [symbol.as_str()] },
    });
    ws.send(Message::Text(subscribe.to_string().into()))
        .await
        .map_err(|e| Error::VenueUnavailable(format!("kalshi subscribe: {e}")))?;

    let mut book = KalshiBook::new(symbol.clone());
    let mut ready = false;
    while let Some(msg) = ws.next().await {
        let msg = msg.map_err(|e| Error::VenueUnavailable(format!("kalshi stream: {e}")))?;
        let Message::Text(text) = msg else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let applied = apply_message(&mut book, &v, Utc::now());
        // A dropped/out-of-order delta desyncs the book with no crossed-book
        // backstop to catch it (see the comment below on why Kalshi is exempt
        // from that resync) — the seq check is the only detection this venue
        // has. Error out so the resilient driver reconnects for a fresh
        // snapshot, exactly as a crossed book does on the other venues.
        if book.is_desynced() {
            return Err(Error::VenueUnavailable(format!(
                "kalshi {} book seq gap — resyncing",
                symbol.as_str()
            )));
        }
        if applied {
            let snap = book.snapshot();
            // Unlike a crypto venue, a crossed Kalshi book is NOT a desync to
            // resync away: YES and NO are independent bid books and an ask is a
            // NO bid mapped to `1 − price`, so best YES bid + best NO bid > 100¢
            // yields a crossed derived book — a real, transient cross-market arb
            // state. Log it for visibility but emit it rather than dropping or
            // reconnecting (which would only re-derive the same cross).
            if snap.is_crossed() {
                tracing::debug!(
                    symbol = symbol.as_str(),
                    "kalshi derived book crossed (yes+no bids > 100c) — a real arb state, emitting"
                );
            }
            // Suppress the half-built book during warmup, but once a complete book
            // has been seen, emit EVERY applied change — including one that empties
            // a side — so a consumer never keeps a stale top for a removed level.
            ready |= snap.to_quote().is_some();
            if ready && tx.send(MarketData::Book(snap)).await.is_err() {
                break; // consumer gone
            }
        }
    }
    Ok(())
}

/// Parse an `orderbook_snapshot`/`orderbook_delta` message into the book,
/// returning `true` if it applied (matched the type and this market). Unknown
/// or malformed messages are ignored.
pub fn apply_message(book: &mut KalshiBook, v: &serde_json::Value, ts: DateTime<Utc>) -> bool {
    let Some(kind) = v.get("type").and_then(|t| t.as_str()) else {
        return false;
    };
    let Some(msg) = v.get("msg") else {
        return false;
    };

    // Only fold messages for THIS book's market. A multiplexed connection or a
    // replay of mixed markets must not corrupt the book with another market's
    // levels — the field is required, so a message without it is ignored.
    if msg.get("market_ticker").and_then(|t| t.as_str()) != Some(book.symbol.as_str()) {
        return false;
    }

    match kind {
        "orderbook_snapshot" => {
            let yes = parse_levels(msg.get("yes"));
            let no = parse_levels(msg.get("no"));
            book.apply_snapshot(&yes, &no, ts);
            // `seq` is a top-level field (alongside `type`/`msg`), not inside `msg`.
            book.reset_seq(v.get("seq").and_then(|s| s.as_u64()));
            true
        }
        "orderbook_delta" => {
            let (Some(cents), Some(delta), Some(side)) = (
                msg.get("price").and_then(|p| p.as_u64()),
                msg.get("delta").and_then(|d| d.as_i64()),
                msg.get("side").and_then(|s| s.as_str()),
            ) else {
                return false;
            };
            let side = match side {
                "yes" => KalshiSide::Yes,
                "no" => KalshiSide::No,
                _ => return false,
            };
            if !(1..=99).contains(&cents) {
                return false;
            }
            if !book.check_delta_seq(v.get("seq").and_then(|s| s.as_u64())) {
                // A gap: the book is now flagged desynced (see `is_desynced`)
                // and this delta is deliberately NOT folded in — applying it
                // on top of an already-missed update would only compound the
                // corruption a resync is about to fix.
                return false;
            }
            book.apply_delta(side, cents as u8, Decimal::from(delta), ts);
            true
        }
        _ => false,
    }
}

/// Parse a `[[cents, size], …]` array into `(u8, Decimal)` levels, dropping any
/// malformed entry.
fn parse_levels(v: Option<&serde_json::Value>) -> Vec<(u8, Decimal)> {
    let Some(arr) = v.and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|lvl| {
            let pair = lvl.as_array()?;
            let cents = pair.first()?.as_u64()?;
            let size = pair.get(1)?.as_i64()?;
            if !(1..=99).contains(&cents) {
                return None;
            }
            Some((cents as u8, Decimal::from(size)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn ticker() -> Symbol {
        Symbol::new("INXD-23DEC29-B5000").unwrap()
    }
    fn ts() -> DateTime<Utc> {
        Utc.timestamp_opt(1_704_117_600, 0).unwrap()
    }
    use chrono::TimeZone;

    #[test]
    fn yes_becomes_bids_and_no_becomes_asks_at_one_minus_price() {
        let mut b = KalshiBook::new(ticker());
        // yes buyers at 60¢ (100) and 59¢ (50); no buyers at 30¢ (80) and 25¢ (40).
        b.apply_snapshot(
            &[(60, dec!(100)), (59, dec!(50))],
            &[(30, dec!(80)), (25, dec!(40))],
            ts(),
        );
        let s = b.snapshot();
        // Bids best-first: 0.60 then 0.59.
        assert_eq!(s.bids[0].price, Price(dec!(0.60)));
        assert_eq!(s.bids[0].size, Quantity(dec!(100)));
        assert_eq!(s.bids[1].price, Price(dec!(0.59)));
        // Asks best-first: no 30¢ -> ask 0.70, no 25¢ -> ask 0.75.
        assert_eq!(s.asks[0].price, Price(dec!(0.70)));
        assert_eq!(s.asks[0].size, Quantity(dec!(80)));
        assert_eq!(s.asks[1].price, Price(dec!(0.75)));
    }

    #[test]
    fn top_of_book_quote_is_probability_space() {
        let mut b = KalshiBook::new(ticker());
        b.apply_snapshot(&[(60, dec!(100))], &[(30, dec!(80))], ts());
        let q = b.quote().unwrap();
        assert_eq!(q.bid, Price(dec!(0.60)));
        assert_eq!(q.ask, Price(dec!(0.70)));
        assert_eq!(q.mid(), Price(dec!(0.65)));
        assert_eq!(q.spread(), Price(dec!(0.10)));
        assert!(!q.is_crossed());
    }

    #[test]
    fn a_delta_adds_changes_and_removes_a_level() {
        let mut b = KalshiBook::new(ticker());
        b.apply_snapshot(&[(60, dec!(100))], &[(30, dec!(80))], ts());
        // Add size at a new yes level.
        b.apply_delta(KalshiSide::Yes, 61, dec!(20), ts());
        assert_eq!(b.snapshot().bids[0].price, Price(dec!(0.61)));
        // Reduce the 60¢ level partially.
        b.apply_delta(KalshiSide::Yes, 60, dec!(-30), ts());
        let sixty = b
            .snapshot()
            .bids
            .iter()
            .find(|l| l.price == Price(dec!(0.60)))
            .cloned();
        assert_eq!(sixty.unwrap().size, Quantity(dec!(70)));
        // Remove it entirely (delta drives it to zero).
        b.apply_delta(KalshiSide::Yes, 60, dec!(-70), ts());
        assert!(b
            .snapshot()
            .bids
            .iter()
            .all(|l| l.price != Price(dec!(0.60))));
    }

    #[test]
    fn parses_a_snapshot_then_a_delta_from_json() {
        let mut b = KalshiBook::new(ticker());
        let snap: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_snapshot","sid":1,"seq":1,
                "msg":{"market_ticker":"INXD-23DEC29-B5000",
                       "yes":[[60,100],[59,50]],"no":[[30,80]]}}"#,
        )
        .unwrap();
        assert!(apply_message(&mut b, &snap, ts()));
        assert_eq!(b.quote().unwrap().bid, Price(dec!(0.60)));

        let delta: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_delta","sid":1,"seq":2,
                "msg":{"market_ticker":"INXD-23DEC29-B5000","price":61,"delta":25,"side":"yes"}}"#,
        )
        .unwrap();
        assert!(apply_message(&mut b, &delta, ts()));
        assert_eq!(b.quote().unwrap().bid, Price(dec!(0.61)), "new best bid");
    }

    /// Regression test: unlike every other venue here, Kalshi is deliberately
    /// exempt from crossed-book resync (a cross is a real arb state, not a
    /// desync) — so a dropped `orderbook_delta` had NO detection at all before
    /// this fix: it just silently and permanently mis-sized a level. A `seq`
    /// gap must now flag the book desynced and refuse to fold in the gapped
    /// delta.
    #[test]
    fn a_seq_gap_flags_desync_and_the_gapped_delta_is_not_applied() {
        let mut b = KalshiBook::new(ticker());
        let snap: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_snapshot","sid":1,"seq":1,
                "msg":{"market_ticker":"INXD-23DEC29-B5000",
                       "yes":[[60,100]],"no":[[30,80]]}}"#,
        )
        .unwrap();
        assert!(apply_message(&mut b, &snap, ts()));
        assert!(!b.is_desynced());

        // seq jumps from 1 straight to 3 -- message seq=2 was dropped in transit.
        let delta: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_delta","sid":1,"seq":3,
                "msg":{"market_ticker":"INXD-23DEC29-B5000","price":61,"delta":25,"side":"yes"}}"#,
        )
        .unwrap();
        assert!(
            !apply_message(&mut b, &delta, ts()),
            "a gapped delta must not report as applied"
        );
        assert!(b.is_desynced());
        assert_eq!(
            b.quote().unwrap().bid,
            Price(dec!(0.60)),
            "the gapped delta's size must not be folded into the book"
        );
    }

    #[test]
    fn a_fresh_snapshot_clears_a_prior_desync() {
        let mut b = KalshiBook::new(ticker());
        let snap: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_snapshot","sid":1,"seq":1,
                "msg":{"market_ticker":"INXD-23DEC29-B5000","yes":[[60,100]],"no":[[30,80]]}}"#,
        )
        .unwrap();
        assert!(apply_message(&mut b, &snap, ts()));

        let gapped_delta: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_delta","sid":1,"seq":9,
                "msg":{"market_ticker":"INXD-23DEC29-B5000","price":61,"delta":25,"side":"yes"}}"#,
        )
        .unwrap();
        apply_message(&mut b, &gapped_delta, ts());
        assert!(b.is_desynced());

        let resnap: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_snapshot","sid":1,"seq":50,
                "msg":{"market_ticker":"INXD-23DEC29-B5000","yes":[[62,10]],"no":[[30,80]]}}"#,
        )
        .unwrap();
        assert!(apply_message(&mut b, &resnap, ts()));
        assert!(!b.is_desynced(), "a fresh snapshot must repair the desync");

        // The next delta continuing from the NEW snapshot's seq must apply.
        let next_delta: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_delta","sid":1,"seq":51,
                "msg":{"market_ticker":"INXD-23DEC29-B5000","price":63,"delta":5,"side":"yes"}}"#,
        )
        .unwrap();
        assert!(apply_message(&mut b, &next_delta, ts()));
        assert!(!b.is_desynced());
    }

    #[test]
    fn unknown_and_malformed_messages_are_ignored() {
        let mut b = KalshiBook::new(ticker());
        for text in [
            r#"{"type":"subscribed","msg":{}}"#,
            r#"{"type":"orderbook_delta","msg":{"price":60,"delta":1}}"#, // no side
            r#"{"type":"orderbook_delta","msg":{"price":150,"delta":1,"side":"yes"}}"#, // out of range
            r#"{"nonsense":true}"#,
        ] {
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            assert!(!apply_message(&mut b, &v, ts()), "should ignore: {text}");
        }
    }

    #[test]
    fn a_one_sided_book_has_no_quote() {
        let mut b = KalshiBook::new(ticker());
        b.apply_snapshot(&[(60, dec!(100))], &[], ts());
        assert!(b.quote().is_none(), "no asks -> no quote");
    }

    #[test]
    fn apply_snapshot_drops_out_of_range_cents_without_panicking() {
        let mut b = KalshiBook::new(ticker());
        // 200¢ and 0¢ are outside the valid 1..=99 range. On the `no` side they
        // would reach `snapshot()`'s `100 - c` u8 subtraction and panic on
        // underflow; they must be filtered at the boundary instead.
        b.apply_snapshot(
            &[(60, dec!(100)), (200, dec!(10)), (0, dec!(10))],
            &[(30, dec!(80)), (200, dec!(10)), (0, dec!(10))],
            ts(),
        );
        // snapshot() must not panic, and only the valid levels survive.
        let s = b.snapshot();
        assert_eq!(s.bids.len(), 1);
        assert_eq!(s.bids[0].price, Price(dec!(0.60)));
        assert_eq!(s.asks.len(), 1);
        assert_eq!(s.asks[0].price, Price(dec!(0.70)));
    }

    #[test]
    fn a_snapshot_for_a_different_market_is_ignored() {
        let mut b = KalshiBook::new(ticker());
        let snap: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_snapshot","sid":1,"seq":1,
                "msg":{"market_ticker":"OTHER-MARKET-99",
                       "yes":[[60,100]],"no":[[30,80]]}}"#,
        )
        .unwrap();
        assert!(
            !apply_message(&mut b, &snap, ts()),
            "wrong market must not apply"
        );
        let s = b.snapshot();
        assert!(
            s.bids.is_empty() && s.asks.is_empty(),
            "the book must be untouched by another market's snapshot"
        );
    }

    #[test]
    fn cents_to_prob_covers_the_valid_range() {
        assert_eq!(cents_to_prob(1), Price(dec!(0.01)));
        assert_eq!(cents_to_prob(50), Price(dec!(0.50)));
        assert_eq!(cents_to_prob(99), Price(dec!(0.99)));
    }

    #[test]
    fn a_no_delta_creates_and_moves_the_best_ask() {
        // A `no` resting order at c¢ is an ask at (100-c)/100. Adding a bigger
        // no cents = a lower (better) ask.
        let mut b = KalshiBook::new(ticker());
        b.apply_snapshot(&[(60, dec!(100))], &[(30, dec!(80))], ts());
        assert_eq!(b.snapshot().asks[0].price, Price(dec!(0.70)));
        // A new no level at 35¢ -> ask 0.65, a better (lower) ask than 0.70.
        b.apply_delta(KalshiSide::No, 35, dec!(50), ts());
        let asks = b.snapshot().asks;
        assert_eq!(asks[0].price, Price(dec!(0.65)));
        assert_eq!(asks[0].size, Quantity(dec!(50)));
        assert_eq!(asks[1].price, Price(dec!(0.70)));
    }

    #[test]
    fn extreme_no_cents_stay_valid_asks() {
        // no @ 99¢ -> ask (100-99)/100 = 0.01; no @ 1¢ -> ask 0.99. The 100-c
        // arithmetic stays in range for the whole 1..=99 band.
        let mut b = KalshiBook::new(ticker());
        b.apply_snapshot(&[(50, dec!(10))], &[(99, dec!(10)), (1, dec!(10))], ts());
        let asks = b.snapshot().asks;
        // Best ask first: highest no cents (99) -> lowest ask (0.01).
        assert_eq!(asks[0].price, Price(dec!(0.01)));
        assert_eq!(asks[1].price, Price(dec!(0.99)));
    }

    #[test]
    fn a_delta_driving_a_level_negative_removes_it() {
        // Defensive: an oversized negative delta drives the level <= 0 and it
        // leaves the book rather than resting at a negative size.
        let mut b = KalshiBook::new(ticker());
        b.apply_snapshot(&[(60, dec!(100))], &[(30, dec!(80))], ts());
        b.apply_delta(KalshiSide::Yes, 60, dec!(-500), ts());
        assert!(b
            .snapshot()
            .bids
            .iter()
            .all(|l| l.price != Price(dec!(0.60))));
    }

    #[test]
    fn apply_snapshot_drops_non_positive_sizes() {
        // A zero- or negative-size level is not a resting order and must be
        // filtered at the boundary.
        let mut b = KalshiBook::new(ticker());
        b.apply_snapshot(
            &[(60, dec!(100)), (55, dec!(0)), (50, dec!(-5))],
            &[(30, dec!(80)), (25, Decimal::ZERO)],
            ts(),
        );
        let s = b.snapshot();
        assert_eq!(s.bids.len(), 1);
        assert_eq!(s.bids[0].price, Price(dec!(0.60)));
        assert_eq!(s.asks.len(), 1);
        assert_eq!(s.asks[0].price, Price(dec!(0.70)));
    }

    #[test]
    fn a_snapshot_replaces_rather_than_merges() {
        // apply_snapshot is a full replace: prior levels not in the new snapshot
        // must be gone.
        let mut b = KalshiBook::new(ticker());
        b.apply_snapshot(&[(60, dec!(100))], &[(30, dec!(80))], ts());
        b.apply_snapshot(&[(40, dec!(20))], &[(45, dec!(20))], ts());
        let s = b.snapshot();
        assert_eq!(s.bids.len(), 1);
        assert_eq!(s.bids[0].price, Price(dec!(0.40)));
        assert_eq!(s.asks[0].price, Price(dec!(0.55)));
    }

    #[test]
    fn a_no_side_delta_from_json_applies() {
        let mut b = KalshiBook::new(ticker());
        b.apply_snapshot(&[(60, dec!(100))], &[(30, dec!(80))], ts());
        let delta: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_delta",
                "msg":{"market_ticker":"INXD-23DEC29-B5000","price":35,"delta":40,"side":"no"}}"#,
        )
        .unwrap();
        assert!(apply_message(&mut b, &delta, ts()));
        // no @ 35¢ -> ask 0.65, now the best ask.
        assert_eq!(b.snapshot().asks[0].price, Price(dec!(0.65)));
    }

    #[test]
    fn a_delta_for_a_different_market_is_ignored() {
        let mut b = KalshiBook::new(ticker());
        b.apply_snapshot(&[(60, dec!(100))], &[(30, dec!(80))], ts());
        let delta: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_delta",
                "msg":{"market_ticker":"OTHER-MARKET-99","price":61,"delta":25,"side":"yes"}}"#,
        )
        .unwrap();
        assert!(
            !apply_message(&mut b, &delta, ts()),
            "wrong market must not apply"
        );
        // The book's best bid is unchanged.
        assert_eq!(b.snapshot().bids[0].price, Price(dec!(0.60)));
    }

    #[test]
    fn a_delta_without_a_market_ticker_is_ignored() {
        // market_ticker is required; a delta lacking it cannot be attributed and
        // must not corrupt the book.
        let mut b = KalshiBook::new(ticker());
        let delta: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_delta","msg":{"price":61,"delta":25,"side":"yes"}}"#,
        )
        .unwrap();
        assert!(!apply_message(&mut b, &delta, ts()));
    }

    #[test]
    fn a_message_without_type_or_msg_is_ignored() {
        let mut b = KalshiBook::new(ticker());
        // No `type`.
        let no_type: serde_json::Value =
            serde_json::from_str(r#"{"msg":{"market_ticker":"INXD-23DEC29-B5000"}}"#).unwrap();
        assert!(!apply_message(&mut b, &no_type, ts()));
        // Has `type` but no `msg`.
        let no_msg: serde_json::Value =
            serde_json::from_str(r#"{"type":"orderbook_snapshot"}"#).unwrap();
        assert!(!apply_message(&mut b, &no_msg, ts()));
    }

    #[test]
    fn a_delta_with_an_unknown_side_is_ignored() {
        let mut b = KalshiBook::new(ticker());
        let delta: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_delta",
                "msg":{"market_ticker":"INXD-23DEC29-B5000","price":60,"delta":1,"side":"maybe"}}"#,
        )
        .unwrap();
        assert!(!apply_message(&mut b, &delta, ts()));
    }

    #[test]
    fn a_delta_at_the_range_boundaries_is_accepted_but_zero_is_not() {
        let mut b = KalshiBook::new(ticker());
        // 0¢ is out of range -> ignored.
        let zero: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_delta",
                "msg":{"market_ticker":"INXD-23DEC29-B5000","price":0,"delta":1,"side":"yes"}}"#,
        )
        .unwrap();
        assert!(!apply_message(&mut b, &zero, ts()));
        // 1¢ and 99¢ are the inclusive bounds -> accepted.
        let lo: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_delta",
                "msg":{"market_ticker":"INXD-23DEC29-B5000","price":1,"delta":5,"side":"yes"}}"#,
        )
        .unwrap();
        assert!(apply_message(&mut b, &lo, ts()));
        let hi: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_delta",
                "msg":{"market_ticker":"INXD-23DEC29-B5000","price":99,"delta":5,"side":"yes"}}"#,
        )
        .unwrap();
        assert!(apply_message(&mut b, &hi, ts()));
        let bids = b.snapshot().bids;
        assert_eq!(bids[0].price, Price(dec!(0.99)));
        assert_eq!(bids[bids.len() - 1].price, Price(dec!(0.01)));
    }

    #[test]
    fn snapshot_parsing_drops_malformed_levels_but_keeps_the_good_ones() {
        // parse_levels must skip non-array entries, short pairs, out-of-range
        // cents, and non-integer sizes, keeping every well-formed level.
        let mut b = KalshiBook::new(ticker());
        let snap: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_snapshot",
                "msg":{"market_ticker":"INXD-23DEC29-B5000",
                       "yes":[[60,100],"bad",[59],[200,5],[58,50]],
                       "no":[[30,80],[0,10],[25,40]]}}"#,
        )
        .unwrap();
        assert!(apply_message(&mut b, &snap, ts()));
        let s = b.snapshot();
        // Good yes levels: 60 and 58 (59 is a short pair, 200 out of range, "bad"
        // not an array).
        let bid_prices: Vec<_> = s.bids.iter().map(|l| l.price).collect();
        assert_eq!(bid_prices, vec![Price(dec!(0.60)), Price(dec!(0.58))]);
        // Good no levels: 30 and 25 (0 is out of range).
        let ask_prices: Vec<_> = s.asks.iter().map(|l| l.price).collect();
        assert_eq!(ask_prices, vec![Price(dec!(0.70)), Price(dec!(0.75))]);
    }

    #[test]
    fn missing_yes_or_no_arrays_yield_an_empty_side() {
        // A snapshot may omit a side entirely; parse_levels returns empty, not a
        // panic, and the book simply has no levels there.
        let mut b = KalshiBook::new(ticker());
        let snap: serde_json::Value = serde_json::from_str(
            r#"{"type":"orderbook_snapshot",
                "msg":{"market_ticker":"INXD-23DEC29-B5000","yes":[[60,100]]}}"#,
        )
        .unwrap();
        assert!(apply_message(&mut b, &snap, ts()));
        let s = b.snapshot();
        assert_eq!(s.bids.len(), 1);
        assert!(s.asks.is_empty());
        assert!(b.quote().is_none(), "one-sided book has no quote");
    }

    // -- live socket: stream_book_at ------------------------------------------
    //
    // A throwaway in-process websocket server exercises the streaming loop the
    // pure book/message tests cannot reach: the signed handshake, the documented
    // subscribe frame, folding orderbook frames into `tx`, and the two ways the
    // connection ends (receiver-gone -> Ok, stream reset -> Err).
    use rsa::pkcs1::EncodeRsaPrivateKey;
    use rsa::RsaPrivateKey;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc as test_mpsc;
    use tokio_tungstenite::accept_async;

    /// Test credentials from a fresh key. 1024-bit is the smallest that still
    /// satisfies RSA-PSS/SHA-256 and keeps keygen fast; the mock server accepts
    /// any handshake headers, so the signature is never verified — only that
    /// `headers()` succeeds and the request connects.
    fn test_creds() -> KalshiCreds {
        let mut rng = rand::rngs::OsRng;
        let key = RsaPrivateKey::new(&mut rng, 1024).expect("keygen");
        let pem = key.to_pkcs1_pem(rsa::pkcs1::LineEnding::LF).unwrap();
        KalshiCreds::from_pem("test-kid", pem.as_str()).unwrap()
    }

    /// The book loop: the subscribe frame names the `orderbook_delta` channel and
    /// this market, an `orderbook_snapshot` with both sides becomes a
    /// `MarketData::Book` on `tx`, and a clean server close ends the loop `Ok`.
    #[tokio::test]
    async fn stream_book_at_subscribes_and_emits_a_book() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let market = ticker();
        let market_str = market.as_str().to_string();
        let (sub_tx, sub_rx) = tokio::sync::oneshot::channel::<String>();
        let snap = serde_json::json!({
            "type": "orderbook_snapshot",
            "msg": {
                "market_ticker": market_str,
                "yes": [[60, 100], [59, 50]],
                "no":  [[30, 80],  [25, 40]],
            },
        })
        .to_string();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            if let Some(Ok(Message::Text(t))) = ws.next().await {
                let _ = sub_tx.send(t.to_string());
            }
            // A binary frame is not JSON text — it must be skipped, not parsed.
            ws.send(Message::Binary(vec![1, 2, 3].into())).await.ok();
            ws.send(Message::Text(snap.into())).await.ok();
            // Give the client time to emit before the close races it.
            ws.flush().await.ok();
            ws.close(None).await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let url = format!("ws://{addr}");
        let market_for_loop = market.clone();
        let handle =
            tokio::spawn(
                async move { stream_book_at(&url, &market_for_loop, &test_creds(), tx).await },
            );

        let got = rx.recv().await.expect("a book was emitted");
        match got {
            MarketData::Book(snap) => {
                // yes@60¢ -> best bid 0.60; no@30¢ -> best ask 1 - 0.30 = 0.70.
                assert_eq!(snap.best_bid().expect("a bid").price, Price(dec!(0.60)));
                assert_eq!(snap.best_ask().expect("an ask").price, Price(dec!(0.70)));
            }
            other => panic!("expected a Book, got {other:?}"),
        }

        let sub = sub_rx.await.unwrap();
        assert!(
            sub.contains("orderbook_delta"),
            "subscribe names the channel: {sub}"
        );
        assert!(
            sub.contains(market.as_str()),
            "subscribe names the market: {sub}"
        );
        assert!(
            handle.await.unwrap().is_ok(),
            "a clean close ends the loop Ok"
        );
    }

    /// A crossed Kalshi book is a REAL prediction-market state (best YES + best
    /// NO bids sum past 100¢), not a desync, so — unlike the crypto venues — it
    /// is emitted, not resynced. `yes@60` (bid 0.60) with `no@45` (ask 1−0.45 =
    /// 0.55) crosses; the loop must emit that crossed book and end `Ok`, never
    /// return a resync error.
    #[tokio::test]
    async fn a_crossed_kalshi_book_is_emitted_not_resynced() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let market = ticker();
        let snap = serde_json::json!({
            "type": "orderbook_snapshot",
            "msg": {
                "market_ticker": market.as_str(),
                "yes": [[60, 100]],
                "no":  [[45, 80]],
            },
        })
        .to_string();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.next().await; // subscribe
            ws.send(Message::Text(snap.into())).await.ok();
            ws.flush().await.ok();
            ws.close(None).await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let url = format!("ws://{addr}");
        let market_for_loop = market.clone();
        let handle =
            tokio::spawn(
                async move { stream_book_at(&url, &market_for_loop, &test_creds(), tx).await },
            );

        let got = rx.recv().await.expect("the crossed book is still emitted");
        let MarketData::Book(snap) = got else {
            panic!("expected a Book")
        };
        assert_eq!(snap.best_bid().expect("a bid").price, Price(dec!(0.60)));
        assert_eq!(snap.best_ask().expect("an ask").price, Price(dec!(0.55)));
        assert!(snap.is_crossed(), "this derived book is genuinely crossed");
        assert!(
            handle.await.unwrap().is_ok(),
            "a crossed Kalshi book is emitted and the loop ends Ok — not a resync error"
        );
    }

    /// A `seq` gap has no crossed-book backstop to catch it (see the test
    /// above), so `stream_book_at` must itself error out on a desync — exactly
    /// like the crossed-book path on the crypto venues — so the resilient
    /// driver reconnects for a fresh snapshot rather than silently trading on a
    /// permanently mis-sized book.
    #[tokio::test]
    async fn stream_book_at_reports_a_seq_gap_as_a_stream_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let market = ticker();
        let snap = serde_json::json!({
            "type": "orderbook_snapshot", "sid": 1, "seq": 1,
            "msg": {
                "market_ticker": market.as_str(),
                "yes": [[60, 100]], "no": [[30, 80]],
            },
        })
        .to_string();
        // seq jumps from 1 straight to 5 -- messages 2..4 were dropped in transit.
        let gapped_delta = serde_json::json!({
            "type": "orderbook_delta", "sid": 1, "seq": 5,
            "msg": {
                "market_ticker": market.as_str(),
                "price": 61, "delta": 25, "side": "yes",
            },
        })
        .to_string();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.next().await; // subscribe
            ws.send(Message::Text(snap.into())).await.ok();
            ws.send(Message::Text(gapped_delta.into())).await.ok();
            ws.flush().await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let url = format!("ws://{addr}");
        let err = stream_book_at(&url, &market, &test_creds(), tx)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("seq gap"),
            "the error should name the cause: {err}"
        );
        // The good snapshot was still emitted before the gap arrived.
        assert!(
            rx.recv().await.is_some(),
            "the snapshot before the gap must still reach the consumer"
        );
    }

    /// A mid-stream reset (server drops without a close handshake) surfaces as a
    /// named `VenueUnavailable`, which a supervisor treats as reconnect-worthy.
    #[tokio::test]
    async fn stream_book_at_reports_a_reset_as_a_stream_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.next().await; // read the subscribe, then drop hard
        });

        let (tx, _rx) = test_mpsc::channel(4);
        let url = format!("ws://{addr}");
        let err = stream_book_at(&url, &ticker(), &test_creds(), tx)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::VenueUnavailable(_)), "got {err:?}");
    }

    /// When the consumer drops the receiver, the loop stops cleanly (`Ok`) rather
    /// than erroring — a gone consumer is a normal shutdown, not a fault.
    #[tokio::test]
    async fn stream_book_at_stops_when_the_receiver_is_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let market = ticker();
        let market_str = market.as_str().to_string();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.next().await; // subscribe
                                     // Emit a full book repeatedly; the client should stop once rx is gone.
            let snap = serde_json::json!({
                "type": "orderbook_snapshot",
                "msg": { "market_ticker": market_str, "yes": [[60, 100]], "no": [[30, 80]] },
            })
            .to_string();
            for _ in 0..100 {
                if ws.send(Message::Text(snap.clone().into())).await.is_err() {
                    break;
                }
            }
        });

        let (tx, rx) = test_mpsc::channel(1);
        drop(rx); // consumer is gone before the loop starts sending
        let url = format!("ws://{addr}");
        let res = stream_book_at(&url, &market, &test_creds(), tx).await;
        assert!(
            res.is_ok(),
            "a dropped receiver is a clean stop, got {res:?}"
        );
    }

    /// A connect failure (nothing listening) is a named error, not a panic.
    #[tokio::test]
    async fn stream_book_at_reports_a_connect_failure() {
        let (tx, _rx) = test_mpsc::channel(1);
        let err = stream_book_at("ws://127.0.0.1:1", &ticker(), &test_creds(), tx)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::VenueUnavailable(_)), "got {err:?}");
    }

    /// Regression test: before this fix, EVERY failed handshake — including a
    /// 401/403 rejection of the signed request (a revoked/expired/mistyped
    /// key) — folded into the generic, retryable `VenueUnavailable`, making an
    /// unfixable auth problem indistinguishable from a transient network blip
    /// and driving an eternal silent reconnect. A 401 must now surface as a
    /// named, non-retryable `VENUE.AUTH_FAILED`.
    #[tokio::test]
    async fn stream_book_at_reports_an_auth_rejection_as_a_named_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Read (and discard) the upgrade request, then reject it outright
            // with the status Kalshi returns for a bad signed handshake.
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            let resp = b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\r\n";
            let _ = stream.write_all(resp).await;
            let _ = stream.shutdown().await;
        });

        let (tx, _rx) = test_mpsc::channel(1);
        let url = format!("ws://{addr}");
        let err = stream_book_at(&url, &ticker(), &test_creds(), tx)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("VENUE.AUTH_FAILED"),
            "a 401 on the handshake must be a named, non-retryable auth failure: {err}"
        );
        assert!(
            !err.retryable(),
            "an auth failure must not be treated as retryable"
        );
    }
}
