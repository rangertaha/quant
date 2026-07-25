//! Market-data shapes beyond the trade tick: L1 quotes, L2 depth, L3 orders.
//!
//! Today the system is trade-tick + OHLC-bar only (`event::Tick`, `types::Bar`).
//! These are the shapes for the three standard depth levels, modelled equally so
//! a venue can serve whichever it exposes:
//!
//! - **L1 — [`Quote`]**: best bid/ask and their sizes (top of book).
//! - **L2 — [`BookSnapshot`]** of aggregated [`Level`]s per side, plus
//!   incremental [`BookDelta`]s.
//! - **L3 — [`BookDelta`]** order-by-order (add/change/remove keyed by the
//!   venue's order id); the highest-volume shape.
//!
//! These are a **real-time feed** — for display, alert evaluation, and (later)
//! execution — deliberately *separate from* the ordered decision `Event` stream
//! (`Bar`/`Order`/`Signal`), so the deterministic engine is unaffected. See
//! docs/planning/market-data-levels.md.

use serde::{Deserialize, Serialize};

use crate::core::event::Tick;
use crate::core::{Price, Quantity, Symbol};
use chrono::{DateTime, Utc};

/// A depth level a venue can serve. A `DataSource` advertises the ones it
/// streams (`supported_levels`), so a caller never asks for depth a venue
/// cannot provide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarketDataLevel {
    /// Top of book: best bid/ask.
    L1,
    /// Aggregated depth: size per price level.
    L2,
    /// Order-by-order: individual resting orders.
    L3,
}

impl MarketDataLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            MarketDataLevel::L1 => "l1",
            MarketDataLevel::L2 => "l2",
            MarketDataLevel::L3 => "l3",
        }
    }
}

impl std::fmt::Display for MarketDataLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which side of the book a level or order sits on. Distinct from an order's
/// `Side` (Buy/Sell): a book has resting bids and asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BookSide {
    Bid,
    Ask,
}

/// **L1.** The best bid and ask, with the size resting at each.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Quote {
    pub ts: DateTime<Utc>,
    pub symbol: Symbol,
    pub bid: Price,
    pub bid_size: Quantity,
    pub ask: Price,
    pub ask_size: Quantity,
}

impl Quote {
    /// Midpoint `(bid + ask) / 2` — the usual mark for a quoted instrument.
    pub fn mid(&self) -> Price {
        // CHECKED. `Decimal`'s operators PANIC on overflow, and both operands
        // come from a venue response — two near-`Decimal::MAX` quotes made this
        // abort inside an HTTP handler. Halving each side first keeps the sum
        // representable for any pair of valid prices, and the checked fallback
        // means even a pathological pair degrades to a value rather than
        // killing the process. A panic here takes the server down; a bounded
        // answer does not.
        let two = rust_decimal::Decimal::TWO;
        match self.bid.0.checked_add(self.ask.0) {
            Some(sum) => Price(sum / two),
            // Unrepresentable sum: average the halves instead — and check that
            // too, since halving rounds and `MAX/2 + MAX/2` can itself exceed
            // `MAX`. Saturating is the last resort: a number, not an abort.
            None => Price(
                (self.bid.0 / two)
                    .checked_add(self.ask.0 / two)
                    .unwrap_or(rust_decimal::Decimal::MAX),
            ),
        }
    }

    /// `ask - bid`. Negative only for a crossed book (see [`is_crossed`]).
    ///
    /// [`is_crossed`]: Self::is_crossed
    pub fn spread(&self) -> Price {
        // Checked for the same reason as `mid`: both operands are venue data,
        // and a subtraction that overflows would abort the caller.
        Price(
            self.ask
                .0
                .checked_sub(self.bid.0)
                .unwrap_or(rust_decimal::Decimal::MAX),
        )
    }

    /// A **crossed** book: `bid > ask`. Genuinely impossible in a consistent
    /// book — it means the data is wrong (a dropped or mis-ordered delta), so a
    /// feed should resync rather than mark a mid outside the spread.
    ///
    /// A *locked* book (`bid == ask`) is NOT crossed: it is legal, common on
    /// thin or fast markets, and usually momentary. Conflating the two made
    /// feeds tear down a healthy connection — see [`is_locked`].
    ///
    /// [`is_locked`]: Self::is_locked
    pub fn is_crossed(&self) -> bool {
        self.bid.0 > self.ask.0
    }

    /// A **locked** book: `bid == ask`. Legal and transient; worth noticing
    /// (a mid is still well defined) but never a reason to drop a feed.
    pub fn is_locked(&self) -> bool {
        self.bid.0 == self.ask.0
    }
}

/// One aggregated price level in an L2 book: total size resting at `price`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Level {
    pub price: Price,
    pub size: Quantity,
}

/// **L2.** A depth snapshot: aggregated size per price level on each side.
///
/// `bids` are ordered best-first (descending price), `asks` best-first
/// (ascending price) — the venue's own ordering, preserved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookSnapshot {
    pub ts: DateTime<Utc>,
    pub symbol: Symbol,
    pub bids: Vec<Level>,
    pub asks: Vec<Level>,
}

impl BookSnapshot {
    /// Best (highest) bid level, if any.
    pub fn best_bid(&self) -> Option<&Level> {
        self.bids.first()
    }

    /// Best (lowest) ask level, if any.
    pub fn best_ask(&self) -> Option<&Level> {
        self.asks.first()
    }

    /// A crossed (or locked) book: the best bid is at or above the best ask.
    /// `false` for a one-sided or empty book (nothing to cross). Consistent with
    /// [`Quote::is_crossed`]; a crossed L2 book signals a desynced or corrupt
    /// local copy (a dropped delta, a mis-applied snapshot) — the maintainer
    /// should resync (re-snapshot) rather than trust it.
    pub fn is_crossed(&self) -> bool {
        match (self.best_bid(), self.best_ask()) {
            (Some(bid), Some(ask)) => bid.price.0 > ask.price.0,
            _ => false,
        }
    }

    /// A **locked** book: best bid == best ask. Legal and transient — applying
    /// deltas one frame at a time produces it routinely (the frame adding a bid
    /// at the ask arrives before the frame removing that ask), so treating it
    /// as a desync flaps the feed for no reason.
    pub fn is_locked(&self) -> bool {
        match (self.best_bid(), self.best_ask()) {
            (Some(bid), Some(ask)) => bid.price.0 == ask.price.0,
            _ => false,
        }
    }

    /// Collapse the top of book into an L1 [`Quote`]. `None` if either side is
    /// empty — a one-sided book has no quote.
    pub fn to_quote(&self) -> Option<Quote> {
        let (bid, ask) = (self.best_bid()?, self.best_ask()?);
        Some(Quote {
            ts: self.ts,
            symbol: self.symbol.clone(),
            bid: bid.price,
            bid_size: bid.size,
            ask: ask.price,
            ask_size: ask.size,
        })
    }
}

/// An order-book change — **L3** order-by-order, and the incremental form of
/// **L2**. Keyed by the venue's order id so a stream of these maintains a book.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookDelta {
    pub ts: DateTime<Utc>,
    pub symbol: Symbol,
    pub action: BookAction,
}

/// The change a [`BookDelta`] carries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum BookAction {
    /// A new resting order enters the book.
    Add {
        order_id: String,
        side: BookSide,
        price: Price,
        size: Quantity,
    },
    /// An existing order's remaining size changes (partial fill / amend).
    Change { order_id: String, size: Quantity },
    /// An order leaves the book (filled or cancelled).
    Remove { order_id: String },
}

/// The unified live market-data item — every shape a feed can carry, so one
/// stream / store can handle trades, quotes, and book updates together. The
/// wired live paths still stream the concrete shape (a `Quote` feed like the
/// `Tick` feed); this enum is the model storage and a consolidated stream fold
/// over.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum MarketData {
    Trade(Tick),
    Quote(Quote),
    Book(BookSnapshot),
    Delta(BookDelta),
}

impl MarketData {
    /// The event time of the underlying shape.
    pub fn ts(&self) -> DateTime<Utc> {
        match self {
            MarketData::Trade(t) => t.ts,
            MarketData::Quote(q) => q.ts,
            MarketData::Book(b) => b.ts,
            MarketData::Delta(d) => d.ts,
        }
    }

    /// The instrument the item is for.
    pub fn symbol(&self) -> &Symbol {
        match self {
            MarketData::Trade(t) => &t.symbol,
            MarketData::Quote(q) => &q.symbol,
            MarketData::Book(b) => &b.symbol,
            MarketData::Delta(d) => &d.symbol,
        }
    }
}

impl From<Tick> for MarketData {
    fn from(t: Tick) -> Self {
        MarketData::Trade(t)
    }
}
impl From<Quote> for MarketData {
    fn from(q: Quote) -> Self {
        MarketData::Quote(q)
    }
}
impl From<BookSnapshot> for MarketData {
    fn from(b: BookSnapshot) -> Self {
        MarketData::Book(b)
    }
}
impl From<BookDelta> for MarketData {
    fn from(d: BookDelta) -> Self {
        MarketData::Delta(d)
    }
}

#[cfg(test)]
mod tests {
    /// Both operands come from a venue. `Decimal`'s operators PANIC on
    /// overflow, so two extreme quotes aborted the caller — and one caller is
    /// an HTTP handler, so a hostile or merely buggy venue could take the
    /// server down by quoting large numbers.
    #[test]
    fn an_extreme_quote_does_not_panic_the_process() {
        let q = Quote {
            ts: chrono::Utc::now(),
            symbol: Symbol::new("TEST-USD").unwrap(),
            bid: Price(rust_decimal::Decimal::MAX),
            ask: Price(rust_decimal::Decimal::MAX),
            bid_size: Quantity(dec!(1)),
            ask_size: Quantity(dec!(1)),
        };
        // The point is that these RETURN. The values are degraded, not exact —
        // that is the correct trade against aborting the process.
        let _ = q.mid();
        let _ = q.spread();

        // And the ordinary case is unchanged: halving must not lose precision
        // for prices anyone actually trades.
        let ok = Quote {
            ts: chrono::Utc::now(),
            symbol: Symbol::new("TEST-USD").unwrap(),
            bid: Price(dec!(100.25)),
            ask: Price(dec!(100.75)),
            bid_size: Quantity(dec!(1)),
            ask_size: Quantity(dec!(1)),
        };
        assert_eq!(ok.mid(), Price(dec!(100.5)));
        assert_eq!(ok.spread(), Price(dec!(0.5)));
    }

    use super::*;
    use chrono::TimeZone;
    use rust_decimal_macros::dec;

    fn ts() -> DateTime<Utc> {
        Utc.timestamp_opt(1_704_117_600, 0).unwrap()
    }
    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    fn quote(bid: rust_decimal::Decimal, ask: rust_decimal::Decimal) -> Quote {
        Quote {
            ts: ts(),
            symbol: sym(),
            bid: Price(bid),
            bid_size: Quantity(dec!(1)),
            ask: Price(ask),
            ask_size: Quantity(dec!(1)),
        }
    }

    #[test]
    fn quote_mid_and_spread() {
        let q = quote(dec!(100), dec!(102));
        assert_eq!(q.mid(), Price(dec!(101)));
        assert_eq!(q.spread(), Price(dec!(2)));
        assert!(!q.is_crossed());
    }

    #[test]
    fn a_crossed_book_is_distinguished_from_a_locked_one() {
        // Crossed: impossible, the data is wrong.
        assert!(quote(dec!(102), dec!(100)).is_crossed());
        assert!(!quote(dec!(102), dec!(100)).is_locked());
        // Locked: legal and transient. It must NOT read as crossed, or a feed
        // tears down a healthy connection on an ordinary market state.
        assert!(quote(dec!(100), dec!(100)).is_locked());
        assert!(
            !quote(dec!(100), dec!(100)).is_crossed(),
            "locked is not crossed"
        );
        // Normal.
        assert!(!quote(dec!(100), dec!(101)).is_crossed());
        assert!(!quote(dec!(100), dec!(101)).is_locked());
    }

    #[test]
    fn book_top_collapses_to_a_quote() {
        let book = BookSnapshot {
            ts: ts(),
            symbol: sym(),
            bids: vec![
                Level {
                    price: Price(dec!(100)),
                    size: Quantity(dec!(2)),
                },
                Level {
                    price: Price(dec!(99)),
                    size: Quantity(dec!(5)),
                },
            ],
            asks: vec![
                Level {
                    price: Price(dec!(101)),
                    size: Quantity(dec!(3)),
                },
                Level {
                    price: Price(dec!(102)),
                    size: Quantity(dec!(4)),
                },
            ],
        };
        let q = book.to_quote().unwrap();
        assert_eq!(q.bid, Price(dec!(100)));
        assert_eq!(q.bid_size, Quantity(dec!(2)));
        assert_eq!(q.ask, Price(dec!(101)));
        assert_eq!(q.mid(), Price(dec!(100.5)));
    }

    #[test]
    fn a_one_sided_book_has_no_quote() {
        let book = BookSnapshot {
            ts: ts(),
            symbol: sym(),
            bids: vec![Level {
                price: Price(dec!(100)),
                size: Quantity(dec!(1)),
            }],
            asks: vec![],
        };
        assert!(book.to_quote().is_none());
    }

    fn book(best_bid: rust_decimal::Decimal, best_ask: rust_decimal::Decimal) -> BookSnapshot {
        let lvl = |p| Level {
            price: Price(p),
            size: Quantity(dec!(1)),
        };
        BookSnapshot {
            ts: ts(),
            symbol: sym(),
            bids: vec![lvl(best_bid)],
            asks: vec![lvl(best_ask)],
        }
    }

    /// The distinction is not academic: two live feeds treated `bid >= ask` as
    /// a fatal desync and dropped the connection, so an ordinary locked book —
    /// which applying deltas one frame at a time produces routinely — flapped
    /// the feed into a reconnect/backoff cycle. Only a STRICT cross is a desync.
    #[test]
    fn a_locked_book_still_yields_a_usable_quote() {
        let locked = book(dec!(100), dec!(100));
        assert!(locked.is_locked() && !locked.is_crossed());
        let q = locked
            .to_quote()
            .expect("a locked book still has both sides");
        assert_eq!(q.mid(), Price(dec!(100)), "the mid is well defined");
        assert_eq!(
            q.spread(),
            Price(dec!(0)),
            "a zero spread, not a negative one"
        );
    }

    #[test]
    fn a_crossed_book_is_distinguished_from_a_locked_book() {
        assert!(!book(dec!(100), dec!(101)).is_crossed(), "normal book");
        assert!(book(dec!(101), dec!(100)).is_crossed(), "crossed");
        assert!(
            !book(dec!(100), dec!(100)).is_crossed(),
            "locked is legal, not a desync"
        );
        assert!(book(dec!(100), dec!(100)).is_locked(), "locked is detected");
        // A book missing a side cannot be crossed.
        let one_sided = BookSnapshot {
            asks: vec![],
            ..book(dec!(100), dec!(101))
        };
        assert!(!one_sided.is_crossed());
    }

    #[test]
    fn market_data_reports_ts_and_symbol_for_every_shape() {
        let items = [
            MarketData::from(Tick {
                ts: ts(),
                symbol: sym(),
                price: Price(dec!(100)),
                size: Quantity(dec!(1)),
            }),
            MarketData::from(quote(dec!(100), dec!(101))),
            MarketData::from(BookDelta {
                ts: ts(),
                symbol: sym(),
                action: BookAction::Remove {
                    order_id: "x".into(),
                },
            }),
        ];
        for item in items {
            assert_eq!(item.ts(), ts());
            assert_eq!(item.symbol(), &sym());
        }
    }

    #[test]
    fn levels_serialize_and_round_trip() {
        let md = MarketData::from(quote(dec!(100), dec!(101)));
        let json = serde_json::to_string(&md).unwrap();
        assert_eq!(serde_json::from_str::<MarketData>(&json).unwrap(), md);
        assert_eq!(MarketDataLevel::L2.as_str(), "l2");
    }
}
