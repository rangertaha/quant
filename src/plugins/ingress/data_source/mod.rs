//! Venue adapters. These implement ports from `core` and know nothing about
//! the engine — see docs/architecture/layout.md#the-dependency-rule.
pub mod binance;
pub mod binance_ws;
pub mod coinbase;
pub mod coinbase_ws;
pub mod kalshi;
pub mod kalshi_auth;
pub mod kalshi_ws;
pub mod kraken;
pub mod massive;
pub mod massive_ws;
pub mod source;
pub use binance::Binance;
pub use coinbase::Coinbase;
pub use kalshi::Kalshi;
pub use kraken::Kraken;
pub use massive::Massive;
pub use source::{for_venue, DataSource};

use crate::core::event::Tick;
use crate::core::{Error, MarketData, Quote, Result, Symbol, Venue};
use tokio::sync::mpsc;

/// Stream a venue's live trades into `tx` — the one place a `Venue` maps to its
/// websocket feed, so paper and live pick a feed the same way `for_venue` picks
/// a backfill source. Kraken has no live adapter yet and is a plain refusal
/// rather than a silent no-feed.
pub async fn stream_trades(venue: Venue, symbol: &Symbol, tx: mpsc::Sender<Tick>) -> Result<()> {
    match venue {
        Venue::Coinbase => coinbase_ws::stream_trades(symbol, tx).await,
        Venue::Binance => binance_ws::stream_trades(symbol, tx).await,
        Venue::Massive => massive_ws::stream_trades(symbol, tx).await,
        Venue::Kraken => Err(Error::VenueUnavailable(
            "kraken has no live trade feed — use --venue coinbase, binance, or massive".into(),
        )),
        other => Err(Error::VenueUnavailable(format!(
            "{other} has no live trade feed"
        ))),
    }
}

/// Stream a venue's live **L1 quotes** (best bid/ask) into `tx`. The quote
/// analogue of [`stream_trades`]; a venue must advertise `L1` in
/// `DataSource::supported_levels`. Only Coinbase is wired today — others refuse
/// rather than silently produce nothing.
pub async fn stream_quotes(venue: Venue, symbol: &Symbol, tx: mpsc::Sender<Quote>) -> Result<()> {
    match venue {
        Venue::Coinbase => coinbase_ws::stream_quotes(symbol, tx).await,
        other => Err(Error::VenueUnavailable(format!(
            "{other} has no live L1 quote feed yet — only coinbase"
        ))),
    }
}

/// Stream a venue's live **order book** (L2) as [`MarketData::Book`] snapshots.
/// Kalshi is wired (authenticated — credentials come from the environment, see
/// [`kalshi_auth::KalshiCreds::from_env`]); other venues refuse.
pub async fn stream_book(venue: Venue, symbol: &Symbol, tx: mpsc::Sender<MarketData>) -> Result<()> {
    match venue {
        Venue::Kalshi => {
            let creds = kalshi_auth::KalshiCreds::from_env()?;
            kalshi_ws::stream_book(symbol, &creds, tx).await
        }
        other => Err(Error::VenueUnavailable(format!(
            "{other} has no live order-book feed"
        ))),
    }
}
