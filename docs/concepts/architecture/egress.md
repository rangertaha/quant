# Egress — the components

> **Status: mixed.** The `Broker` port, the `BrokerRouter`, the simulated /
> paper / scaled brokers, the `Notifier` port, the notification bus, and the log
> and webhook notifiers are built; the Coinbase live broker is built up to
> arming, signing, and reconciliation reads but its **armed order placement is
> deliberately unbuilt** (`LIVE.NOT_IMPLEMENTED`); the Polymarket broker signs
> (EIP-712, vector-verified) but returns `LIVE.SANDBOX_VALIDATION_REQUIRED`
> instead of sending; the Kalshi broker and a
> dedicated Telegram notifier are planned; server-side alert *firing* is not yet
> wired. The [top-level architecture](../../diagrams/00-architecture.svg) shows
> where this block sits; this page zooms into its components.

Egress is the right edge of the system — everything the inside decides to do
leaves here as a typed value, and the only two things that leave are **orders**
and **alerts**. Two ports carry it: **`Broker`** (orders → a venue) and
**`Notifier`** (alerts → a channel). Fills loop back into the event log.

![Egress block](../../diagrams/09-egress.svg)

The two ports are the same shape as [ingress](ingress.md): a trait the engine
holds as `dyn`, a router or bus that owns the concrete impls, and a factory /
registration step that turns a `Venue` (or a config entry) into one of them. See
[ports.md](ports.md) for the port taxonomy.

## The `Broker` port

`broker.rs` (in `engine/`, so the engine depends on no venue) defines the
contract every broker fills. It is deliberately small — **synchronous, one
method**:

```rust
pub trait Broker: Send {
    fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill>;
}
```

An `Order` carries its `Venue` **with it**, so routing is a lookup rather than
ambient state, and a bot never picks its own broker — the venue comes from the
instrument's deploy config.

![Broker port](../../diagrams/17-broker-port.svg)

`BrokerRouter` is a `BTreeMap<Venue, Box<dyn Broker>>`: `register(venue, broker)`
wires one in, and `submit` dispatches on `order.venue`. An **unregistered venue
is an error** (`VENUE.NOT_CONFIGURED`), never a silent drop — a dropped order is
indistinguishable from a strategy that chose not to trade, which is the hardest
kind of bug to notice. The same `dyn Broker` indirection that lets one engine
drive many venues is what lets `SimulatedBroker` substitute in a backtest:
multi-venue and backtest/live parity are the *same* abstraction, not two.

The `client_order_id` is logged **before** `submit` dispatches — it is the
recovery anchor. A crash between the log write and the venue ack is recoverable
(reconciliation adopts the order by its `ClientOrderId`) rather than a lost or
duplicated order. See [recovery.md](recovery.md) for the log-before-dispatch
story and the reconcile-orders-before-positions ordering.

### Broker implementations

The impls are uniform behind the port — that uniformity is what makes "same
code, three modes" true — so they are compared here rather than drawn one by
one:

| Broker | Mode | Fill model | Venue contact | Status |
|---|---|---|---|---|
| `SimulatedBroker` | backtest | next bar's open + `FillConfig` slippage & fee | none | ✅ built |
| `PaperBroker` | dry-run on a live feed | wraps `SimulatedBroker` — same slippage/fee model, but referenced to the just-closed bar's close (the live timing) | none | ✅ built |
| `ScaledBroker<B>` | wrapper | delegates, scaling order qty by a constant | inherits inner | ✅ built |
| `CoinbaseBroker` | live | dry-run: synthetic fill at reference; armed: REST | signed REST **when armed** | ⚠️ built (HMAC signing, balances), never *registered* on the live path — `serve` uses `PaperBroker` |
| `PolymarketBroker` | live (CLOB) | signed REST | signed REST | ⚠️ built — L2 auth + EIP-712 order signing; armed submit signs and returns `LIVE.SANDBOX_VALIDATION_REQUIRED` (never sends); registered as the dataflow `polymarket_broker` service |
| Kalshi | live (CLOB) | — | — | ✗ planned |

- **`SimulatedBroker`** — the one place a backtest can lie, so its `FillConfig`
  defaults are pessimistically chosen (60 bps taker fee, 5 bps slippage against
  you, both recorded in run metadata). The backtest references fills to the
  *next* bar's open, never the current close — filling in historical replay at
  the price you decided on would be lookahead.
- **`PaperBroker`** — real prices, simulated fills, no venue contact. It is the
  same `SimulatedBroker` driven by a live feed instead of Parquet; a test
  asserts that, given the same reference price, its fills are byte-identical to
  the backtest's. The paper runner references fills to the just-closed bar's
  **close** — the same real-time model live uses (acting at ~the price of the
  bar you just observed is not lookahead in real time), which is a deliberate
  timing difference from the backtest — see
  [parity](../architecture/parity.md#fill-timing-by-mode).
- **`ScaledBroker<B>`** — shrinks every order by a multiplier. It is a broker,
  not a live-only flag, so it stays inside the "clock + broker" seam and does not
  add a third axis of difference between modes.
- **`CoinbaseBroker`** — see below.
- **Kalshi** — a `Broker` per prediction-market venue is phase 4 (Execution) of
  [prediction-markets.md](../../planning/prediction-markets.md); the ingress
  book adapter exists, the broker does not.

### The Coinbase live broker

`plugins/egress/broker/coinbase.rs` is the only live broker, and it is
**disarmed by default**. `ArmingGates` is four independent switches, each of
which must be flipped deliberately: `kill_switch` (defaults engaged),
`live_enabled` (defaults off), `dry_run` (defaults on = simulate only), and
`credentials_tested` (defaults false). `check()` reports *which* gate blocked as
a status code — `LIVE.KILL_SWITCH_ENGAGED`, `LIVE.NOT_ENABLED`, `LIVE.DRY_RUN`,
or `LIVE.NO_CREDENTIALS` — rather than a bare failure, and it is a separate
testable type rather than a chain of `if`s so "did we check everything?" is one
function to read.

`submit` checks the gates **before the request is even built**: a disarmed
broker records the order in `simulated` and returns a synthetic fill at the
reference (so the rest of the engine behaves identically to a live session), and
cannot reach the network by any path. When every gate passes, submission is
**deliberately unbuilt** — it returns `LIVE.NOT_IMPLEMENTED`, so no code path in
this repository can place a real order.

The signing and reconciliation plumbing around that gap is real:
`sign(...)` computes `base64(HMAC_SHA256(base64_decode(secret), ts + method +
path + body))` and the `CB-ACCESS-*` headers (the secret must be base64-*decoded*
before use as the key, a genuinely confusing hour to lose); `balances()` and
`open_orders()` are read-only, run whenever credentials exist for startup
reconciliation, and `test_credentials()` probes a key before arming. Credentials
are held as `Secret`, so a stray `Debug` cannot leak them.

## The `Notifier` port

`plugins/egress/notifier/mod.rs` defines the alerts side. A `Notifier` turns a
status code into an alert on some channel; the trait is `Send + Sync` with an
**async** `send`, a stable `name`, and a `threshold`:

```rust
#[async_trait]
pub trait Notifier: Send + Sync {
    fn name(&self) -> &str;
    fn threshold(&self) -> Severity;
    async fn send(&self, n: &Notification) -> Result<()>;
}
```

Two rules shape everything here:

1. **Route by severity, never by string.** A `Notification` derives its
   `Severity` from its code (in `core::status`), and `wants()` — the only
   routing knob, not overridable — is `n.severity >= self.threshold()`. No
   notifier greps a message.
2. **A notifier must never block or fail the loop.** `dispatch` fans a
   notification out to every notifier that wants it and **logs-and-skips** a
   failing one, so a dead channel never silences the others. `NotificationBus`
   wraps that in a bounded `mpsc`: `notify` is non-blocking and, when the queue
   is full, **drops the alert with a warning** rather than applying backpressure
   to trading. A dropped alert beats a wedged queue.

| Notifier | Channel | Threshold use | Status |
|---|---|---|---|
| `LogNotifier` | tracing log (level follows severity) | `Info` — records everything | ✅ built, always present |
| `WebhookNotifier` | JSON POST to a URL | `Critical` for a phone, `Info` for a firehose | ✅ built |
| Telegram / Discord / Slack | via a webhook relay | — | ✗ no dedicated impl (planned) |

- **`LogNotifier`** — always present at `Info`: whatever else is configured,
  every notification lands in the log, the one channel that cannot itself page
  out or time out.
- **`WebhookNotifier`** (`webhook.rs`) — POSTs a stable, self-describing JSON
  payload (`code`, `severity` as a *string*, `title`, `body`, `ts`) so the
  receiver routes without importing our enum. A short 10 s timeout keeps a slow
  endpoint from tying up the drain worker; a non-2xx is surfaced as
  `VENUE.REJECTED` but, being returned rather than panicked, still cannot stop
  the other notifiers. It is deliberately **generic** — Telegram, Discord, and
  Slack differ only in URL and payload shape, so one HTTP notifier plus an
  incoming-webhook or a tiny relay covers all three, with no venue-shaped
  notifier code or per-service credentials in this crate.

## The alerts engine

`server/alerts.rs` is the **definition store** for price alerts — a standing
rule "notify me when SYMBOL trades above/below a price" (`AlertOp::Above` /
`Below`). `AlertStore` creates, lists, and deletes rules, persisted to
`<data_dir>/alerts/alerts.json` and reloaded on every read, so the on-disk copy
is the source of truth and a restart reloads it for free. The id, `active` flag,
and `created_at` are minted server-side, never accepted from the request body;
deletes are idempotent.

Server-side **firing** — evaluating live quotes against these definitions and
emitting a `Notification` when one crosses — is not yet wired here. It depends on
a live quote stream: the Coinbase L1 `ticker` feed now exists on the ingress
side (see [ingress.md](ingress.md)), but the crossing evaluator that would join
it to this store is still to be built, so today the desktop app evaluates
crossings **client-side** against the prices it already streams. This store owns
only the durable definitions those evaluations read from. When firing lands, it
becomes another producer of `Notification`s into the `NotificationBus` above.

## Component index

| File | What it is |
|---|---|
| `engine/broker.rs` | the `Broker` trait (port) · `BrokerRouter` · `SimulatedBroker` · `PaperBroker` · `ScaledBroker` · `next_open` |
| `plugins/egress/broker/coinbase.rs` | Coinbase live broker: `ArmingGates`, HMAC-signed REST, reconciliation reads (armed placement unbuilt) |
| `plugins/egress/broker/mod.rs` | broker plugin module — re-exports `CoinbaseBroker` |
| `plugins/egress/notifier/mod.rs` | the `Notifier` trait (port) · `Notification` · `LogNotifier` · `dispatch` · `NotificationBus` |
| `plugins/egress/notifier/webhook.rs` | `WebhookNotifier` — generic JSON POST, severity-thresholded, bounded-queue drop |
| `server/alerts.rs` | `AlertStore` — price-alert definition store (firing not yet wired server-side) |
