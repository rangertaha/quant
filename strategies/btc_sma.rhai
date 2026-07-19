// A moving-average crossover.
//
// `target()` is a fraction of this bot's capital. A script cannot place an
// order, size a position, name a venue, or reach the network, disk or
// credentials — so a bad script is a bad trade, never a blown account.

fn config() {
    #{
        instrument: "BTC-USD",
        timeframe:  "1h",
        indicators: #{
            fast: sma(20),
            slow: sma(50),
        },
    }
}

fn on_bar(ctx) {
    if ctx.fast > ctx.slow {
        1.0        // fully allocated
    } else {
        0.0        // flat
    }
}
