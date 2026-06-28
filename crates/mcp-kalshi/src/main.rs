//! MCP **server** (provider) for Kalshi — regulated US event/prediction markets.
//!
//! Exposes typed, structured-I/O tools: `get_markets`, `get_candles`, `subscribe`,
//! and broker tools `place_order` / `cancel_order` / `get_positions`. Separate
//! process; the host connects over stdio.
//!
//! Status: **scaffold**. The `rmcp` server loop + Kalshi API client land at M1.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    tracing::info!("mcp-kalshi provider (scaffold) — rmcp tools land at M1");
    Ok(())
}
