# Architecture — Plugin Ports

> Part of the [architecture](index.md) section. See the [docs index](../../index.md).

## Plugin ports

```rust
pub trait Clock: Send + Sync     { fn now_ns(&self) -> u64; }
pub trait Indicator: Send        { fn update(&mut self, v: f64) -> Option<f64>;
                                   fn reset(&mut self);
                                   fn is_converged(&self) -> bool; }
pub trait RiskCheck: Send + Sync {
    fn applies(&self, reducing: bool) -> bool;   // exemptions are COMPUTED
    fn check(&self, o: &Order, s: &ProvisionalState) -> Verdict;  // Allow|Reduce|Reject
}

#[async_trait] pub trait DataSource: Send + Sync {
    fn venue(&self) -> Venue;
    fn capabilities(&self) -> VenueCapabilities;
    async fn candles(&self, s: &Symbol, tf: Timeframe, r: TimeRange) -> Result<Vec<Bar>>;
    async fn subscribe(&self, s: &Symbol) -> Result<BoxStream<'static, MarketEvent>>;
}

#[async_trait] pub trait Broker: Send + Sync {
    fn venue(&self) -> Venue;
    async fn submit(&self, o: &Order) -> Result<VenueOrderId>;
    async fn cancel(&self, id: &VenueOrderId) -> Result<()>;
    async fn positions(&self) -> Result<Vec<Position>>;
    async fn balances(&self) -> Result<Vec<Balance>>;      // incl. amount on hold
    async fn open_orders(&self) -> Result<Vec<VenueOrder>>; // REQUIRED — see below
    async fn cancel_all(&self, instrument: &InstrumentId) -> Result<()>;
}

#[async_trait] pub trait SignalSource: Send + Sync {
    fn signals(&self) -> Vec<SignalSpec>;
    async fn stream(&self) -> BoxStream<'static, SignalValue>;
}

#[async_trait] pub trait Job: Send + Sync { fn kind(&self) -> &str; async fn run(&self, p: Params, c: Ctx) -> Result<Value>; }
#[async_trait] pub trait Notifier: Send + Sync { async fn send(&self, n: &Notification) -> Result<()>; }
pub trait SecretStore: Send + Sync { fn get(&self, key: &str) -> Result<Option<Secret>>; }
// Transports move bytes only. They hand the handler an AuthenticatedEnvelope
// carrying a verified principal; the handler refuses an unauthenticated one
// regardless of transport, so a transport plugin cannot remove auth.
#[async_trait] pub trait ControlTransport: Send + Sync {
    async fn serve(&self, h: Arc<CommandHandler>) -> Result<()>;
}
```

> **Most of the block above is design.** What exists in `src/`:
>
> - **`Broker`** is real but far smaller — synchronous, one method:
>   `fn submit(&mut self, order: &Order, reference: Price, ts: DateTime<Utc>) -> Result<Fill>`.
>   No `venue()`, `cancel`, `positions`, `open_orders`, or `cancel_all`; the
>   order carries its own venue. `balances()` and `open_orders()` exist as
>   inherent methods on `CoinbaseBroker`, not on the trait — which is why the
>   two-phase flatten and startup reconciliation described later are not yet
>   implementable as written.
> - **`Clock`** is real but returns `DateTime<Utc>`, not `u64` nanos.
> - **`RiskCheck`** is real, in `src/engine/risk/`.
> - **`SecretStore`** is a concrete struct (`src/server/secrets.rs`), not a trait.
> - **`DataSource`** (`src/plugins/ingress/data_source/source.rs`), **`SignalSource`**
>   (`src/core/signal.rs`), and **`Notifier`** (`src/plugins/egress/notifier/`) now exist — added
>   in M7. The `DataSource` shape was derived from a second venue (Kraken)
>   rather than guessed from one, exactly as intended, and there are now **three**
>   implementations behind it, built through the `for_venue` factory: Coinbase
>   (REST candles + live ws + a dry-run broker), Kraken (batch candles only), and
>   Binance (batch klines + a live trade feed, keyless off the `.vision`
>   market-data hosts). **Binance is the pure-provider case the port was designed
>   to allow** — a `DataSource` with no `Broker`, wired for backfill and never as
>   an execution venue. The live feed is dispatched in exactly one place:
>   `data_source::stream_trades(venue, symbol, tx)` in `src/plugins/ingress/data_source/mod.rs` maps a
>   `Venue` to its websocket adapter (Coinbase → `coinbase_ws`, Binance →
>   `binance_ws`, Kraken → refused, no ws adapter yet).
> - **`Job`** now exists too (`src/server/jobs/`), reachable at `POST /jobs`.
> - **`ControlTransport` and `Indicator` as a port** still do not exist.
>   Indicators are registered by a hand-written table (see
>   [extending.md](../../build/guide/extending.md#add-an-indicator)), not through a trait object.

### `BrokerRouter` — many brokers, one engine

The router is what makes the pipeline's "router" box concrete. It holds a
`BTreeMap<Venue, Box<dyn Broker>>` and dispatches on `order.venue`:

```rust
router.register(Venue::Coinbase, Box::new(SimulatedBroker::default()));
router.submit(&order, reference, ts)?;   // routed by order.venue
```

Registering the same venue twice **replaces** rather than accumulating. An
order naming an unregistered venue is a hard error — `VENUE.NOT_CONFIGURED` —
never a silent drop, because a dropped order is indistinguishable from a bot
that chose not to trade.

`BTreeMap` rather than `HashMap` so iteration order is deterministic, which the
single-threaded-replay property depends on.

Two wrappers compose with any broker:

- **`PaperBroker`** — real prices, simulated fills. A test asserts that, given
  the same reference price, it produces fills byte-identical to
  `SimulatedBroker`'s; the mode-level timing difference (paper references the
  just-closed bar's close, backtest the next bar's open) lives in the runner —
  see [parity](parity.md#fill-timing-by-mode).
- **`ScaledBroker<B>`** — multiplies order quantity by a constant. Deliberately
  a *broker* rather than a live-only flag, so "start at 10% size" stays inside
  the clock-plus-broker seam instead of becoming a branch in the engine.

### Deliberately not pluggable

| Fixed | Why |
|---|---|
| Event loop and clock | Determinism and replay |
| Order state machine | Every illegal transition allowed is a corrupted position |
| The risk **gate** | The safety argument is "exactly one path, and it passes risk" |
| Portfolio accounting | One definition of position and P&L, or the numbers are opinions |
| Event log | The audit trail cannot be optional |

The nuance that makes this workable: the risk *gate* is fixed, the risk
*checks* are a plugin list. You can add a check; you cannot remove the gate.

That claim only holds with three properties an earlier draft lacked — an empty
check list returning `Allow` unconditionally is not a gate:

```rust
/// The MANDATORY prelude is compiled in, not addressable by `disable_plugin`
/// or `set_plugin_config`. Plugin checks append to it, never replace it.
fn mandatory() -> Vec<Box<dyn RiskCheck>> {
    vec![KillSwitch, DailyLoss, GlobalConcentration, SleeveCap, SpotClamp,
         OrderStateMachine]
}

pub fn evaluate(
    orders: &mut [Order],
    provisional: &mut ProvisionalState,   // 1. MUTATES between orders
    plugins: &[Box<dyn RiskCheck>],
) -> Vec<Verdict> {
    let checks = mandatory().into_iter().chain(plugins.iter().cloned());
    orders.iter().map(|o| {
        let reducing = provisional.would_reduce_exposure(o);   // 2. computed, not named
        for c in &checks {
            if c.applies(reducing) {
                match c.check(o, provisional) {
                    Verdict::Reject(r) => return Verdict::Reject(r),
                    Verdict::Reduce(q) => { /* monotonic, never sign-flipping */ }
                    Verdict::Allow => {}
                }
            }
        }
        provisional.apply(o);              // 3. next order sees this one
        Verdict::Allow
    }).collect()
}
```

1. **A mandatory prelude.** `RiskCheck` is a plugin port, and plugins are
   disableable over the API — so without a compiled-in set, `disable_plugin` on
   the concentration check silently empties the gate. `disable_plugin` refuses
   `kind: RiskCheck` outright, and a startup assertion verifies the mandatory
   set is non-empty.
2. **Exemptions are computed, not named.** There is no "`flatten` is exempt"
   rule. A check declares whether it applies to exposure-*reducing* orders, and
   reducing is `|position_after| < |position_before|` **evaluated after
   netting** — not inferred from the command verb. Under netting, flattening a
   short-notional bot *buys*, so a name-based carve-out would let the kill
   switch be bypassed by the one command guaranteed to be used during an
   incident. It also fixes the converse: `set_target 0.0` on the operator bot
   is reducing and now passes, where a name-based rule would have blocked it.
3. **Provisional state mutates between orders in a tick.** Two bots each adding
   12% BTC against a frozen snapshot showing 10% both compute "22%, under the
   30% cap" and land at 34%. Exposure counts filled positions *plus* working
   orders *plus* resting protective orders.

The batch is evaluated in a deterministic order — exposure-reducing first, then
by `BotId` — so *which* order gets rejected is replayable.

## Registration

Compile-time via [`inventory`](https://docs.rs/inventory). A plugin
self-registers where it is defined — no central match statement, no dynamic
loading, no ABI problem, full type safety.

```rust
inventory::submit! {
    IndicatorPlugin { name: "ema", build: |p| Box::new(Ema::new(p.period)) }
}
```

Rust has no stable ABI, so "plugin" means a compiled-in trait impl in a
registry. Adding a venue is a module plus a registration plus a rebuild.
