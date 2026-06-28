//! MCP **server** (provider) for Coinbase — a real `rmcp` server over stdio.
//!
//! It exposes one typed tool, `get_candles`, with **structured input** (a schema
//! for `{symbol, timeframe}`) and **structured output** (the candle array in the
//! result's `structured_content`). The host's `quant-mcp` client spawns this
//! process and calls the tool — that is the MCP backbone in action.
//!
//! IMPORTANT: logs go to **stderr**; stdout is the JSON-RPC transport.
//!
//! ## What this crate teaches (Rust)
//! - Implementing an MCP tool with `rmcp`'s `#[tool]` / `#[tool_router]` macros.
//! - Typed tool I/O via `Parameters<T>` (schema-checked input) + structured output.

use quant_core::{Symbol, Timeframe};
use quant_data::CoinbaseClient;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, Content, ServerInfo};
use rmcp::{tool, tool_handler, tool_router, ErrorData, ServerHandler, ServiceExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Typed input for `get_candles`. The schema is derived and advertised to clients.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
struct GetCandlesParams {
    /// Product id, e.g. `"BTC-USD"`.
    symbol: String,
    /// Candle resolution: `m1`, `m5`, `m15`, `h1`, `d1` (default `m1`).
    #[serde(default)]
    timeframe: Option<String>,
}

/// The server. Holds the venue client it proxies to.
#[derive(Clone)]
struct CoinbaseServer {
    client: std::sync::Arc<CoinbaseClient>,
}

#[tool_router]
impl CoinbaseServer {
    fn new() -> Self {
        CoinbaseServer {
            client: std::sync::Arc::new(CoinbaseClient::new()),
        }
    }

    /// Fetch recent OHLCV candles for a Coinbase product.
    #[tool(description = "Fetch recent OHLCV candles for a Coinbase product (e.g. BTC-USD).")]
    async fn get_candles(
        &self,
        Parameters(params): Parameters<GetCandlesParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let timeframe = parse_timeframe(params.timeframe.as_deref());
        let candles = self
            .client
            .fetch_candles(&Symbol::new(&params.symbol), timeframe)
            .await
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;

        let structured = serde_json::to_value(&candles)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;

        // Human-readable text + machine-readable structured output.
        let mut result = CallToolResult::success(vec![Content::text(format!(
            "{} candles for {}",
            candles.len(),
            params.symbol
        ))]);
        result.structured_content = Some(structured);
        Ok(result)
    }
}

#[tool_handler]
impl ServerHandler for CoinbaseServer {
    fn get_info(&self) -> ServerInfo {
        // ServerInfo is #[non_exhaustive], so build from default + mutate.
        let mut info = ServerInfo::default();
        info.instructions = Some("Coinbase market-data provider. Tool: get_candles.".into());
        info
    }
}

fn parse_timeframe(s: Option<&str>) -> Timeframe {
    s.and_then(|s| serde_json::from_value(serde_json::Value::String(s.to_string())).ok())
        .unwrap_or(Timeframe::M1)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Logs MUST go to stderr — stdout carries the MCP protocol.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    tracing::info!("mcp-coinbase provider starting (stdio)");

    let service = CoinbaseServer::new()
        .serve(rmcp::transport::io::stdio())
        .await?;
    service.waiting().await?;
    Ok(())
}
