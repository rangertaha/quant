# MVP — consume data + buy/sell on Polymarket

> **Status: in progress.** The first end-to-end MVP: ingest Polymarket data, run a
> simple bot, and (eventually) place real buy/sell orders. Confirmed with the user
> 2026-07-22. **Safety-first: nothing trades real money until the operator arms it.**

## Confirmed decisions

1. **Sequencing: paper/dry-run end-to-end FIRST, real execution behind the arming
   gate.** Validate the whole data→strategy→order loop with simulated fills (zero
   money at risk) before building/arming real order placement.
2. **Strategy: a simple book-driven Rhai bot on one configured market** — reads the
   Polymarket book for one token id, a basic threshold rule (buy below / sell above
   a probability) → target, through the existing sizer + risk gate.

## Two hard invariants (money path + secrets)

- **Never handle the wallet private key** (or any secret). Build plumbing to read it
  BY NAME (env/keystore); the operator supplies the value. Never write it to a file,
  test, or log. The POLY_API_KEY/SECRET/PASSPHRASE/ADDRESS creds already follow this
  (broker `from_env`).
- **Arming real money is the operator's explicit action.** Real EIP-712 order
  placement lands behind the existing `quant bot live --acknowledged` gate (today:
  `LIVE.NOT_WIRED`). The assistant builds it but never flips it on or trades.

## What already exists

- **Data:** Polymarket CLOB *market* websocket book feed, normalized + unit-tested
  (`src/plugins/ingress/data_source/polymarket_ws.rs`). Keyless/public. Wired into
  the live/paper loop via synthesized mid ticks (stage A).
- **Broker:** `src/plugins/egress/broker/polymarket.rs` — credential plumbing
  (POLY_* by name), L2 HMAC request signing, `test_credentials`, DRY-RUN `submit`
  when disarmed, and vector-verified EIP-712 order signing (stage D): armed submit
  SIGNS and returns `LIVE.SANDBOX_VALIDATION_REQUIRED` — never sends.
- **Live path:** `quant bot live` gated with `LIVE.NOT_WIRED`; `--acknowledged` flag
  exists.

## Stages

- **A — wire Polymarket data into the live/paper loop.** [no $] **DONE (55e9cf5).**
  `polymarket_ws::stream_trades` maintains the book and synthesizes a tick at the
  top-of-book MID (a probability, size 0) per update; the dispatch + `supports_trades`
  serve both Polymarket regions. One Polymarket market is now drivable by the loop.
- **B — the MVP bot.** [no $] **DONE (82ad078).**
  `strategies/polymarket_threshold.rhai` — a stateless band bot reading the mid as
  `ctx.close` (no indicators): `<0.40 → 1.0`, `>0.60 → 0.0`, in-band `→ 0.5`. Returns
  a target through the existing bot/sizer/risk-gate path. Thresholds are inline
  literals (config custom keys are not passed to `on_bar`), the way `btc_sma` sets
  `sma(20)` inline.
- **C — end-to-end in DRY-RUN.** [no $] **DONE (this stage).** `tests/polymarket_mvp.rs`
  drives synthesized Polymarket mid-ticks through the SAME pipeline the live/paper
  runner and a backtest use — `aggregate` → threshold bot → sizer → risk gate →
  simulated fills → metrics — and asserts the band traverses long→half→flat, trades,
  completes a round trip, and is deterministic across two runs. Real order placement
  is Stage D and stays gated. **To run it live-paper** (still zero money — the live
  runner executes through the built-in paper broker, `src/server/brokers.rs`):

  ```
  quant bot paper PM-<token_id> \
    --tf 1m \
    --venue polymarket_us \
    --bot strategies/polymarket_threshold.rhai
  ```

  (`SYMBOL` is positional; the venue string is `polymarket_us` / `polymarket_intl`,
  underscore not hyphen; `--tf 1m` matches the bot's timeframe — the default is `1h`.)

  This connects to the Polymarket CLOB market socket, synthesizes mid-ticks, builds
  bars, runs the threshold bot through the sizer + gate, simulates fills, and writes
  a run artifact (`quant tasks list`).
- **D — real EIP-712 CLOB order placement.** [no $, gated] **DONE — see the status block below.**
  Replaces the armed branch of `PolymarketBroker::submit` (now `LIVE.SANDBOX_VALIDATION_REQUIRED` —
  signed, never sent) with real signing. Design:
  - **Deps (pure-Rust, fits the everything-in-Rust constraint):** `k256` (secp256k1
    ECDSA, RFC-6979 deterministic sign + recovery id) + a keccak256 (`sha3`/
    `tiny-keccak`, already transitively present). NOT `alloy`/`ethers` — those pull a
    heavy Ethereum tree; the minimal RustCrypto path signs one known struct.
  - **Order struct + EIP-712:** the CLOB `Order` typed-data —
    `Order(uint256 salt,address maker,address signer,address taker,uint256 tokenId,
    uint256 makerAmount,uint256 takerAmount,uint256 expiration,uint256 nonce,
    uint256 feeRateBps,uint8 side,uint8 signatureType)`; domain `{name:"Polymarket
    CTF Exchange", version:"1", chainId, verifyingContract}`. side 0=BUY/1=SELL;
    signatureType 0=EOA/1=POLY_PROXY/2=POLY_GNOSIS_SAFE.
  - **HAZARD (why the author left it unbuilt):** the exact chainId + verifyingContract
    (there are separate CTF-Exchange and Neg-Risk-Exchange addresses) and struct
    encoding decide whether a signature is ACCEPTED or SILENTLY REJECTED. These MUST be
    VERIFIED against Polymarket's authoritative docs/py-clob-client, not recalled, and
    made **operator-configurable** (config-driven, so a wrong baked constant can't
    strand orders). The signing cannot be end-to-end validated without a live wallet
    key — an OPERATOR sandbox-validation step, not something the assistant can do.
  - **Key by name:** read `POLYMARKET_WALLET_PRIVATE_KEY` (or a keystore ref) into a
    `Secret`; NEVER written to a file/test/log. Assistant builds the read-by-name seam;
    the operator supplies the value.
  - **Verifiable now (safe to build):** the EIP-712 domain separator + struct hash +
    secp256k1 signing PRIMITIVES, unit-tested against PUBLISHED Ethereum test vectors
    (known privkey→address; a known typed-data digest→signature). Stays fully behind
    `ArmingGates`; disarmed submit remains a dry-run.
  - **Residual for the operator:** validate a signed order against the CLOB sandbox
    before arming; revisit [[book-feed-hardening]] Polymarket seq/one-sided-snapshot.

  **DONE (6232cd3).** `src/plugins/egress/broker/eip712.rs` implements the pure-Rust
  (k256 + sha3) EIP-712 signing — keccak256, domain separator, the CTF-Exchange
  `Order` typed-data + struct hash, the `0x1901` digest, low-S recoverable signing,
  and address derivation — with every primitive VERIFIED against published vectors
  (the EIP-712 spec's Ether Mail domain separator and full message digest, the
  privkey→address vectors, and a sign→recover round-trip). The broker reads the
  wallet key + EIP-712 domain BY NAME (operator-configurable). Even fully armed,
  `submit` signs but returns `LIVE.SANDBOX_VALIDATION_REQUIRED` — **it does not POST**.
- **E — operator arms live.** [real $] **Operator-only; the assistant does NOT perform
  this.** The operator: (1) validates a signed order's schema + `verifyingContract`
  against the CLOB sandbox, (2) wires the actual POST into `submit` (or has it wired
  after validation), (3) supplies the wallet key by name and runs the acknowledged
  live command (`quant bot live --i_understand_real_money`). Arming real-money
  execution is the operator's explicit action — never the assistant's.

## Notes

- The Polymarket book is in probability space (0–1 per side); the bot's thresholds
  are probabilities. Book hardening residuals (Polymarket seq/one-sided snapshot) are
  tracked in [[book-feed-hardening]] — revisit before real execution.
- Ties to [[prediction-markets-backlog]], [[arbitrage-support]], and the broker
  routing already in place ([[smart-order-routing]]).
