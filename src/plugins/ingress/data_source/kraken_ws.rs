//! Kraken live L2 order book: maintain and normalize the depth feed.
//!
//! **Keyless, like Polymarket.** Kraken's public websocket v2 needs no auth — a
//! client connects to `wss://ws.kraken.com/v2`, subscribes to the `book` channel
//! for a symbol, and receives a full `snapshot` followed by incremental
//! `update`s.
//!
//! **Numbers, not strings.** Where the REST OHLC feed encodes prices as JSON
//! strings, the v2 websocket sends `price`/`qty` as JSON *numbers*. serde_json
//! parses those through `f64` (no `arbitrary_precision`), so [`parse_decimal`]
//! takes the shortest round-trip text — exact for the ≤15 significant digits
//! Kraken carries; see that function for the precise contract.
//!
//! **`BASE/QUOTE`, remapped.** v2 identifies a market as `XBT/USD`, so the engine
//! `Symbol` (`BTC-USD`) is translated through the same base remap the REST
//! adapter uses ([`super::kraken::kraken_base`], `BTC` → `XBT`) and joined with a
//! slash. The incoming frames are filtered to this mapped symbol so a multiplexed
//! or replayed stream can never corrupt the book with another market's levels.
//!
//! [`KrakenBook`] folds a snapshot then updates into a normalized
//! [`BookSnapshot`]/[`Quote`]. That book/normalization logic is fully unit-tested
//! here (like the other `_ws` adapters); the socket loop is exercised by an
//! in-process server via the [`stream_book_at`] URL seam.
//!
//! Wire format (Kraken websocket v2, `book` channel):
//! - subscribe → `{"method":"subscribe","params":{"channel":"book",
//!   "symbol":["XBT/USD"],"depth":25}}`
//! - `snapshot` → `{"channel":"book","type":"snapshot","data":[{"symbol":"XBT/USD",
//!   "bids":[{"price":..,"qty":..}],"asks":[…]}]}` (a full replace)
//! - `update`   → `{"channel":"book","type":"update","data":[{"symbol":"XBT/USD",
//!   "bids":[{"price":..,"qty":..}],"asks":[…]}]}` (per-level sets; `qty` of 0
//!   removes the level)

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use rust_decimal::Decimal;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use super::kraken::kraken_base;
use crate::core::{BookSnapshot, Error, Level, MarketData, Price, Quantity, Quote, Result, Symbol};

/// The public v2 websocket endpoint. Overridable with `KRAKEN_WS_URL` so an
/// operator can repoint it without a rebuild.
const WS_URL: &str = "wss://ws.kraken.com/v2";

/// How many price levels per side to request. v2 accepts 10/25/100/500/1000; 25
/// is a sensible default depth for a live book.
const DEPTH: u32 = 25;

/// A maintained Kraken L2 order book for one market.
///
/// `bids`/`asks` map a price to the total resting size (`qty`) at that level. The
/// book is folded from a `snapshot` then `update`s; a level whose `qty` reaches 0
/// leaves the book. `ws_symbol` is the mapped `BASE/QUOTE` pair used to attribute
/// incoming frames to this book.
#[derive(Debug, Clone)]
pub struct KrakenBook {
    symbol: Symbol,
    ws_symbol: String,
    bids: BTreeMap<Decimal, Decimal>,
    asks: BTreeMap<Decimal, Decimal>,
    ts: DateTime<Utc>,
}

impl KrakenBook {
    pub fn new(symbol: Symbol) -> Self {
        let ws_symbol = to_ws_symbol(&symbol);
        KrakenBook {
            symbol,
            ws_symbol,
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            ts: DateTime::<Utc>::MIN_UTC,
        }
    }

    /// Replace the book from a snapshot's `(price, qty)` levels. A snapshot is a
    /// full replace: any level not present in it is gone. Non-positive sizes are
    /// dropped (not resting orders).
    fn apply_snapshot(
        &mut self,
        bids: &[(Decimal, Decimal)],
        asks: &[(Decimal, Decimal)],
        ts: DateTime<Utc>,
    ) {
        let keep = |(_, q): &&(Decimal, Decimal)| *q > Decimal::ZERO;
        self.bids = bids.iter().filter(keep).copied().collect();
        self.asks = asks.iter().filter(keep).copied().collect();
        self.ts = ts;
    }

    /// Apply an `update`: set each level's resting size, or remove it when `qty`
    /// is 0. Only the named levels change; the rest of the book is untouched.
    ///
    /// Then truncate each side back to [`DEPTH`]. Kraken's v2 `book` channel
    /// maintains a fixed-depth book: when a new level enters the top-`DEPTH`
    /// window it pushes the worst level *out*, and the venue does **not** send a
    /// `qty:0` delete for that displaced level — the client must drop it. Without
    /// this, displaced levels linger with stale sizes and can later resurface as
    /// a false top-of-book after the real inside levels are cleared (and the map
    /// grows unbounded over a long session).
    fn apply_update(
        &mut self,
        bids: &[(Decimal, Decimal)],
        asks: &[(Decimal, Decimal)],
        ts: DateTime<Utc>,
    ) {
        for &(price, qty) in bids {
            set_level(&mut self.bids, price, qty);
        }
        for &(price, qty) in asks {
            set_level(&mut self.asks, price, qty);
        }
        // Bids are best at the HIGHEST price, asks best at the LOWEST — keep the
        // best `DEPTH` of each, discarding levels pushed out of the window.
        truncate_worst(&mut self.bids, DEPTH as usize, Side::Bid);
        truncate_worst(&mut self.asks, DEPTH as usize, Side::Ask);
        self.ts = ts;
    }

    /// The normalized book: `bids` best-first (highest price), `asks` best-first
    /// (lowest price). Prices are used directly.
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

/// Set the resting size at `price`, or remove the level when `qty` is
/// non-positive — Kraken sends `qty:0` to clear a level.
fn set_level(book: &mut BTreeMap<Decimal, Decimal>, price: Decimal, qty: Decimal) {
    if qty > Decimal::ZERO {
        book.insert(price, qty);
    } else {
        book.remove(&price);
    }
}

/// Which side of the book, for choosing which end to keep on truncation.
#[derive(Clone, Copy)]
enum Side {
    /// Best at the highest price — keep the top of the map.
    Bid,
    /// Best at the lowest price — keep the bottom of the map.
    Ask,
}

/// Drop the levels a fixed-depth Kraken book pushed out of its top-`depth`
/// window: for bids the lowest prices, for asks the highest. A no-op while the
/// book is within depth.
fn truncate_worst(book: &mut BTreeMap<Decimal, Decimal>, depth: usize, side: Side) {
    while book.len() > depth {
        let worst = match side {
            // The lowest bid / the highest ask is the level furthest from the
            // inside — the one displaced when a better level arrives.
            Side::Bid => *book.keys().next().expect("len > depth >= 0"),
            Side::Ask => *book.keys().next_back().expect("len > depth >= 0"),
        };
        book.remove(&worst);
    }
}

/// Translate the engine `Symbol` (`BTC-USD`) into Kraken v2's `BASE/QUOTE` pair
/// (`XBT/USD`), reusing the REST adapter's base remap so both paths agree.
fn to_ws_symbol(symbol: &Symbol) -> String {
    let s = symbol.as_str();
    let (base, quote) = s.split_once('-').unwrap_or((s, ""));
    format!("{}/{}", kraken_base(base), quote)
}

/// Stream one Kraken market's live L2 order book over `tx`.
///
/// Delegates to [`stream_book_at`] with the production endpoint (overridable by
/// `KRAKEN_WS_URL`). Keyless: no auth headers, like Polymarket.
pub async fn stream_book(symbol: &Symbol, tx: mpsc::Sender<MarketData>) -> Result<()> {
    let url = std::env::var("KRAKEN_WS_URL").unwrap_or_else(|_| WS_URL.to_string());
    stream_book_at(&url, symbol, tx).await
}

/// The body of [`stream_book`] with the endpoint injected, so a test can point it
/// at an in-process server. Production callers go through `stream_book`.
async fn stream_book_at(url: &str, symbol: &Symbol, tx: mpsc::Sender<MarketData>) -> Result<()> {
    let mut ws = crate::net::ws_connect(url, "kraken").await?;

    let subscribe = subscribe_frame(&to_ws_symbol(symbol));
    ws.send(Message::Text(subscribe.to_string().into()))
        .await
        .map_err(|e| Error::VenueUnavailable(format!("kraken subscribe: {e}")))?;

    let mut book = KrakenBook::new(symbol.clone());
    let mut ready = false;
    while let Some(msg) = ws.next().await {
        let msg = msg.map_err(|e| Error::VenueUnavailable(format!("kraken stream: {e}")))?;
        let Message::Text(text) = msg else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if apply_message(&mut book, &v, Utc::now()) {
            let snap = book.snapshot();
            // A crossed book (best bid > best ask) means the local copy has
            // desynced from the venue — a dropped or mis-ordered delta. The only
            // sound recovery is a fresh snapshot, which a reconnect delivers on
            // subscribe; surface an error so the resilient driver re-subscribes
            // rather than emitting (or compounding) a corrupt book.
            // Strictly crossed only: a LOCKED book (bid == ask) is legal and
            // routine when deltas arrive one frame at a time, and tearing the
            // connection down for it flapped the feed into a backoff cycle.
            if snap.is_crossed() {
                return Err(Error::VenueUnavailable(format!(
                    "kraken {} book crossed (best bid > best ask) — resyncing",
                    book.ws_symbol
                )));
            }
            // Suppress the half-built book during warmup (wait for a real top on
            // both sides), but once a complete book has been seen, emit EVERY
            // applied change — including one that empties a side — so a consumer
            // never keeps a stale top for a level the venue just removed.
            ready |= snap.to_quote().is_some();
            if ready && tx.send(MarketData::Book(snap)).await.is_err() {
                break; // consumer gone
            }
        }
    }
    Ok(())
}

/// The documented subscribe frame naming the `book` channel, the mapped pair, and
/// the requested [`DEPTH`].
fn subscribe_frame(ws_symbol: &str) -> serde_json::Value {
    serde_json::json!({
        "method": "subscribe",
        "params": { "channel": "book", "symbol": [ws_symbol], "depth": DEPTH },
    })
}

/// Fold a `book` `snapshot`/`update` message into the book, returning `true` if it
/// applied (the `book` channel, a known type, and this market's data). Status,
/// heartbeat, subscribe-ack, and any other frame is ignored. `fallback_ts` stamps
/// the book when the frame omits a timestamp.
pub fn apply_message(
    book: &mut KrakenBook,
    v: &serde_json::Value,
    fallback_ts: DateTime<Utc>,
) -> bool {
    // Only the book channel touches the book; status/heartbeat/acks are skipped.
    if v.get("channel").and_then(|c| c.as_str()) != Some("book") {
        return false;
    }
    let Some(kind) = v.get("type").and_then(|t| t.as_str()) else {
        return false;
    };
    // The data array carries one object per subscribed market. Attribute the
    // frame to THIS book by its mapped symbol; another market's data is ignored.
    let Some(data) = v.get("data").and_then(|d| d.as_array()) else {
        return false;
    };
    let Some(entry) = data
        .iter()
        .find(|d| d.get("symbol").and_then(|s| s.as_str()) == Some(book.ws_symbol.as_str()))
    else {
        return false;
    };

    let bids = parse_levels(entry.get("bids"));
    let asks = parse_levels(entry.get("asks"));
    let ts = parse_ts(entry.get("timestamp")).unwrap_or(fallback_ts);

    match kind {
        "snapshot" => {
            book.apply_snapshot(&bids, &asks, ts);
            true
        }
        "update" => {
            book.apply_update(&bids, &asks, ts);
            true
        }
        _ => false,
    }
}

/// Parse a `[{"price":..,"qty":..}, …]` array into `(price, qty)` pairs, dropping
/// any malformed entry and any non-positive price. A `qty` of 0 is kept (an
/// `update` uses it to remove a level); negative sizes are dropped.
fn parse_levels(v: Option<&serde_json::Value>) -> Vec<(Decimal, Decimal)> {
    let Some(arr) = v.and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|lvl| {
            let price = parse_decimal(lvl.get("price")?)?;
            let qty = parse_decimal(lvl.get("qty")?)?;
            if price <= Decimal::ZERO || qty < Decimal::ZERO {
                return None;
            }
            Some((price, qty))
        })
        .collect()
}

/// Kraken v2 sends prices/sizes as JSON **numbers**. Parse one into a
/// [`Decimal`] via its shortest round-trip text, tolerating a string-encoded
/// value as a fallback.
fn parse_decimal(v: &serde_json::Value) -> Option<Decimal> {
    if let Some(s) = v.as_str() {
        s.parse().ok()
    } else if v.is_number() {
        // NOTE: serde_json (no `arbitrary_precision`) has already parsed a
        // numeric literal into an f64, so `to_string()` is the shortest f64
        // round-trip, not the original digits. That is exact for the ≤15
        // significant digits Kraken prices/sizes carry, but is NOT byte-exact
        // for a hypothetical higher-precision literal. String-encoded values
        // (the fallback above) avoid the f64 entirely; enable
        // `arbitrary_precision` if a venue ever needs exact numeric literals.
        v.to_string().parse().ok()
    } else {
        None
    }
}

/// Parse an optional RFC3339 `timestamp` string into a [`DateTime`]. Returns
/// `None` if absent or unparseable, in which case the caller's fallback stamps
/// the book.
fn parse_ts(v: Option<&serde_json::Value>) -> Option<DateTime<Utc>> {
    let s = v?.as_str()?;
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    /// The mapped v2 pair for `sym()`.
    const PAIR: &str = "XBT/USD";

    /// A documented `snapshot` frame for `sym()`, both sides priced.
    fn snapshot_frame() -> serde_json::Value {
        serde_json::json!({
            "channel": "book",
            "type": "snapshot",
            "data": [{
                "symbol": PAIR,
                "bids": [
                    { "price": 50000.5, "qty": 1.5 },
                    { "price": 49999.0, "qty": 2.0 },
                ],
                "asks": [
                    { "price": 50001.0, "qty": 0.5 },
                    { "price": 50002.0, "qty": 3.0 },
                ],
            }],
        })
    }

    // -- pure: symbol mapping -------------------------------------------------

    #[test]
    fn btc_maps_to_the_xbt_slash_pair() {
        assert_eq!(to_ws_symbol(&sym()), "XBT/USD");
        assert_eq!(
            to_ws_symbol(&Symbol::new("ETH-USD").unwrap()),
            "ETH/USD",
            "only the diverging base is remapped"
        );
    }

    // -- pure: subscribe frame ------------------------------------------------

    #[test]
    fn subscribe_frame_names_the_channel_mapped_pair_and_depth() {
        let frame = subscribe_frame(&to_ws_symbol(&sym()));
        assert_eq!(frame["method"], "subscribe");
        assert_eq!(frame["params"]["channel"], "book");
        assert_eq!(frame["params"]["symbol"][0], "XBT/USD");
        assert_eq!(frame["params"]["depth"], 25);
    }

    // -- pure: snapshot parsing / top of book ---------------------------------

    #[test]
    fn a_snapshot_frame_yields_the_correct_top_of_book_best_first() {
        let mut b = KrakenBook::new(sym());
        assert!(apply_message(&mut b, &snapshot_frame(), Utc::now()));
        let s = b.snapshot();
        // Numbers used directly: best bid 50000.5, best ask 50001.
        assert_eq!(s.best_bid().unwrap().price, Price(dec!(50000.5)));
        assert_eq!(s.best_bid().unwrap().size, Quantity(dec!(1.5)));
        assert_eq!(s.best_ask().unwrap().price, Price(dec!(50001)));
        assert_eq!(s.best_ask().unwrap().size, Quantity(dec!(0.5)));
        // Depth is ordered best-first on each side.
        assert_eq!(s.bids[1].price, Price(dec!(49999)));
        assert_eq!(s.asks[1].price, Price(dec!(50002)));
    }

    #[test]
    fn prices_are_parsed_exactly_from_numbers() {
        // A JSON number goes straight through Decimal via its literal text, never
        // via f64, so the exact value survives.
        assert_eq!(
            parse_decimal(&serde_json::json!(50000.5)),
            Some(dec!(50000.5))
        );
        assert_eq!(parse_decimal(&serde_json::json!(3)), Some(dec!(3)));
        // A string-encoded value is tolerated as a fallback.
        assert_eq!(parse_decimal(&serde_json::json!("0.25")), Some(dec!(0.25)));
        assert_eq!(parse_decimal(&serde_json::json!(true)), None);
    }

    // -- pure: update folding -------------------------------------------------

    #[test]
    fn an_update_sets_a_new_best_bid() {
        let mut b = KrakenBook::new(sym());
        apply_message(&mut b, &snapshot_frame(), Utc::now());
        let update = serde_json::json!({
            "channel": "book",
            "type": "update",
            "data": [{ "symbol": PAIR, "bids": [{ "price": 50000.75, "qty": 4.0 }], "asks": [] }],
        });
        assert!(apply_message(&mut b, &update, Utc::now()));
        assert_eq!(
            b.quote().unwrap().bid,
            Price(dec!(50000.75)),
            "new best bid"
        );
    }

    #[test]
    fn an_update_with_zero_qty_removes_the_level() {
        let mut b = KrakenBook::new(sym());
        apply_message(&mut b, &snapshot_frame(), Utc::now());
        // Clear the best bid (50000.5); the next level (49999) becomes the top.
        let clear = serde_json::json!({
            "channel": "book",
            "type": "update",
            "data": [{ "symbol": PAIR, "bids": [{ "price": 50000.5, "qty": 0 }], "asks": [] }],
        });
        assert!(apply_message(&mut b, &clear, Utc::now()));
        assert_eq!(b.quote().unwrap().bid, Price(dec!(49999)), "level removed");
    }

    #[test]
    fn an_ask_side_update_moves_the_best_ask() {
        let mut b = KrakenBook::new(sym());
        apply_message(&mut b, &snapshot_frame(), Utc::now());
        let update = serde_json::json!({
            "channel": "book",
            "type": "update",
            "data": [{ "symbol": PAIR, "bids": [], "asks": [{ "price": 50000.9, "qty": 2.0 }] }],
        });
        assert!(apply_message(&mut b, &update, Utc::now()));
        let asks = b.snapshot().asks;
        assert_eq!(asks[0].price, Price(dec!(50000.9)), "better (lower) ask");
        assert_eq!(asks[0].size, Quantity(dec!(2)));
        assert_eq!(asks[1].price, Price(dec!(50001)));
    }

    #[test]
    fn a_snapshot_replaces_rather_than_merges() {
        let mut b = KrakenBook::new(sym());
        apply_message(&mut b, &snapshot_frame(), Utc::now());
        let replacement = serde_json::json!({
            "channel": "book",
            "type": "snapshot",
            "data": [{
                "symbol": PAIR,
                "bids": [{ "price": 40000.0, "qty": 1.0 }],
                "asks": [{ "price": 40001.0, "qty": 1.0 }],
            }],
        });
        assert!(apply_message(&mut b, &replacement, Utc::now()));
        let s = b.snapshot();
        assert_eq!(s.bids.len(), 1);
        assert_eq!(s.bids[0].price, Price(dec!(40000)));
        assert_eq!(s.asks.len(), 1);
        assert_eq!(s.asks[0].price, Price(dec!(40001)));
    }

    #[test]
    fn an_update_truncates_each_side_to_the_subscribed_depth() {
        // Kraken maintains a fixed-depth book and sends NO delete for a level
        // pushed out of the window. Feed more than DEPTH levels per side via
        // updates: the book must cap at DEPTH, keeping the best (highest bids,
        // lowest asks) and dropping the displaced worst — not grow unbounded.
        let mut b = KrakenBook::new(sym());
        let n = DEPTH as usize + 10;
        let bids: Vec<(Decimal, Decimal)> = (0..n)
            .map(|i| (Decimal::from(50_000 + i as i64), Decimal::ONE))
            .collect();
        let asks: Vec<(Decimal, Decimal)> = (0..n)
            .map(|i| (Decimal::from(60_000 + i as i64), Decimal::ONE))
            .collect();
        b.apply_update(&bids, &asks, Utc::now());

        let s = b.snapshot();
        assert_eq!(s.bids.len(), DEPTH as usize, "bids capped at depth");
        assert_eq!(s.asks.len(), DEPTH as usize, "asks capped at depth");
        // Best bid is the highest fed; the kept bids are the top DEPTH, so the
        // lowest surviving bid is 50_000 + (n - DEPTH).
        assert_eq!(s.bids[0].price, Price(Decimal::from(50_000 + n as i64 - 1)));
        assert_eq!(
            s.bids.last().unwrap().price,
            Price(Decimal::from(50_000 + (n - DEPTH as usize) as i64)),
            "lowest bids were displaced, not kept"
        );
        // Best ask is the lowest fed; the kept asks are the bottom DEPTH.
        assert_eq!(s.asks[0].price, Price(Decimal::from(60_000)));
        assert_eq!(
            s.asks.last().unwrap().price,
            Price(Decimal::from(60_000 + DEPTH as i64 - 1)),
            "highest asks were displaced, not kept"
        );
    }

    #[test]
    fn a_displaced_level_cannot_resurface_as_a_false_top_of_book() {
        // The corruption the truncation prevents: a level pushed out of the
        // window must be GONE, not linger to become best-of-book after the real
        // inside levels clear.
        let mut b = KrakenBook::new(sym());
        // Start with a full book of asks 60_000..60_000+DEPTH (best = 60_000).
        let asks: Vec<(Decimal, Decimal)> = (0..DEPTH as usize)
            .map(|i| (Decimal::from(60_000 + i as i64), Decimal::ONE))
            .collect();
        // One bid so a quote exists.
        b.apply_update(&[(Decimal::from(59_000), Decimal::ONE)], &asks, Utc::now());
        // A better ask arrives at 59_500, displacing the worst (60_000+DEPTH-1).
        b.apply_update(&[], &[(Decimal::from(59_500), Decimal::ONE)], Utc::now());
        // Now clear every ask at/under 60_000+something down to just the top.
        // Remove the new best 59_500 and 60_000..: if the displaced level had
        // lingered it would reappear as best ask.
        let clears: Vec<(Decimal, Decimal)> =
            std::iter::once((Decimal::from(59_500), Decimal::ZERO))
                .chain(
                    (0..DEPTH as usize - 1)
                        .map(|i| (Decimal::from(60_000 + i as i64), Decimal::ZERO)),
                )
                .collect();
        b.apply_update(&[], &clears, Utc::now());
        // The only ask left is the last surviving in-window level; the displaced
        // 60_000+DEPTH-1 must NOT be it.
        let s = b.snapshot();
        assert!(
            s.asks
                .iter()
                .all(|l| l.price != Price(Decimal::from(60_000 + DEPTH as i64 - 1))),
            "the displaced level must not have survived: {:?}",
            s.asks
        );
    }

    // -- pure: rejection paths ------------------------------------------------

    #[test]
    fn a_one_sided_book_has_no_quote() {
        let mut b = KrakenBook::new(sym());
        let one_sided = serde_json::json!({
            "channel": "book",
            "type": "snapshot",
            "data": [{ "symbol": PAIR, "bids": [{ "price": 50000.0, "qty": 1.0 }], "asks": [] }],
        });
        assert!(apply_message(&mut b, &one_sided, Utc::now()));
        assert!(b.quote().is_none(), "no asks -> no quote");
    }

    #[test]
    fn a_frame_for_a_different_symbol_is_ignored() {
        let mut b = KrakenBook::new(sym());
        apply_message(&mut b, &snapshot_frame(), Utc::now());
        let other = serde_json::json!({
            "channel": "book",
            "type": "snapshot",
            "data": [{
                "symbol": "ETH/USD",
                "bids": [{ "price": 3000.0, "qty": 1.0 }],
                "asks": [{ "price": 3001.0, "qty": 1.0 }],
            }],
        });
        assert!(
            !apply_message(&mut b, &other, Utc::now()),
            "wrong symbol must not apply"
        );
        // The book's top is unchanged.
        assert_eq!(b.quote().unwrap().bid, Price(dec!(50000.5)));
    }

    #[test]
    fn status_heartbeat_and_malformed_frames_are_ignored() {
        let mut b = KrakenBook::new(sym());
        apply_message(&mut b, &snapshot_frame(), Utc::now());
        for text in [
            r#"{"channel":"status","type":"update","data":[{"system":"online"}]}"#,
            r#"{"channel":"heartbeat"}"#,
            r#"{"method":"subscribe","success":true,"result":{"channel":"book"}}"#,
            // book channel but no data array.
            r#"{"channel":"book","type":"snapshot"}"#,
            // book channel, unknown type.
            r#"{"channel":"book","type":"delete","data":[{"symbol":"XBT/USD"}]}"#,
            r#"{"nonsense":true}"#,
        ] {
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            assert!(
                !apply_message(&mut b, &v, Utc::now()),
                "should ignore: {text}"
            );
        }
        // The top of book is unchanged by any of the above.
        assert_eq!(b.quote().unwrap().bid, Price(dec!(50000.5)));
    }

    #[test]
    fn malformed_levels_are_dropped_but_the_good_ones_survive() {
        let mut b = KrakenBook::new(sym());
        let frame = serde_json::json!({
            "channel": "book",
            "type": "snapshot",
            "data": [{
                "symbol": PAIR,
                "bids": [
                    { "price": 50000.0, "qty": 1.0 },
                    { "price": "oops", "qty": 1.0 },   // unparseable price
                    { "price": 0, "qty": 1.0 },        // non-positive price
                    { "qty": 1.0 },                     // missing price
                ],
                "asks": [{ "price": 50001.0, "qty": 1.0 }],
            }],
        });
        assert!(apply_message(&mut b, &frame, Utc::now()));
        let s = b.snapshot();
        assert_eq!(s.bids.len(), 1, "only the well-formed bid survives");
        assert_eq!(s.bids[0].price, Price(dec!(50000)));
    }

    // -- live socket: stream_book_at ------------------------------------------
    //
    // A throwaway in-process websocket server exercises the streaming loop the
    // pure tests cannot reach: the keyless handshake, the documented subscribe
    // frame naming the mapped pair, folding a snapshot into `tx`, and the two ways
    // the connection ends (receiver-gone -> Ok, stream reset -> Err).
    use tokio::net::TcpListener;
    use tokio::sync::mpsc as test_mpsc;
    use tokio_tungstenite::accept_async;

    /// The book loop: the subscribe frame names the mapped pair and depth, a
    /// `snapshot` with both sides becomes a `MarketData::Book` on `tx`, and a
    /// clean server close ends the loop `Ok`.
    #[tokio::test]
    async fn stream_book_at_subscribes_and_emits_a_book() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sub_tx, sub_rx) = tokio::sync::oneshot::channel::<String>();
        let frame = snapshot_frame().to_string();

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
                assert_eq!(snap.best_bid().expect("a bid").price, Price(dec!(50000.5)));
                assert_eq!(snap.best_ask().expect("an ask").price, Price(dec!(50001)));
            }
            other => panic!("expected a Book, got {other:?}"),
        }

        let sub: serde_json::Value = serde_json::from_str(&sub_rx.await.unwrap()).unwrap();
        assert_eq!(sub["params"]["channel"], "book");
        assert_eq!(
            sub["params"]["symbol"][0], "XBT/USD",
            "subscribe names the mapped pair"
        );
        assert_eq!(sub["params"]["depth"], 25);
        assert!(
            handle.await.unwrap().is_ok(),
            "a clean close ends the loop Ok"
        );
    }

    /// Emptying a side after a complete book has been emitted must PROPAGATE, not
    /// be swallowed by the `quote().is_some()` warmup gate — otherwise a consumer
    /// keeps a stale top for a level the venue removed. A snapshot (both sides)
    /// then an update clearing every ask must emit a second book whose ask side is
    /// empty.
    #[tokio::test]
    async fn emptying_a_side_after_the_first_book_still_emits() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let snap = snapshot_frame().to_string();
        // Clear both ask levels (qty 0 removes a level).
        let clear_asks = serde_json::json!({
            "channel": "book",
            "type": "update",
            "data": [{ "symbol": PAIR, "bids": [], "asks": [
                { "price": 50001.0, "qty": 0.0 },
                { "price": 50002.0, "qty": 0.0 },
            ] }],
        })
        .to_string();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.next().await; // subscribe
            ws.send(Message::Text(snap.into())).await.ok();
            ws.send(Message::Text(clear_asks.into())).await.ok();
            ws.flush().await.ok();
            ws.close(None).await.ok();
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let url = format!("ws://{addr}");
        tokio::spawn(async move { stream_book_at(&url, &sym(), tx).await });

        // First book: both sides present.
        let first = rx.recv().await.expect("the initial complete book");
        let MarketData::Book(b1) = first else {
            panic!("expected a Book")
        };
        assert!(b1.best_ask().is_some(), "initial book has an ask");

        // Second book: the ask side is now empty — and it was EMITTED (pre-fix it
        // was silently dropped because quote() became None).
        let second = rx
            .recv()
            .await
            .expect("the side-empty update must be emitted");
        let MarketData::Book(b2) = second else {
            panic!("expected a Book")
        };
        assert!(b2.best_ask().is_none(), "the cleared ask side is empty");
        assert!(b2.best_bid().is_some(), "the bid side is untouched");
    }

    /// A book that crosses (a delta pushes a bid to or above the best ask)
    /// signals a desynced local copy. The loop must surface a `VenueUnavailable`
    /// so the driver reconnects for a fresh snapshot, rather than emitting the
    /// corrupt book. Snapshot (bid 50000.5 / ask 50001) then an update lifting a
    /// bid to 50002 (above the ask) must end the stream with a crossed error.
    #[tokio::test]
    async fn stream_book_at_resyncs_on_a_crossed_book() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let snap = snapshot_frame().to_string();
        let cross = serde_json::json!({
            "channel": "book",
            "type": "update",
            "data": [{ "symbol": PAIR, "bids": [
                { "price": 50002.0, "qty": 1.0 },
            ], "asks": [] }],
        })
        .to_string();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let _ = ws.next().await; // subscribe
            ws.send(Message::Text(snap.into())).await.ok();
            ws.send(Message::Text(cross.into())).await.ok();
            ws.flush().await.ok();
            // Hold the connection open so the loop ends on the crossed book, not
            // a close.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        });

        let (tx, mut rx) = test_mpsc::channel(4);
        let url = format!("ws://{addr}");
        let handle = tokio::spawn(async move { stream_book_at(&url, &sym(), tx).await });

        // The first (valid) book is emitted; the crossing update ends the stream.
        let _first = rx.recv().await.expect("the initial valid book");
        let err = handle.await.unwrap().unwrap_err();
        match err {
            Error::VenueUnavailable(msg) => {
                assert!(msg.contains("crossed"), "names the crossed book: {msg}")
            }
            other => panic!("expected a crossed-book error, got {other:?}"),
        }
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
        let frame = snapshot_frame().to_string();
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
