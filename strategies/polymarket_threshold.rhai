// Polymarket threshold bot — the MVP strategy.
//
// Polymarket is a prediction market: a "price" is a PROBABILITY in 0..1, not a
// dollar amount. Stage A of the MVP feeds the live loop a synthesized bar whose
// close is the top-of-book MID probability of one CLOB token, so this bot reads
// `ctx.close` exactly like any other bot reads a price — no indicators needed.
//
// The rule is a contrarian band: go long when the market is cheap (the crowd
// prices the outcome as unlikely), step down as it gets richer, and go flat when
// it is expensive. Like every bot here it is a STATELESS function of the bar and
// returns a TARGET — a fraction of this bot's capital — which the sizer and risk
// gate turn into orders. It cannot place an order, size a position, name a venue,
// or reach the network, disk, or credentials. See docs/bots.md.
//
// `instrument` is the token as `PM-<token_id>` (see polymarket::token_id). Edit
// BUY_BELOW / SELL_ABOVE inline, the same way btc_sma sets `sma(20)` inline —
// config custom keys are not passed to on_bar, so the thresholds live here.

fn config() {
    #{
        instrument: "PM-<token_id>",   // Polymarket CLOB token id, PM-prefixed
        timeframe:  "1m",
    }
}

fn on_bar(ctx) {
    let p = ctx.close;          // top-of-book mid probability, 0..1

    if p < 0.40 {
        1.0                      // cheap — fully long
    } else if p > 0.60 {
        0.0                      // expensive — flat (spot: no shorting)
    } else {
        0.5                      // in the band — half position
    }
}
