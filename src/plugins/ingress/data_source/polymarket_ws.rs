//! Polymarket live order book: maintain and normalize the CLOB market book.
//!
//! **Keyless, unlike Kalshi.** Polymarket's CLOB *market* websocket is public —
//! no auth headers, no signing. A client subscribes by `token_id` (the ERC-1155
//! asset id that a `PM-<token_id>` [`Symbol`] already carries) and receives a
//! full `book` snapshot plus incremental `price_change` updates.
//!
//! **Probability space, unlike Kalshi.** Polymarket already quotes each side in
//! probability (`"0.52"` = 52%), so — unlike the cents→probability conversion in
//! [`super::kalshi_ws`] — prices are used **directly** as [`Price`]. `bids`
//! become bids, `asks` become asks; no `1 − price` reflection.
//!
//! [`PolymarketBook`] folds a snapshot then deltas into a normalized
//! [`BookSnapshot`]/[`Quote`]. That book/normalization logic is fully unit-tested
//! here (like the other `_ws` adapters); the socket loop is exercised by an
//! in-process server via the [`stream_book_at`] URL seam.
//!
//! Wire format (Polymarket CLOB market websocket):
//! - subscribe → `{"assets_ids":["<token_id>"],"type":"market"}`
//! - `book`         → `{event_type,asset_id,bids:[{price,size}],asks:[{…}],timestamp}`
//!   (a full snapshot)
//! - `price_change` → `{event_type,asset_id,changes:[{price,size,side}],timestamp}`
//!   (per-level sets; `size:"0"` removes the level)
//!
//! See docs/planning/prediction-markets.md.

use std::collections::BTreeMap;

use chrono::{DateTime, TimeZone, Utc};
use futures_util::{SinkExt, StreamExt};
use rust_decimal::Decimal;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use super::polymarket::token_id;
use crate::core::event::Tick;
use crate::core::{BookSnapshot, Error, Level, MarketData, Price, Quantity, Quote, Result, Symbol};

/// The public CLOB *market* websocket endpoint. Overridable with
/// `POLYMARKET_WS_URL` so an operator can repoint it without a rebuild.
const WS_URL: &str = "wss://ws-subscriptions-clob.polymarket.com/ws/market";

/// A maintained Polymarket order book for one token, in probability space.
///
/// `bids`/`asks` map a price (a probability in `0..1`) to the total resting size
/// there. The book is folded from a `book` snapshot then `price_change` updates.
#[derive(Debug, Clone)]
pub struct PolymarketBook {
    symbol: Symbol,
    bids: BTreeMap<Decimal, Decimal>,
    asks: BTreeMap<Decimal, Decimal>,
    ts: DateTime<Utc>,
}

/// Which side a Polymarket level/change is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PolySide {
    Bid,
    Ask,
}

impl PolymarketBook {
    pub fn new(symbol: Symbol) -> Self {
        PolymarketBook {
            symbol,
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            ts: DateTime::<Utc>::MIN_UTC,
        }
    }

    /// Replace the book from a snapshot's already-parsed levels.
    fn apply_snapshot(&mut self, bids: &[Level], asks: &[Level], ts: DateTime<Utc>) {
        self.bids = bids.iter().map(|l| (l.price.0, l.size.0)).collect();
        self.asks = asks.iter().map(|l| (l.price.0, l.size.0)).collect();
        self.ts = ts;
    }

    /// Apply one `price_change`: set the resting size at `price` on `side`. A
    /// non-positive size is a removal (Polymarket sends `size:"0"` to clear a
    /// level), matching how a book prunes emptied levels.
    fn apply_change(&mut self, side: PolySide, price: Decimal, size: Decimal, ts: DateTime<Utc>) {
        let book = match side {
            PolySide::Bid => &mut self.bids,
            PolySide::Ask => &mut self.asks,
        };
        if size > Decimal::ZERO {
            book.insert(price, size);
        } else {
            book.remove(&price);
        }
        self.ts = ts;
    }

    /// The normalized book: `bids` best-first (highest price), `asks` best-first
    /// (lowest price). Prices are probabilities, used directly.
    pub fn snapshot(&self) -> BookSnapshot {
        let bids: Vec<Level> = self
            .bids
            .iter()
            .rev()
            .map(|(&p, &sz)| Level {
                price: Price(p),
                size: Quantity(sz),
            })
            .collect();
        let asks: Vec<Level> = self
            .asks
            .iter()
            .map(|(&p, &sz)| Level {
                price: Price(p),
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

/// Stream one Polymarket token's live order book over `tx`.
///
/// Delegates to [`stream_book_at`] with the production endpoint (overridable by
/// `POLYMARKET_WS_URL`). Keyless: no auth headers, unlike Kalshi.
pub async fn stream_book(symbol: &Symbol, tx: mpsc::Sender<MarketData>) -> Result<()> {
    let url = std::env::var("POLYMARKET_WS_URL").unwrap_or_else(|_| WS_URL.to_string());
    stream_book_at(&url, symbol, tx).await
}

/// The body of [`stream_book`] with the endpoint injected, so a test can point it
/// at an in-process server. Production callers go through `stream_book`.
async fn stream_book_at(url: &str, symbol: &Symbol, tx: mpsc::Sender<MarketData>) -> Result<()> {
    drive_book(url, symbol, |snap| {
        let tx = tx.clone();
        async move { tx.send(MarketData::Book(snap)).await.is_ok() }
    })
    .await
}

/// Stream one Polymarket token as synthesized TICKS for the bar-driven live/paper
/// loop.
///
/// Polymarket is book-only — its market websocket carries no trade prints, so
/// there is nothing to aggregate into bars directly. Instead, on each book update
/// we emit ONE tick at the top-of-book MID (a probability in `(0, 1)`), with size
/// zero (there is no traded quantity). The existing bar aggregation then builds
/// OHLC bars from that mid, and a bar-driven bot trades on it exactly as it would
/// on any trade-fed venue. This is what wires Polymarket into the loop for the MVP.
pub async fn stream_trades(symbol: &Symbol, tx: mpsc::Sender<Tick>) -> Result<()> {
    let url = std::env::var("POLYMARKET_WS_URL").unwrap_or_else(|_| WS_URL.to_string());
    stream_trades_at(&url, symbol, tx).await
}

/// [`stream_trades`] with the endpoint injected, for the in-process-server tests.
async fn stream_trades_at(url: &str, symbol: &Symbol, tx: mpsc::Sender<Tick>) -> Result<()> {
    drive_book(url, symbol, |snap| {
        let tx = tx.clone();
        async move {
            // A ready snapshot has both sides, so `to_quote` is `Some`; a later
            // update that empties a side has no mid to synthesize — skip it (return
            // `true`) rather than end the stream.
            let Some(q) = snap.to_quote() else {
                return true;
            };
            let tick = Tick {
                ts: q.ts,
                symbol: q.symbol.clone(),
                price: q.mid(),
                size: Quantity(Decimal::ZERO),
            };
            tx.send(tick).await.is_ok()
        }
    })
    .await
}

/// Connect (keyless), subscribe, and maintain the book, invoking `emit` with each
/// ready [`BookSnapshot`]. `emit` returns `false` when its consumer is gone, ending
/// the loop `Ok`. Shared by [`stream_book_at`] and [`stream_trades_at`] so the
/// handshake, the token subscribe frame, the crossed-book resync, and the warmup
/// gating live in exactly one place regardless of what the caller emits.
async fn drive_book<F, Fut>(url: &str, symbol: &Symbol, mut emit: F) -> Result<()>
where
    F: FnMut(BookSnapshot) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    // Resolve the token up front so a malformed symbol fails before connecting.
    let token = token_id(symbol)?;

    let mut ws = crate::net::ws_connect(url, "polymarket").await?;

    ws.send(Message::Text(subscribe_frame(token).to_string().into()))
        .await
        .map_err(|e| Error::VenueUnavailable(format!("polymarket subscribe: {e}")))?;

    let mut book = PolymarketBook::new(symbol.clone());
    let mut ready = false;
    while let Some(msg) = ws.next().await {
        let msg = msg.map_err(|e| Error::VenueUnavailable(format!("polymarket stream: {e}")))?;
        let Message::Text(text) = msg else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if apply_message(&mut book, &v, Utc::now()) {
            let snap = book.snapshot();
            // A crossed book (best bid > best ask) means a dropped or mis-ordered
            // delta desynced the local copy; reconnect for a fresh snapshot rather
            // than emit or compound it.
            // Strictly crossed only: a LOCKED book (bid == ask) is legal and
            // routine when deltas arrive one frame at a time, and tearing the
            // connection down for it flapped the feed into a backoff cycle.
            if snap.is_crossed() {
                return Err(Error::VenueUnavailable(format!(
                    "polymarket {} book crossed (best bid > best ask) — resyncing",
                    symbol.as_str()
                )));
            }
            // Suppress the half-built book during warmup, but once a complete book
            // has been seen, hand EVERY applied change to `emit` — including one
            // that empties a side — so a consumer never keeps a stale top.
            ready |= snap.to_quote().is_some();
            if ready && !emit(snap).await {
                break; // consumer gone
            }
        }
    }
    Ok(())
}

/// The documented subscribe frame naming the `token_id`.
fn subscribe_frame(token: &str) -> serde_json::Value {
    serde_json::json!({ "assets_ids": [token], "type": "market" })
}

/// Fold a `book`/`price_change` message into the book, returning `true` if it
/// applied (matched the type and this token). Unknown or malformed messages are
/// ignored. `fallback_ts` stamps the book when the frame omits a timestamp.
pub fn apply_message(
    book: &mut PolymarketBook,
    v: &serde_json::Value,
    fallback_ts: DateTime<Utc>,
) -> bool {
    let Some(kind) = v.get("event_type").and_then(|t| t.as_str()) else {
        return false;
    };
    match kind {
        "book" => {
            let Some(snap) = parse_book(v, &book.symbol) else {
                return false;
            };
            book.apply_snapshot(&snap.bids, &snap.asks, snap.ts);
            true
        }
        "price_change" => apply_price_change(book, v, fallback_ts),
        _ => false,
    }
}

/// Fold a `price_change` frame (one or more per-level sets) into the book. Only
/// applies for this token; a change lacking price/size/side is skipped.
fn apply_price_change(
    book: &mut PolymarketBook,
    v: &serde_json::Value,
    fallback_ts: DateTime<Utc>,
) -> bool {
    // Only this token's changes may touch the book — a mixed/replayed stream must
    // not corrupt it. The asset field is required.
    let Ok(token) = token_id(&book.symbol) else {
        return false;
    };
    if v.get("asset_id").and_then(|a| a.as_str()) != Some(token) {
        return false;
    }
    let Some(changes) = v.get("changes").and_then(|c| c.as_array()) else {
        return false;
    };
    let ts = parse_ts(v.get("timestamp")).unwrap_or(fallback_ts);
    let mut applied = false;
    for c in changes {
        let (Some(price), Some(size), Some(side)) = (
            c.get("price").and_then(parse_decimal),
            c.get("size").and_then(parse_decimal),
            c.get("side").and_then(|s| s.as_str()).and_then(parse_side),
        ) else {
            continue;
        };
        // Prices are probabilities in (0, 1]; anything outside is a bad tick.
        if price <= Decimal::ZERO || price > Decimal::ONE {
            continue;
        }
        book.apply_change(side, price, size, ts);
        applied = true;
    }
    applied
}

/// Parse a documented `book` frame into a normalized [`BookSnapshot`]: prices are
/// probabilities used directly, `bids` best-first (descending), `asks` best-first
/// (ascending). Returns `None` for a wrong-type, wrong-token, malformed, or
/// one-sided frame — the book must have a real top before it is worth emitting.
pub fn parse_book(v: &serde_json::Value, symbol: &Symbol) -> Option<BookSnapshot> {
    if v.get("event_type")?.as_str()? != "book" {
        return None;
    }
    // Only accept the book for THIS token (guards a multiplexed connection).
    let token = token_id(symbol).ok()?;
    if v.get("asset_id")?.as_str()? != token {
        return None;
    }

    let mut bids = parse_levels(v.get("bids"));
    let mut asks = parse_levels(v.get("asks"));
    // A one-sided (or empty) book has no quote — drop it.
    if bids.is_empty() || asks.is_empty() {
        return None;
    }
    // Normalize ordering best-first regardless of the venue's array order.
    bids.sort_by_key(|l| std::cmp::Reverse(l.price.0));
    asks.sort_by_key(|l| l.price.0);

    let ts = parse_ts(v.get("timestamp")).unwrap_or_else(Utc::now);
    Some(BookSnapshot {
        ts,
        symbol: symbol.clone(),
        bids,
        asks,
    })
}

/// Parse a `[{"price":"0.52","size":"100"}, …]` array into [`Level`]s, dropping
/// any malformed entry and any non-positive price/size (not a resting order).
fn parse_levels(v: Option<&serde_json::Value>) -> Vec<Level> {
    let Some(arr) = v.and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|lvl| {
            let price = parse_decimal(lvl.get("price")?)?;
            let size = parse_decimal(lvl.get("size")?)?;
            // Prices are probabilities in (0, 1]; drop an out-of-range bad tick.
            if price <= Decimal::ZERO || price > Decimal::ONE || size <= Decimal::ZERO {
                return None;
            }
            Some(Level {
                price: Price(price),
                size: Quantity(size),
            })
        })
        .collect()
}

/// Polymarket sends prices/sizes as JSON strings (`"0.52"`), parsed exactly.
/// Tolerates a numeric JSON value as a fallback — but that path goes through
/// serde_json's f64 (no `arbitrary_precision`), so it is the shortest f64
/// round-trip, exact only for ≤15 significant digits (see
/// `kraken_ws::parse_decimal`). Polymarket's string encoding means the exact
/// path is the one actually taken.
fn parse_decimal(v: &serde_json::Value) -> Option<Decimal> {
    if let Some(s) = v.as_str() {
        s.parse().ok()
    } else if v.is_number() {
        v.to_string().parse().ok()
    } else {
        None
    }
}

/// Map a `price_change` side label to a [`PolySide`].
fn parse_side(s: &str) -> Option<PolySide> {
    match s.to_ascii_uppercase().as_str() {
        "BUY" | "BID" => Some(PolySide::Bid),
        "SELL" | "ASK" => Some(PolySide::Ask),
        _ => None,
    }
}

/// Parse a Polymarket `timestamp` (a string of unix **milliseconds**) into a
/// [`DateTime`]. Returns `None` if absent or unparseable.
fn parse_ts(v: Option<&serde_json::Value>) -> Option<DateTime<Utc>> {
    let ms: i64 = v?.as_str()?.parse().ok()?;
    Utc.timestamp_millis_opt(ms).single()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    /// A realistic long-decimal Polymarket token_id and the symbol wrapping it.
    const TOKEN: &str =
        "71321045679252212594626385532706912750332728571942532289631379312455583992563";

    fn sym() -> Symbol {
        Symbol::new(format!("PM-{TOKEN}")).unwrap()
    }

    /// A documented `book` frame for `sym()`, both sides priced.
    fn book_frame() -> serde_json::Value {
        serde_json::json!({
            "event_type": "book",
            "asset_id": TOKEN,
            "market": TOKEN,
            "bids": [
                { "price": "0.52", "size": "100" },
                { "price": "0.51", "size": "40" },
            ],
            "asks": [
                { "price": "0.55", "size": "80" },
                { "price": "0.56", "size": "30" },
            ],
            "timestamp": "1704117600000",
        })
    }

    // -- pure: parse_book -----------------------------------------------------

    #[test]
    fn parse_book_maps_a_documented_frame_top_of_book() {
        let snap = parse_book(&book_frame(), &sym()).expect("a well-formed book parses");
        // Prices are probabilities used directly — no cents conversion.
        assert_eq!(snap.best_bid().unwrap().price, Price(dec!(0.52)));
        assert_eq!(snap.best_bid().unwrap().size, Quantity(dec!(100)));
        assert_eq!(snap.best_ask().unwrap().price, Price(dec!(0.55)));
        assert_eq!(snap.best_ask().unwrap().size, Quantity(dec!(80)));
        // Depth is ordered best-first on each side.
        assert_eq!(snap.bids[1].price, Price(dec!(0.51)));
        assert_eq!(snap.asks[1].price, Price(dec!(0.56)));
        // The frame's millisecond timestamp is honoured.
        assert_eq!(snap.ts.timestamp(), 1_704_117_600);
    }

    #[test]
    fn parse_book_drops_an_out_of_range_probability_level() {
        // A price > 1 is not a valid probability; the level is dropped, leaving
        // the well-formed levels behind.
        let v = serde_json::json!({
            "event_type": "book",
            "asset_id": TOKEN,
            "bids": [ { "price": "0.52", "size": "100" }, { "price": "1.5", "size": "9" } ],
            "asks": [ { "price": "0.55", "size": "80" } ],
        });
        let snap = parse_book(&v, &sym()).unwrap();
        assert_eq!(snap.bids.len(), 1, "the >1 bid level is dropped");
        assert_eq!(snap.bids[0].price, Price(dec!(0.52)));
    }

    #[test]
    fn parse_book_sorts_best_first_regardless_of_array_order() {
        // Deliberately scrambled ordering: parse_book must still emit best-first.
        let v = serde_json::json!({
            "event_type": "book",
            "asset_id": TOKEN,
            "bids": [ { "price": "0.40", "size": "5" }, { "price": "0.52", "size": "100" } ],
            "asks": [ { "price": "0.60", "size": "5" }, { "price": "0.55", "size": "80" } ],
        });
        let snap = parse_book(&v, &sym()).unwrap();
        assert_eq!(snap.bids[0].price, Price(dec!(0.52)), "highest bid first");
        assert_eq!(snap.asks[0].price, Price(dec!(0.55)), "lowest ask first");
    }

    #[test]
    fn parse_book_rejects_a_one_sided_or_empty_frame() {
        let no_asks = serde_json::json!({
            "event_type": "book", "asset_id": TOKEN,
            "bids": [ { "price": "0.52", "size": "100" } ], "asks": [],
        });
        assert!(parse_book(&no_asks, &sym()).is_none(), "no asks -> None");

        let no_bids = serde_json::json!({
            "event_type": "book", "asset_id": TOKEN,
            "bids": [], "asks": [ { "price": "0.55", "size": "80" } ],
        });
        assert!(parse_book(&no_bids, &sym()).is_none(), "no bids -> None");
    }

    #[test]
    fn parse_book_rejects_a_malformed_or_wrong_type_frame() {
        // Wrong event_type.
        let px = serde_json::json!({ "event_type": "price_change", "asset_id": TOKEN });
        assert!(parse_book(&px, &sym()).is_none());
        // Missing event_type.
        let none = serde_json::json!({ "asset_id": TOKEN, "bids": [], "asks": [] });
        assert!(parse_book(&none, &sym()).is_none());
        // Levels with unparseable / non-positive prices are dropped, leaving a
        // side empty -> None.
        let bad = serde_json::json!({
            "event_type": "book", "asset_id": TOKEN,
            "bids": [ { "price": "oops", "size": "1" }, { "price": "0", "size": "1" } ],
            "asks": [ { "price": "0.55", "size": "80" } ],
        });
        assert!(
            parse_book(&bad, &sym()).is_none(),
            "all bids dropped -> None"
        );
    }

    #[test]
    fn parse_book_ignores_a_frame_for_a_different_token() {
        let other = serde_json::json!({
            "event_type": "book", "asset_id": "9999",
            "bids": [ { "price": "0.52", "size": "100" } ],
            "asks": [ { "price": "0.55", "size": "80" } ],
        });
        assert!(
            parse_book(&other, &sym()).is_none(),
            "wrong token must not apply"
        );
    }

    // -- pure: subscribe frame ------------------------------------------------

    #[test]
    fn subscribe_frame_names_the_token_and_market_type() {
        let symbol = sym();
        let token = token_id(&symbol).unwrap();
        let frame = subscribe_frame(token);
        assert_eq!(frame["type"], "market");
        assert_eq!(frame["assets_ids"][0], TOKEN);
    }

    // -- pure: book folding (snapshot + price_change) -------------------------

    #[test]
    fn a_book_snapshot_then_a_price_change_updates_the_top() {
        let mut b = PolymarketBook::new(sym());
        assert!(apply_message(&mut b, &book_frame(), Utc::now()));
        assert_eq!(b.quote().unwrap().bid, Price(dec!(0.52)));

        // A better bid at 0.53 becomes the new top.
        let change = serde_json::json!({
            "event_type": "price_change", "asset_id": TOKEN,
            "changes": [ { "price": "0.53", "size": "10", "side": "BUY" } ],
            "timestamp": "1704117601000",
        });
        assert!(apply_message(&mut b, &change, Utc::now()));
        assert_eq!(b.quote().unwrap().bid, Price(dec!(0.53)), "new best bid");
    }

    #[test]
    fn a_price_change_with_zero_size_removes_the_level() {
        let mut b = PolymarketBook::new(sym());
        apply_message(&mut b, &book_frame(), Utc::now());
        // Clear the best bid (0.52); the next level (0.51) becomes the top.
        let clear = serde_json::json!({
            "event_type": "price_change", "asset_id": TOKEN,
            "changes": [ { "price": "0.52", "size": "0", "side": "BUY" } ],
        });
        assert!(apply_message(&mut b, &clear, Utc::now()));
        assert_eq!(b.quote().unwrap().bid, Price(dec!(0.51)), "level removed");
    }

    #[test]
    fn a_sell_side_price_change_moves_the_best_ask() {
        let mut b = PolymarketBook::new(sym());
        apply_message(&mut b, &book_frame(), Utc::now());
        let change = serde_json::json!({
            "event_type": "price_change", "asset_id": TOKEN,
            "changes": [ { "price": "0.54", "size": "25", "side": "SELL" } ],
        });
        assert!(apply_message(&mut b, &change, Utc::now()));
        let asks = b.snapshot().asks;
        assert_eq!(asks[0].price, Price(dec!(0.54)), "better (lower) ask");
        assert_eq!(asks[0].size, Quantity(dec!(25)));
        assert_eq!(asks[1].price, Price(dec!(0.55)));
    }

    #[test]
    fn a_snapshot_replaces_rather_than_merges() {
        let mut b = PolymarketBook::new(sym());
        apply_message(&mut b, &book_frame(), Utc::now());
        let replacement = serde_json::json!({
            "event_type": "book", "asset_id": TOKEN,
            "bids": [ { "price": "0.40", "size": "20" } ],
            "asks": [ { "price": "0.45", "size": "20" } ],
        });
        assert!(apply_message(&mut b, &replacement, Utc::now()));
        let s = b.snapshot();
        assert_eq!(s.bids.len(), 1);
        assert_eq!(s.bids[0].price, Price(dec!(0.40)));
        assert_eq!(s.asks[0].price, Price(dec!(0.45)));
    }

    #[test]
    fn unknown_and_wrong_token_messages_are_ignored() {
        let mut b = PolymarketBook::new(sym());
        apply_message(&mut b, &book_frame(), Utc::now());
        for text in [
            r#"{"event_type":"tick_size_change","asset_id":"TOKEN"}"#,
            r#"{"nonsense":true}"#,
            // price_change for a different token must not touch the book.
            r#"{"event_type":"price_change","asset_id":"9999",
                "changes":[{"price":"0.99","size":"1","side":"BUY"}]}"#,
        ] {
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            assert!(
                !apply_message(&mut b, &v, Utc::now()),
                "should ignore: {text}"
            );
        }
        // The top of book is unchanged by any of the above.
        assert_eq!(b.quote().unwrap().bid, Price(dec!(0.52)));
    }

    #[test]
    fn a_one_sided_book_has_no_quote() {
        let mut b = PolymarketBook::new(sym());
        // apply_snapshot directly with an empty ask side.
        b.apply_snapshot(
            &[Level {
                price: Price(dec!(0.52)),
                size: Quantity(dec!(100)),
            }],
            &[],
            Utc::now(),
        );
        assert!(b.quote().is_none(), "no asks -> no quote");
    }

    #[test]
    fn parse_decimal_reads_strings_and_numbers() {
        assert_eq!(parse_decimal(&serde_json::json!("0.52")), Some(dec!(0.52)));
        assert_eq!(parse_decimal(&serde_json::json!(0.5)), Some(dec!(0.5)));
        assert_eq!(parse_decimal(&serde_json::json!("bad")), None);
    }

    // -- live socket: stream_book_at ------------------------------------------
    //
    // A throwaway in-process websocket server exercises the streaming loop the
    // pure tests cannot reach: the keyless handshake, the documented subscribe
    // frame naming the token, folding a book frame into `tx`, and the two ways
    // the connection ends (receiver-gone -> Ok, stream reset -> Err).
    use tokio::net::TcpListener;
    use tokio::sync::mpsc as test_mpsc;
    use tokio_tungstenite::accept_async;

    /// The book loop: the subscribe frame names the token, a `book` frame with
    /// both sides becomes a `MarketData::Book` on `tx`, and a clean server close
    /// ends the loop `Ok`.
    #[tokio::test]
    async fn stream_book_at_subscribes_and_emits_a_book() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sub_tx, sub_rx) = tokio::sync::oneshot::channel::<String>();
        let frame = book_frame().to_string();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            if let Some(Ok(Message::Text(t))) = ws.next().await {
                let _ = sub_tx.send(t.to_string());
            }
            // A binary frame is not JSON text — it must be skipped, not parsed.
            ws.send(Message::Binary(vec![1, 2, 3].into())).await.ok();
            ws.send(Message::Text(frame.into())).await.ok();
            ws.flush().await.ok();
            ws.close(None).await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let url = format!("ws://{addr}");
        let handle = tokio::spawn(async move { stream_book_at(&url, &sym(), tx).await });

        let got = rx.recv().await.expect("a book was emitted");
        match got {
            MarketData::Book(snap) => {
                // Probabilities used directly: best bid 0.52, best ask 0.55.
                assert_eq!(snap.best_bid().expect("a bid").price, Price(dec!(0.52)));
                assert_eq!(snap.best_ask().expect("an ask").price, Price(dec!(0.55)));
            }
            other => panic!("expected a Book, got {other:?}"),
        }

        let sub: serde_json::Value = serde_json::from_str(&sub_rx.await.unwrap()).unwrap();
        assert_eq!(sub["type"], "market");
        assert_eq!(sub["assets_ids"][0], TOKEN, "subscribe names the token");
        assert!(
            handle.await.unwrap().is_ok(),
            "a clean close ends the loop Ok"
        );
    }

    /// The trade loop (the MVP seam): a `book` frame becomes ONE synthesized
    /// `Tick` at the top-of-book mid (bid 0.52 / ask 0.55 → 0.535) with size 0,
    /// which the bar aggregation then turns into bars a bot can trade on.
    #[tokio::test]
    async fn stream_trades_at_emits_a_mid_price_tick() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let frame = book_frame().to_string();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.next().await; // read the subscribe frame
            ws.send(Message::Text(frame.into())).await.ok();
            ws.flush().await.ok();
            ws.close(None).await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let url = format!("ws://{addr}");
        let handle = tokio::spawn(async move { stream_trades_at(&url, &sym(), tx).await });

        let tick = rx.recv().await.expect("a tick was emitted");
        assert_eq!(
            tick.price,
            Price(dec!(0.535)),
            "mid of best bid 0.52 / ask 0.55"
        );
        assert_eq!(
            tick.size,
            Quantity(dec!(0)),
            "a book feed carries no traded quantity"
        );
        assert!(
            handle.await.unwrap().is_ok(),
            "a clean close ends the loop Ok"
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
        let err = stream_book_at(&url, &sym(), tx).await.unwrap_err();
        match err {
            Error::VenueUnavailable(msg) => {
                assert!(msg.contains("stream"), "names the stream stage: {msg}")
            }
            other => panic!("expected a stream error, got {other:?}"),
        }
    }

    /// When the consumer drops the receiver, the loop stops cleanly (`Ok`) rather
    /// than erroring — a gone consumer is a normal shutdown, not a fault.
    #[tokio::test]
    async fn stream_book_at_stops_when_the_receiver_is_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let frame = book_frame().to_string();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.next().await; // subscribe
            for _ in 0..100 {
                if ws.send(Message::Text(frame.clone().into())).await.is_err() {
                    break;
                }
            }
        });

        let (tx, rx) = test_mpsc::channel(1);
        drop(rx); // consumer is gone before the loop starts sending
        let url = format!("ws://{addr}");
        let res = stream_book_at(&url, &sym(), tx).await;
        assert!(
            res.is_ok(),
            "a dropped receiver is a clean stop, got {res:?}"
        );
    }

    /// A connect failure (nothing listening) is a named error, not a panic.
    #[tokio::test]
    async fn stream_book_at_reports_a_connect_failure() {
        let (tx, _rx) = test_mpsc::channel(1);
        let err = stream_book_at("ws://127.0.0.1:1", &sym(), tx)
            .await
            .unwrap_err();
        match err {
            Error::VenueUnavailable(msg) => {
                assert!(msg.contains("connect"), "names the connect stage: {msg}")
            }
            other => panic!("expected a connect failure, got {other:?}"),
        }
    }
}
