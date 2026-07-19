// EMA trend, three exposure tiers.
//
// The sma_cross example is all-or-nothing: 100% long or flat. This one holds a
// half position in a weak uptrend and a full position in a strong one, using
// EMAs instead of SMAs. Three discrete target levels — 0, 0.5, 1.0 — so it only
// re-trades when the trend's strength crosses a tier, not on every wiggle.
//
// It also shows that a bot is a STATELESS function of the bar: it sees the
// indicator values and the close, and nothing else — not its own position, not
// the clock, not the venue. `on_bar` returns a TARGET, a fraction of this bot's
// capital; it cannot place or size an order. See docs/bots.md.

fn config() {
    #{
        instrument: "BTC-USD",
        timeframe:  "1h",
        indicators: #{
            fast: ema(12),
            slow: ema(26),
        },
    }
}

fn on_bar(ctx) {
    // How far the fast EMA is above the slow, as a fraction of price.
    let spread = (ctx.fast - ctx.slow) / ctx.slow;

    if spread >= 0.01 {
        1.0        // strong uptrend — fully invested
    } else if spread > 0.0 {
        0.5        // weak uptrend — half in
    } else {
        0.0        // downtrend — flat (spot: no shorting)
    }
}
