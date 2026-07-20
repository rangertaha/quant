//! Symbol catalogue + search over what the on-disk `Catalog` has backfilled.
//!
//! The dashboard's symbol search needs to know which instruments actually have
//! data — offering a symbol with an empty catalogue would draw a blank chart.
//! So the source of truth here is the catalogue itself: enumeration and search
//! run over `Catalog::series()`, the distinct `(venue, symbol, timeframe)`
//! series present on disk. That is a cheap directory walk — no Parquet is read —
//! so both endpoints stay fast enough to hit on every keystroke.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::core::{Result, Venue};
use crate::data::Catalog;

/// One catalogued instrument: a `(symbol, venue)` pair and the timeframes it has
/// been backfilled at. Cheap to build — the timeframes come from the directory
/// layout, not from reading any bars.
#[derive(Debug, Clone, Serialize)]
pub struct SymbolEntry {
    pub symbol: String,
    pub venue: String,
    /// Available timeframes for this instrument, ascending (e.g. `["1m","1h"]`).
    pub timeframes: Vec<String>,
}

/// Every catalogued instrument, optionally filtered to one venue.
///
/// Collapses the catalogue's per-timeframe series into one row per
/// `(symbol, venue)`, gathering the timeframes each has. Rows are ordered by
/// symbol then venue, so the listing is stable.
pub async fn catalogue(catalog: &Catalog, venue: Option<Venue>) -> Result<Vec<SymbolEntry>> {
    let mut by_key: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for (v, sym, tf) in catalog.series().await? {
        if let Some(want) = venue {
            if v != want {
                continue;
            }
        }
        by_key
            .entry((sym.as_str().to_string(), v.as_str().to_string()))
            .or_default()
            .push(tf.as_str().to_string());
    }
    Ok(by_key
        .into_iter()
        .map(|((symbol, venue), mut timeframes)| {
            timeframes.dedup();
            SymbolEntry {
                symbol,
                venue,
                timeframes,
            }
        })
        .collect())
}

/// Case-insensitive substring search over the catalogued symbols, best match
/// first, capped at `limit`.
///
/// An empty query returns the head of the full catalogue (so the UI can show
/// "what's available" before the user types). A non-empty query keeps the
/// instruments whose symbol contains it, ranked exact < prefix < substring, then
/// by match position, then shortest symbol — the intuitive order for a
/// type-ahead.
pub async fn search(
    catalog: &Catalog,
    query: &str,
    venue: Option<Venue>,
    limit: usize,
) -> Result<Vec<SymbolEntry>> {
    let entries = catalogue(catalog, venue).await?;
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        let mut entries = entries;
        entries.truncate(limit);
        return Ok(entries);
    }

    let mut scored: Vec<(u8, usize, SymbolEntry)> = entries
        .into_iter()
        .filter_map(|e| {
            let hay = e.symbol.to_lowercase();
            hay.find(&q).map(|pos| {
                let rank = if hay == q {
                    0
                } else if pos == 0 {
                    1
                } else {
                    2
                };
                (rank, pos, e)
            })
        })
        .collect();
    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then(a.2.symbol.len().cmp(&b.2.symbol.len()))
            .then(a.2.symbol.cmp(&b.2.symbol))
    });
    Ok(scored.into_iter().take(limit).map(|(_, _, e)| e).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Bar, Price, Quantity, Symbol, Timeframe};
    use chrono::{TimeZone, Utc};
    use rust_decimal::Decimal;

    fn bar(venue: Venue, symbol: &str, tf: Timeframe) -> Bar {
        Bar::new(
            venue,
            Symbol::new(symbol).unwrap(),
            tf,
            Utc.timestamp_opt(1_704_067_200, 0).unwrap(),
            Price(Decimal::from(100)),
            Price(Decimal::from(110)),
            Price(Decimal::from(90)),
            Price(Decimal::from(105)),
            Quantity(Decimal::from(1)),
        )
    }

    async fn seeded() -> (tempfile::TempDir, Catalog) {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(&[bar(Venue::Coinbase, "BTC-USD", Timeframe::H1)])
            .await
            .unwrap();
        cat.write(&[bar(Venue::Coinbase, "BTC-USD", Timeframe::M1)])
            .await
            .unwrap();
        cat.write(&[bar(Venue::Coinbase, "ETH-USD", Timeframe::H1)])
            .await
            .unwrap();
        cat.write(&[bar(Venue::Kraken, "BTC-USD", Timeframe::H1)])
            .await
            .unwrap();
        (dir, cat)
    }

    #[tokio::test]
    async fn catalogue_collapses_timeframes_per_instrument() {
        let (_dir, cat) = seeded().await;
        let all = catalogue(&cat, None).await.unwrap();
        // BTC-USD@coinbase, BTC-USD@kraken, ETH-USD@coinbase
        assert_eq!(all.len(), 3);
        let btc_cb = all
            .iter()
            .find(|e| e.symbol == "BTC-USD" && e.venue == "coinbase")
            .unwrap();
        assert_eq!(btc_cb.timeframes, vec!["1m", "1h"]);
    }

    #[tokio::test]
    async fn catalogue_filters_by_venue() {
        let (_dir, cat) = seeded().await;
        let kraken = catalogue(&cat, Some(Venue::Kraken)).await.unwrap();
        assert_eq!(kraken.len(), 1);
        assert_eq!(kraken[0].symbol, "BTC-USD");
        assert_eq!(kraken[0].venue, "kraken");
    }

    #[tokio::test]
    async fn search_is_case_insensitive_substring() {
        let (_dir, cat) = seeded().await;
        let hits = search(&cat, "btc", None, 50).await.unwrap();
        assert!(hits.iter().all(|e| e.symbol.contains("BTC")));
        assert_eq!(hits.len(), 2, "BTC on two venues");
    }

    #[tokio::test]
    async fn search_ranks_prefix_before_interior_match() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(&[bar(Venue::Coinbase, "ETH-USD", Timeframe::H1)])
            .await
            .unwrap();
        cat.write(&[bar(Venue::Coinbase, "USDC-USD", Timeframe::H1)])
            .await
            .unwrap();
        let hits = search(&cat, "usd", None, 50).await.unwrap();
        // USDC-USD starts with "usd" (prefix), ETH-USD only contains it.
        assert_eq!(hits[0].symbol, "USDC-USD");
    }

    #[tokio::test]
    async fn empty_query_returns_capped_catalogue() {
        let (_dir, cat) = seeded().await;
        let hits = search(&cat, "  ", None, 2).await.unwrap();
        assert_eq!(hits.len(), 2, "empty query is capped at limit");
    }
}
