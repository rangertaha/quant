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
  (`src/plugins/ingress/data_source/polymarket_ws.rs`). Keyless/public. NOT yet wired
  into the live loop (book feeds are currently un-consumed in production).
- **Broker:** `src/plugins/egress/broker/polymarket.rs` (439 lines) — credential
  plumbing (POLY_* by name), L2 HMAC request signing, `test_credentials`, and a
  DRY-RUN `submit` (logs "not sent"). EIP-712 order signing (needs the wallet private
  key) is deliberately unbuilt.
- **Live path:** `quant bot live` gated with `LIVE.NOT_WIRED`; `--acknowledged` flag
  exists.

## Stages

- **A — wire Polymarket data into the live/paper loop.** [no $] Derive a
  quote/tick from the maintained book and feed it through the venue data-source
  dispatch (today `stream_quotes` is Coinbase-only; Polymarket has `stream_book`).
  Make one Polymarket market drivable by the loop.
- **B — the MVP bot.** [no $] A Rhai bot: config `{ market: <token_id>, buy_below,
  sell_above, size }`; `on_bar` reads the book mid → target. Uses the existing
  bot/sizer/risk-gate path.
- **C — end-to-end in DRY-RUN.** [no $] Run data→bot→order with the broker's dry-run
  submit; validate fills-simulation, recorder, risk gate, and the run artifact.
- **D — real EIP-712 CLOB order placement.** [no $, gated] All-Rust signing
  (alloy/k256 — matches the everything-in-Rust constraint): build the CLOB order
  struct, EIP-712 sign with the wallet key READ BY NAME, POST to the CLOB order
  endpoint. Behind the acknowledged-arming gate; still can't trade without the key.
- **E — operator arms live.** [real $] The operator supplies the wallet key by name
  and runs the acknowledged live command. Assistant does NOT perform this step.

## Notes

- The Polymarket book is in probability space (0–1 per side); the bot's thresholds
  are probabilities. Book hardening residuals (Polymarket seq/one-sided snapshot) are
  tracked in [[book-feed-hardening]] — revisit before real execution.
- Ties to [[prediction-markets-backlog]], [[arbitrage-support]], and the broker
  routing already in place ([[smart-order-routing]]).
