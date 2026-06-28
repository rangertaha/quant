# Layer · Integration

[↑ system](../ARCHITECTURE.md) · [telescope index](README.md)

> Talking to the outside world — venues, market data, execution.

📊 Diagram: [mcp-backbone.svg](../mcp-backbone.svg) — the typed integration layer.

## Where it sits
```
   engines/agent ──► quant-data ───REST/WebSocket/signed orders──► Coinbase
                 └──► quant-mcp ──spawn(stdio)──► mcp-coinbase ──REST──► Coinbase
                                                  mcp-kalshi/polymarket/massive (scaffold)
```

## Crates
| Crate | Role | Key public API |
|---|---|---|
| **quant-data** [src](../../crates/quant-data/src/lib.rs) | Coinbase venue adapter: REST candles, websocket `MarketStream`, tick→candle aggregator, HMAC-signed gated `CoinbaseBroker`. | `CoinbaseClient::fetch_candles`, `CoinbaseStream` (`MarketStream`), `CandleAggregator`, `CoinbaseBroker` (`Broker`), `Ingestor` |
| **quant-mcp** [src](../../crates/quant-mcp/src/lib.rs) | MCP **client** (`rmcp`): spawns a venue server over stdio, exposes a typed `MarketData` adapter. | `McpClient::connect`, `get_candles`, `impl MarketData` |
| **mcp-coinbase** [src](../../crates/mcp-coinbase/src/main.rs) | MCP **server**: typed `get_candles` tool (structured in/out) backed by `CoinbaseClient`. | binary (rmcp stdio server) |
| **mcp-kalshi / -polymarket / -massive** | Provider scaffolds (data tools; Massive is data-only). | binaries |

## Two paths, one trait
Both `quant-data` (direct) and `quant-mcp` (over MCP) implement `MarketData`, so
the rest of the system is agnostic. `quant ingest [--via-mcp]` toggles between them.

## Data in / out
- **in:** symbol/timeframe requests; order requests (gated).
- **out:** `Candle`s, live `MarketEvent` ticks, order ids.

## Zoom in
`cargo doc -p quant-data -p quant-mcp --open`; the MCP server lives in `mcp-coinbase/src/main.rs`.
