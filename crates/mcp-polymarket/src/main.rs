//! MCP **server** (provider) for Polymarket — on-chain prediction markets.
//!
//! Exposes typed, structured-I/O tools: market data, `subscribe`, and broker
//! tools. Separate process; the host connects over stdio.
//!
//! Status: **scaffold**. The `rmcp` server loop + Polymarket client land at M1/M5.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    tracing::info!("mcp-polymarket provider (scaffold) — rmcp tools land at M1/M5");
    Ok(())
}
