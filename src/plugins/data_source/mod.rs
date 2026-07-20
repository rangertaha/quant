//! Venue adapters. These implement ports from `core` and know nothing about
//! the engine — see docs/architecture/layout.md#the-dependency-rule.
pub mod binance;
pub mod binance_ws;
pub mod coinbase;
pub mod coinbase_ws;
pub mod kraken;
pub mod massive;
pub mod massive_ws;
pub mod source;
pub use binance::BinanceDataSource;
pub use coinbase::CoinbaseDataSource;
pub use kraken::KrakenDataSource;
pub use massive::MassiveDataSource;
pub use source::{for_venue, DataSource};

use crate::core::event::Tick;
use crate::core::{Error, Result, Symbol, Venue};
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
    }
}
