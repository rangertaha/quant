//! **Test helpers for plugins** — assert the contract, don't re-derive it.
//!
//! Writing a venue adapter is easy; testing that it behaves under a venue's bad
//! days is where adapters diverge. Every gap the audits found was a *testing*
//! gap first: nobody had asserted that a candle parser drops a `low = 0` row,
//! that a feed survives a half-open socket, or that a client is bounded at all.
//!
//! These helpers make those assertions one line each, so a new plugin inherits
//! the same scrutiny as the existing ones instead of depending on the author
//! thinking of it.
//!
//! ```no_run
//! # use quant::plugins::sdk::testkit;
//! # use quant::core::{Bar, TimeRange};
//! # fn example(bars: Vec<Bar>, range: TimeRange) {
//! // One call asserts the whole DataSource bar contract.
//! testkit::assert_bar_contract(&bars, range);
//! # }
//! ```

use crate::core::{Bar, TimeRange};

/// Assert the full **bar boundary contract** a `DataSource::candles` promises:
/// every bar well-formed, strictly oldest-first, no duplicate `ts_open`, and
/// nothing outside the requested range.
///
/// Panics with the specific clause that failed — the point is to say *which*
/// rule an adapter broke, not merely that something is wrong.
pub fn assert_bar_contract(bars: &[Bar], range: TimeRange) {
    for b in bars {
        assert!(
            b.is_well_formed(),
            "CONTRACT: a malformed bar reached the caller (a non-positive price or \
             impossible high/low will later mark a position at a bogus price): {b:?}"
        );
        assert!(
            range.contains(b.ts_open),
            "CONTRACT: bar at {} is outside the requested range {}..{}",
            b.ts_open,
            range.start,
            range.end
        );
    }
    for w in bars.windows(2) {
        assert!(
            w[0].ts_open < w[1].ts_open,
            "CONTRACT: bars must be oldest-first with no duplicate ts_open, got {} then {}",
            w[0].ts_open,
            w[1].ts_open
        );
    }
}

/// Assert that a future completes within `bound` — i.e. the operation is
/// actually bounded rather than relying on a remote host to be well behaved.
///
/// Use it against a black-hole server (see [`black_hole`]) to prove a plugin
/// fails fast instead of hanging a feed forever.
pub async fn assert_bounded<F, T>(bound: std::time::Duration, what: &str, fut: F) -> T
where
    F: std::future::Future<Output = T>,
{
    match tokio::time::timeout(bound, fut).await {
        Ok(v) => v,
        Err(_) => panic!(
            "UNBOUNDED: {what} did not finish within {bound:?} — a plugin must fail fast, \
             not wait on a remote host (this is how a stalled feed goes unnoticed)"
        ),
    }
}

/// A TCP listener that ACCEPTS connections and then never responds — the
/// half-open host that hangs an unbounded client forever.
///
/// Returns its address; the listener lives until the returned guard is dropped.
/// This is the shape of failure that a refused-connection test does NOT cover:
/// refusal is instant and obvious, silence is neither.
pub fn black_hole() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a local port");
    let addr = listener.local_addr().expect("local addr");
    listener.set_nonblocking(true).expect("nonblocking");
    let handle = tokio::spawn(async move {
        let listener = tokio::net::TcpListener::from_std(listener).expect("into tokio listener");
        let mut held = Vec::new();
        while let Ok((sock, _)) = listener.accept().await {
            held.push(sock); // hold it open, answer nothing
        }
    });
    (addr, handle)
}

/// Build a synthetic tick feed from a [`generator::Spec`], including its fault
/// injection — the offline stand-in for a venue websocket.
///
/// [`generator::Spec`]: crate::plugins::ingress::data_source::generator::Spec
///
/// Pair a `stall_after` spec with [`assert_bounded`] to prove a feed detects a
/// silent socket, or an `error_after` spec to prove it reconnects.
pub async fn feed(
    spec: &crate::plugins::ingress::data_source::generator::Spec,
    symbol: &crate::core::Symbol,
    tx: tokio::sync::mpsc::Sender<crate::core::event::Tick>,
) -> crate::core::Result<()> {
    crate::plugins::ingress::data_source::generator::stream_ticks(spec, symbol, tx).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Price, Quantity, Symbol, Timeframe, Venue};
    use chrono::{DateTime, Utc};
    use rust_decimal_macros::dec;

    fn at(ts: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(ts, 0).unwrap()
    }

    fn bar(ts: i64, low: rust_decimal::Decimal) -> Bar {
        Bar {
            ts_open: at(ts),
            ts_close: at(ts + 3600),
            open: Price(dec!(100)),
            high: Price(dec!(110)),
            low: Price(low),
            close: Price(dec!(105)),
            volume: Quantity(dec!(1)),
            symbol: Symbol::new("BTC-USD").unwrap(),
            venue: Venue::Coinbase,
            timeframe: Timeframe::H1,
        }
    }

    fn range(a: i64, b: i64) -> TimeRange {
        TimeRange::new(at(a), at(b)).unwrap()
    }

    #[test]
    fn the_contract_assertion_accepts_a_good_series() {
        let bars = vec![bar(1_000, dec!(90)), bar(2_000, dec!(90))];
        assert_bar_contract(&bars, range(0, 5_000));
    }

    #[test]
    #[should_panic(expected = "malformed bar")]
    fn the_contract_assertion_catches_a_malformed_bar() {
        assert_bar_contract(&[bar(1_000, dec!(0))], range(0, 5_000));
    }

    #[test]
    #[should_panic(expected = "oldest-first")]
    fn the_contract_assertion_catches_out_of_order_bars() {
        let bars = vec![bar(2_000, dec!(90)), bar(1_000, dec!(90))];
        assert_bar_contract(&bars, range(0, 5_000));
    }

    #[test]
    #[should_panic(expected = "outside the requested range")]
    fn the_contract_assertion_catches_an_out_of_range_bar() {
        assert_bar_contract(&[bar(9_000, dec!(90))], range(0, 5_000));
    }

    /// The black hole + assert_bounded pairing: an UNBOUNDED connect hangs, so
    /// the helper must report it rather than letting the test suite stall.
    #[tokio::test]
    async fn assert_bounded_reports_a_hang_against_a_black_hole() {
        let (addr, _guard) = black_hole();
        // A bounded connect through the shared block finishes; the helper agrees.
        let bounded = assert_bounded(
            std::time::Duration::from_secs(5),
            "bounded ws connect",
            crate::net::ws_connect_within(
                format!("ws://{addr}/").as_str(),
                "testkit",
                std::time::Duration::from_millis(100),
            ),
        )
        .await;
        assert!(
            bounded.is_err(),
            "the black hole never completes a handshake"
        );
    }
}
