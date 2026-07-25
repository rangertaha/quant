//! A **synthetic market-data source** — the generic signal engine, dressed as
//! ticks.
//!
//! Real venues are unavailable in CI, non-deterministic when they are, and
//! cannot be asked to misbehave on cue. The value series and the fault
//! injection both come from [`crate::synth`], which knows nothing about
//! markets; this module's whole job is to turn those values into [`Tick`]s and
//! those faults into the `Result` a real adapter would return, so it drops into
//! the same reconnect wrapper as a live feed.
//!
//! **Deliberately NOT a [`Venue`](crate::core::Venue).** A synthetic feed must
//! never be selectable where a real venue is expected, or generated prices
//! could reach a money path by a config typo. It is a standalone source that a
//! test (or an explicitly opted-in harness) drives directly.

use tokio::sync::mpsc;

use crate::core::event::Tick;
use crate::core::{Error, Price, Quantity, Result, Symbol};
use crate::synth::{Generator, Step};

pub use crate::synth::{Faults, Wave};

/// A generated feed: the value series, plus the size to report on every tick.
#[derive(Debug, Clone)]
pub struct Spec {
    /// The series and its fault injection — shape, pacing, seed, faults.
    pub signal: crate::synth::Spec,
    /// Size reported on every tick.
    pub size: f64,
}

impl Default for Spec {
    fn default() -> Self {
        Spec {
            signal: crate::synth::Spec::default(),
            size: 1.0,
        }
    }
}

impl Spec {
    /// A finite, instant series — the common test shape.
    pub fn finite(wave: Wave, count: u64) -> Spec {
        Spec {
            signal: crate::synth::Spec::finite(wave, count),
            size: 1.0,
        }
    }
}

fn decimal(what: &str, v: f64) -> Result<rust_decimal::Decimal> {
    rust_decimal::Decimal::try_from(v)
        .map_err(|e| Error::Other(anyhow::anyhow!("generator {what}: {e}")))
}

/// Stream generated ticks into `tx`, honouring the spec's waveform, pacing, and
/// fault injection.
///
/// Return values mirror a real adapter exactly, so this drops into the same
/// reconnect wrapper: `Ok(())` for a clean end, `Err(VenueUnavailable)` for a
/// venue error — and for `stall_after`, it simply never returns, holding the
/// channel open the way a half-open socket does.
pub async fn stream_ticks(spec: &Spec, symbol: &Symbol, tx: mpsc::Sender<Tick>) -> Result<()> {
    let gen = Generator::new(spec.signal.clone());
    let pacing = gen.pacing();
    for step in gen {
        match step {
            Step::Done => return Ok(()),
            Step::Fail(why) => return Err(Error::VenueUnavailable(format!("generator: {why}"))),
            Step::Stall => {
                // The half-open socket: alive, connected, silent, forever. `tx`
                // is held (not dropped) so the consumer sees an open-but-quiet
                // feed rather than an EOF.
                let _held = tx;
                std::future::pending::<()>().await;
                unreachable!("pending never completes");
            }
            Step::Emit { value, .. } => {
                if !pacing.is_zero() {
                    tokio::time::sleep(pacing).await;
                }
                let tick = Tick {
                    ts: chrono::Utc::now(),
                    symbol: symbol.clone(),
                    price: Price(decimal("price", value)?),
                    size: Quantity(decimal("size", spec.size)?),
                };
                if tx.send(tick).await.is_err() {
                    return Ok(()); // consumer gone — a clean stop, like a real adapter
                }
            }
        }
    }
    // The series always yields a terminal Step, so falling out here is
    // unreachable; treating a missing ending as a clean close keeps the adapter
    // contract total rather than panicking on a state that cannot occur.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::Faults;
    use std::time::Duration;

    fn sym() -> Symbol {
        Symbol::new("TEST-USD").unwrap()
    }

    async fn collect(spec: Spec) -> (Vec<Tick>, Result<()>) {
        let (tx, mut rx) = mpsc::channel(256);
        let s = sym();
        let task = tokio::spawn(async move { stream_ticks(&spec, &s, tx).await });
        let mut out = Vec::new();
        while let Some(t) = rx.recv().await {
            out.push(t);
        }
        (out, task.await.unwrap())
    }

    fn spec_with(faults: Faults) -> Spec {
        Spec {
            signal: crate::synth::Spec {
                faults,
                ..crate::synth::Spec::finite(Wave::Flat, 100)
            },
            size: 1.0,
        }
    }

    /// The dressing is this module's whole job: the generated value becomes the
    /// price, and the symbol and size come through unchanged. (The waveforms
    /// themselves are proven in [`crate::synth`].)
    #[tokio::test]
    async fn ticks_carry_the_generated_value_as_price_with_the_symbol_and_size() {
        let (ticks, r) = collect(Spec {
            signal: crate::synth::Spec::finite(Wave::Ramp, 4),
            size: 2.5,
        })
        .await;
        assert!(r.is_ok());
        let prices: Vec<f64> = ticks
            .iter()
            .map(|t| t.price.0.try_into().unwrap_or(f64::NAN))
            .collect();
        assert_eq!(prices, vec![100.0, 101.0, 102.0, 103.0]);
        for t in &ticks {
            assert_eq!(t.symbol, sym());
            assert_eq!(t.size.0, rust_decimal::Decimal::try_from(2.5).unwrap());
        }
    }

    /// An injected fault must arrive as the error a REAL adapter returns, or the
    /// reconnect wrapper under test would not be taking the path it takes live.
    #[tokio::test]
    async fn an_injected_error_surfaces_as_a_venue_error_after_the_requested_ticks() {
        let (ticks, r) = collect(spec_with(Faults {
            error_after: Some(3),
            ..Faults::default()
        }))
        .await;
        assert_eq!(ticks.len(), 3, "emits, then fails");
        match r {
            Err(Error::VenueUnavailable(m)) => assert!(m.contains("injected error"), "{m}"),
            other => panic!("expected a venue error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_injected_close_ends_cleanly() {
        let (ticks, r) = collect(spec_with(Faults {
            close_after: Some(2),
            ..Faults::default()
        }))
        .await;
        assert_eq!(ticks.len(), 2);
        assert!(r.is_ok(), "a clean close, like a server hangup");
    }

    /// The point of the generator: reproduce a HALF-OPEN socket and prove the
    /// feed idle bound turns it into a reconnect instead of a silent freeze.
    #[tokio::test]
    async fn a_stalled_feed_is_caught_by_the_idle_bound() {
        let (tx, mut rx) = mpsc::channel::<Tick>(8);
        let spec = spec_with(Faults {
            stall_after: Some(2),
            ..Faults::default()
        });
        let s = sym();
        // Drive it through the real wrapper the live feeds use.
        let task = tokio::spawn(async move {
            super::super::with_idle_timeout(
                Duration::from_millis(60),
                crate::core::Venue::Coinbase,
                tx,
                |itx| async move { stream_ticks(&spec, &s, itx).await },
            )
            .await
        });
        let mut seen = 0;
        while let Some(_t) = rx.recv().await {
            seen += 1;
        }
        assert_eq!(seen, 2, "the ticks before the stall still arrive");
        match task.await.unwrap() {
            Err(Error::VenueUnavailable(m)) => {
                assert!(m.contains("half-open"), "detected as a stall: {m}")
            }
            other => panic!("a stalled feed must fail the idle bound, got {other:?}"),
        }
    }
}
