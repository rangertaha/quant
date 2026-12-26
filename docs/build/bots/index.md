# Bots

> **Status: mixed.** The Rhai host, `config()`/`on_bar()`, sleeves, and the
> indicator API are implemented (`src/script/`). **Signals are now wired into
> the live loop** (M7): `subscribe:` in `config()`, `ctx.signal(name)`,
> `ctx.signal_or(name, default)`, and `ctx.publish(name, value)` all work; the
> supervisor stages subscribed signals through the one-bar visibility lag before
> `on_bar` and drains publications after, and an optional `on_signal(ctx, sig)`
> fires on arrival for an immediate reaction. What remains is `on_command` and
> `on_timer`, which depend on `Command`/`Timer` events that the loop does not
> carry yet, and `ctx.target(x)`/`ctx.current_target()` — a handler still sets a
> target by **returning a bare float**, not by calling `ctx.target()`.
> See [index.md](index.md).

A bot is a sandboxed [Rhai](https://rhai.rs) script plus a config entry. The
same script runs unchanged in backtest, paper, and live.

## Anatomy

```rhai
fn config() {
    #{
        instrument: "BTC-USD",       // resolves to a venue via deploy config
        timeframe:  "1h",
        indicators: #{ fast: ema(12), slow: ema(26), rsi: rsi(14) },
        subscribe:  ["funding_rate", "regime"],
    }
}

fn on_bar(ctx) {
    if ctx.signal("regime") == "risk_off" { ctx.target(0.0); return; }

    if ctx.fast > ctx.slow && ctx.rsi < 70 { ctx.target(1.0) }
    else if ctx.fast < ctx.slow           { ctx.target(0.0) }
}

fn on_signal(ctx, sig) {          // optional — react immediately
    if sig.name == "funding_rate" && sig.value > 0.01 { ctx.target(0.0) }
}

fn on_command(ctx, cmd) {         // optional — operator commands
    if cmd.name == "half" { ctx.target(ctx.current_target() * 0.5) }
}
```

> **What runs today is close, with two differences.** A handler **returns a bare
> float** rather than calling `ctx.target(x)`; a non-float return means "no
> change," and the value is clamped to `[-1, 1]`. `ctx` exposes the declared
> indicators, `close`, and — since M7 — `ctx.signal(name)` / `ctx.signal_or` /
> `ctx.publish`. Handlers: `config()`, `on_bar(ctx)`, and the optional
> `on_signal(ctx, sig)`. The only indicators are `sma` and `ema`. Still not
> built: `on_command`, `on_timer`, and `ctx.current_target()`. The two runnable
> examples below use only what exists.

### Runnable examples

Two verified strategies live in [`strategies/`](../../../strategies/); both are what
`docs/quickstart.md` runs against real data.

**`btc_sma.rhai`** — the minimal bot. All-or-nothing on an SMA crossover:

```rhai
fn config() {
    #{ instrument: "BTC-USD", timeframe: "1h",
       indicators: #{ fast: sma(20), slow: sma(50) } }
}

fn on_bar(ctx) {
    if ctx.fast > ctx.slow { 1.0 } else { 0.0 }
}
```

**`btc_ema_band.rhai`** — three exposure tiers from one EMA spread, showing a
*fractional* target and that a bot is a stateless function of the bar (it never
reads its own position):

```rhai
fn on_bar(ctx) {
    let spread = (ctx.fast - ctx.slow) / ctx.slow;
    if      spread >= 0.01 { 1.0 }   // strong trend — full
    else if spread >  0.0  { 0.5 }   // weak trend — half
    else                   { 0.0 }   // flat
}
```

Run either with `quant backtest BTC-USD --bot strategies/<file>.rhai`.

## `target()`, not `buy()`

`ctx.target(x)` sets the desired position as a fraction of **this bot's capital
sleeve** — not total equity, not an order.

A script **cannot** place an order, size a position, name a broker, see other
bots' positions, or touch the network, disk, or credentials. It states intent;
everything downstream is Rust.

This is what makes accepting submitted scripts into a live process defensible:
a bad script is a bad trade, never a blown account.

## Protective orders

A scalar target cannot express "with a stop at 58000." Making bots manage stop
orders themselves would put order lifecycle back inside scripts, undoing the
constraint that makes the risk gate unavoidable.

Instead, protective orders are **declarative and engine-maintained**:

```rhai
fn on_bar(ctx) {
    if ctx.fast > ctx.slow {
        ctx.target(1.0);
        ctx.stop_loss(#{ pct: 0.02 });        // or #{ price: 58000 }
        ctx.take_profit(#{ pct: 0.05 });
        ctx.trail(#{ pct: 0.03 });            // optional trailing stop
    } else {
        ctx.target(0.0);                       // protective orders auto-cancel
    }
}
```

The engine owns the lifecycle: places the protective order once the entry
fills, moves it on a trailing update, cancels it when the position closes or
the target changes, and re-establishes it after a restart. A bot declares
intent; it never tracks an order id.

Protective orders pass the same risk gate. A stop is exposure-reducing, so it
is permitted even when the kill switch is engaged — the same carve-out as
`flatten`.

Backtests simulate protective orders against bar highs/lows using the
configured fill model, with the conservative assumption that **stop before
target** when a single bar touches both.

## Contents

- [Capital sleeves, risk tiers, and indicators](sleeves.md)
- [Netting: two bots, one instrument](netting.md)
- [Signals](signals.md)
- [Commands](commands.md)
- [Restart, lifecycle, and validation](lifecycle.md)
