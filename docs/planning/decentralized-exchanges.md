# Decentralized crypto exchanges (DEXs)

> **Status: ○ design.** Nothing here is built. No DEX `Venue` variant exists, no
> pool-reading `DataSource`, no on-chain `Broker` — this document is the plan.
> It composes with [prediction-markets.md](prediction-markets.md) (which already
> reaches on-chain, on Polygon, for Polymarket) and with
> [multi-asset.md](multi-asset.md). Everything below is **planned**.

## The problem

Every venue the engine speaks to today is a **centralized** exchange: a server
you connect to over REST + WebSocket, that holds a matching engine, publishes an
order book and OHLC candles, custodies your funds, and acknowledges an order in
milliseconds. The two ports that carry that — the
[`DataSource`](../concepts/architecture/ingress.md) on ingress and the
[`Broker`](../concepts/architecture/egress.md) on egress — encode those
assumptions deep in their shape: `candles() -> Vec<Bar>` assumes a REST candle
endpoint exists; `submit(order, reference, ts) -> Result<Fill>` assumes a
synchronous, low-latency acknowledgement from a single counterparty.

A **decentralized exchange** breaks all of that. There is no server and no
matching engine — there is a smart contract on a public blockchain. Price is not
a quote a venue publishes; it is a function of on-chain state. Execution is not a
request to a counterparty; it is a signed transaction broadcast to a mempool,
mined into a block seconds later, and **irreversible** once it lands. Funds are
never custodied by the venue — they live in a wallet whose private key *is* the
account. Supporting DEXs is therefore not another adapter behind the existing
ports; it is a second execution model that the ports must be taught to host.

## The two DEX shapes

DEXs come in two structurally different forms, and they fit the current
assumptions differently — so they are worth separating from the start.

### (a) AMM pools (Uniswap-style)

An **automated market maker** has **no order book at all**. A pool holds a
reserve of two tokens, and price is *derived* from the reserves by a constant
formula — the constant-product invariant `x * y = k`, where `x` and `y` are the
two reserve balances. The spot price of token X in token Y is simply `y / x`;
there is no bid, no ask, no resting liquidity to walk.

The consequences ripple through both ports:

- **Price = pool state, not a quote feed.** To know the price you read the
  reserves (`x`, `y`) from the contract. There is nothing to "subscribe" to in
  the [L1/L2/L3 sense](market-data-levels.md) — a price *change* is a state
  change, which happens only when someone swaps, mints, or burns liquidity.
- **Slippage is a function of trade size vs pool depth.** Because a swap moves
  the reserves along the `x * y = k` curve, the effective fill price of a trade
  degrades with its size relative to the pool. A large order against a shallow
  pool executes far from the quoted spot price. This is not slippage *around* a
  book — it is a deterministic, computable function of the pool and the trade,
  which is both a hazard and, usefully, something a paper broker can model
  exactly.
- **No candles.** The pool contract does not serve OHLC history. A candle view
  must be *derived* off-chain by aggregating the `Swap` event log — either by
  scanning blocks over an RPC node or by querying an **indexer** (a subgraph /
  third-party API that has already folded the event log into a time series).

### (b) On-chain central limit order books (CLOBs)

The second shape keeps a real **order book**, but settles it **on-chain**:
resting orders, matches, and fills are recorded by a contract rather than by a
venue's private matching engine. Structurally this is much closer to what the
engine already understands — the [market-data model](market-data-levels.md) and
the `DataSource` book path fit an on-chain CLOB the way they fit
[Kalshi](prediction-markets.md). The hard parts are the *settlement* parts,
which it shares with the AMM shape: signing, gas, block latency, and wallet
custody. Note that Polymarket International is itself an **on-chain CLOB on
Polygon** — the settlement layer this document needs is the same one
[prediction-markets.md](prediction-markets.md) needs for that venue.

## Why they don't fit the current assumptions

Independent of shape, DEXs violate a cluster of assumptions the centralized
ports bake in:

- **On-chain settlement.** A trade is a transaction: it costs **gas** (a fee
  paid in the chain's native token, variable with congestion), it confirms only
  when a block is mined (**seconds**, not milliseconds), and it can **fail**
  after you have paid — a reverted transaction still burns gas. This does not fit
  the synchronous `submit(...) -> Result<Fill>` shape, where a fill is expected
  back promptly or not at all.
- **MEV and front-running.** Because pending transactions sit in a public
  mempool before they are mined, a bot's swap can be seen and **front-run** — a
  searcher inserts their own trade ahead of yours to profit from the price
  impact you are about to cause (a sandwich attack). Slippage tolerance and a
  transaction **deadline** are not niceties here; they are the only protection
  against being filled at a price the mempool moved against you.
- **Wallet key management + transaction signing.** There is no API key issued by
  a venue. The account is a **private key**; every order is a transaction signed
  with it locally. This is a materially heavier and more dangerous custody
  surface than the HMAC / RSA request signing the centralized brokers do — a
  leaked key is a drained wallet, with no venue support desk to reverse it.
- **Price is pool state, not a published quote.** As above (AMM shape) — the
  engine must read contract state or an indexer, not consume a ticker.
- **No REST candles.** Backfill must come from an indexer or from scanning swap
  events, never from a `candles` endpoint. An AMM `DataSource` would advertise
  no candle support and refuse it, exactly as the Kalshi adapter does today.
- **Address-based token identity.** A token is identified by its **contract
  address** on a specific chain, not by a `BASE-QUOTE` ticker. `USDC` on Ethereum
  and `USDC` on Polygon are different addresses; two tokens can share a symbol;
  a symbol can be spoofed. The engine's `Symbol` — which *requires* a `-` and
  carries no chain or address — cannot express this, and needs the symbology /
  [`Instrument`](multi-asset.md) translation layer the prediction-market and
  multi-asset work already calls for.

## What it would take

- **New `Venue` variants.** A DEX protocol on a chain is a venue — e.g. a
  `Uniswap` variant (and likely per-chain distinctions, the way
  `PolymarketUs` / `PolymarketIntl` are separate variants). Adding one is the
  same additive vocabulary step as the prediction-market venues:
  `Venue::as_str` / `FromStr` / serde, plus a `is_dex` predicate parallel to
  `is_prediction_market`. `for_venue` (now fallible, returning
  `Result<Box<dyn DataSource>>`) keeps returning a clear "adapter not built yet"
  error for the new variant until the adapter lands — a named-but-unbuilt venue
  is an error, never a fake.
- **A pool-reading `DataSource`.** An adapter that reads reserves (or an
  indexer's price series) rather than a quote feed: it advertises no candles,
  derives price from pool state, and — for the CLOB shape — folds an on-chain
  book into the venue-neutral [book model](market-data-levels.md), the way
  `KalshiBook` normalizes Kalshi's two-sided cent book.
- **An on-chain `Broker`.** A broker that, when armed, **builds, signs, and
  submits** a swap transaction, with a **slippage guard** (minimum-output /
  maximum-input) and a **deadline** baked into the call so a mempool-delayed
  transaction reverts rather than fills at a moved price. It reports gas as a
  cost, treats a reverted transaction as a distinct outcome, and reconciles by
  reading the chain. This shares its signing/settlement core with the
  Polymarket on-chain path — build that layer once, behind both.
- **Shared on-chain infrastructure with Polymarket.** Wallet key handling,
  transaction construction and signing, gas/nonce management, RPC/indexer
  clients, and confirmation tracking are **common** to Polymarket International
  (Polygon CLOB) and to any AMM/CLOB DEX. This document and
  [prediction-markets.md](prediction-markets.md) point at the *same* backlog
  item: the on-chain signing/settlement layer is built once and reused.

## Phased build order

Every phase lands behind the compiler + full test gate. All phases are
**planned** — nothing below is built.

1. **Vocabulary + design (planned).** Add the DEX `Venue` variant(s) and a
   `is_dex` predicate; `for_venue` returns a clear error until an adapter
   exists. Purely additive, behavior-preserving — mirrors phase 1 of the
   prediction-market plan.
2. **Read-only pool price (planned).** A `DataSource` that reads current price
   from an **indexer or RPC** — reserves for an AMM, book for a CLOB — with a
   derived candle view from the swap-event log. No key, no signing, no
   execution: read-only is the safe way to prove the data path.
3. **Paper swaps with a slippage model (planned).** Model AMM fills against the
   `x * y = k` curve so a `PaperBroker`-style path computes the realistic
   effective price and gas cost of a swap without touching a wallet or the
   chain. Because the slippage is deterministic given the pool state, paper
   fills here can be genuinely faithful, not a guess.
4. **Live on-chain execution — behind heavy safety gates (planned).** Only after
   the above: an armed on-chain broker that signs and broadcasts real swaps.
   This inherits and *extends* the arming discipline of the Coinbase broker —
   defaults disarmed (`LIVE.DRY_RUN` / `LIVE.NOT_IMPLEMENTED` until deliberately
   built and enabled), and adds DEX-specific mandatory guards: an enforced
   slippage bound, a transaction deadline, a per-transaction gas ceiling, and a
   wallet whose key is held only as a secret and never logged.

## Safety and custody caution

This is the most dangerous surface in the whole system and the plan treats it
that way. A private key is bearer custody of real funds — leak it and the wallet
is drained with no recourse. An on-chain transaction is **irreversible**: there
is no cancel, no venue to call, no chargeback once a block confirms. A swap with
a loose slippage bound, or none, is an open invitation to be sandwiched. For
these reasons live execution is the **last** phase, gated behind everything
above, disarmed by default, and never reachable by any code path until each gate
is deliberately flipped — the same "cannot reach the network by any path while
disarmed" property the [Coinbase broker](../concepts/architecture/egress.md)
already holds, made stricter.

## Non-goals (for now)

- **Running our own blockchain node.** Read state and broadcast transactions
  through a hosted RPC provider or an indexer; operating a full node is out of
  scope.
- **MEV-protection infrastructure.** Private mempools / order-flow auctions
  (Flashbots-style relays) and other anti-front-running plumbing are out of
  scope beyond the basic slippage-bound + deadline guards on each transaction.
- **Cross-chain bridging.** Moving assets between chains, and routing a single
  logical trade across chains, is out of scope; a DEX venue is one protocol on
  one chain.
