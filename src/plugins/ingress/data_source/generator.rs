//! A **synthetic signal generator** — a deterministic, offline market-data
//! source for testing.
//!
//! Real venues are unavailable in CI, non-deterministic when they are, and
//! cannot be asked to misbehave on cue. This generator produces a reproducible
//! tick stream from parameters, and — just as importantly — can INJECT THE
//! FAILURES the resilience paths exist for: an error, a clean close, a slow
//! feed, and a silent stall (a half-open socket, which is the failure that
//! hides). That makes the reconnect/idle-timeout machinery testable rather than
//! merely reasoned about.
//!
//! **Deliberately NOT a [`Venue`](crate::core::Venue).** A synthetic feed must
//! never be selectable where a real venue is expected, or generated prices
//! could reach a money path by a config typo. It is a standalone source that a
//! test (or an explicitly opted-in harness) drives directly.

use std::time::Duration;

use tokio::sync::mpsc;

use crate::core::event::Tick;
use crate::core::{Error, Price, Quantity, Result, Symbol};

/// The shape of the generated price series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Wave {
    /// A flat line at `start` — the "quiet market" case, useful for proving a
    /// stall detector does NOT fire on legitimately idle-but-alive feeds.
    Flat,
    /// A seeded random walk: ±`step` per tick, reproducible from `seed`.
    #[default]
    RandomWalk,
    /// A sine oscillation of amplitude `step` with period `period` ticks —
    /// gives a strategy predictable crossings to act on.
    Sine,
    /// A monotonic ramp of `step` per tick (a trend).
    Ramp,
    /// A square wave: `period` ticks at `start`, then `period` at
    /// `start + step`, repeating — clean, unambiguous crossings.
    Square,
}

/// How the generated feed should MISBEHAVE, so the resilience paths can be
/// exercised on demand. All are counted in ticks emitted so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Faults {
    /// Return `VenueUnavailable` after this many ticks (a venue error).
    pub error_after: Option<u64>,
    /// Return `Ok(())` after this many ticks (a clean server close).
    pub close_after: Option<u64>,
    /// After this many ticks, stop emitting but STAY CONNECTED, forever. This
    /// is the half-open socket: no error, no EOF, just silence — the case that
    /// hangs a naive reader and that the feed idle bound exists to catch.
    pub stall_after: Option<u64>,
    /// Sleep this long before each tick (a slow feed / high latency).
    pub delay: Option<Duration>,
}

/// A generated feed: what to emit, how fast, and how it should fail.
#[derive(Debug, Clone)]
pub struct Spec {
    pub wave: Wave,
    /// Starting price, in whole units.
    pub start: f64,
    /// Per-tick movement: the walk step, the sine amplitude, the ramp slope, or
    /// the square-wave height.
    pub step: f64,
    /// Ticks per cycle for [`Wave::Sine`] / [`Wave::Square`].
    pub period: u64,
    /// Size reported on every tick.
    pub size: f64,
    /// Seed for [`Wave::RandomWalk`] — the same seed always yields the same
    /// series, so a failing test reproduces exactly.
    pub seed: u64,
    /// Stop after this many ticks (`None` = until the consumer goes away).
    pub count: Option<u64>,
    /// Gap between ticks. Zero streams as fast as the consumer accepts.
    pub interval: Duration,
    pub faults: Faults,
}

impl Default for Spec {
    fn default() -> Self {
        Spec {
            wave: Wave::default(),
            start: 100.0,
            step: 1.0,
            period: 10,
            size: 1.0,
            seed: 42,
            count: None,
            interval: Duration::ZERO,
            faults: Faults::default(),
        }
    }
}

impl Spec {
    /// A finite, instant series — the common test shape.
    pub fn finite(wave: Wave, count: u64) -> Spec {
        Spec {
            wave,
            count: Some(count),
            ..Spec::default()
        }
    }

    /// The price at tick `i` (0-based), given a running PRNG state for the
    /// random walk. Pure apart from the walk's state, so a series is fully
    /// determined by the spec.
    fn price_at(&self, i: u64, rng: &mut Lcg, last: f64) -> f64 {
        match self.wave {
            Wave::Flat => self.start,
            Wave::Ramp => self.start + self.step * i as f64,
            Wave::Sine => {
                let period = self.period.max(1) as f64;
                self.start + self.step * (std::f64::consts::TAU * (i as f64) / period).sin()
            }
            Wave::Square => {
                let period = self.period.max(1);
                if (i / period) % 2 == 0 {
                    self.start
                } else {
                    self.start + self.step
                }
            }
            // ± step, seeded — a reproducible walk, never a real RNG.
            Wave::RandomWalk => {
                let base = if i == 0 { self.start } else { last };
                if rng.next_bool() {
                    base + self.step
                } else {
                    base - self.step
                }
            }
        }
    }
}

/// A tiny deterministic PRNG (LCG). Vendored rather than pulled in: the point
/// is REPRODUCIBILITY, and a fixed, documented recurrence is easier to trust
/// than a dependency whose stream could change between versions.
struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Lcg {
        // Avoid the all-zero state, which would never advance.
        Lcg(seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1))
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
    fn next_bool(&mut self) -> bool {
        // Use a high bit: the low bits of an LCG have short periods.
        (self.next_u64() >> 33) & 1 == 1
    }
}

/// Stream generated ticks into `tx`, honouring the spec's waveform, pacing, and
/// fault injection.
///
/// Return values mirror a real adapter exactly, so this drops into the same
/// reconnect wrapper: `Ok(())` for a clean end, `Err(VenueUnavailable)` for a
/// venue error — and for `stall_after`, it simply never returns, holding the
/// channel open the way a half-open socket does.
pub async fn stream_ticks(spec: &Spec, symbol: &Symbol, tx: mpsc::Sender<Tick>) -> Result<()> {
    let mut rng = Lcg::new(spec.seed);
    let mut last = spec.start;
    let mut emitted: u64 = 0;

    loop {
        if spec.count.is_some_and(|n| emitted >= n) {
            return Ok(());
        }
        // Faults are checked BEFORE emitting, so `*_after: 0` fails immediately.
        if spec.faults.close_after.is_some_and(|n| emitted >= n) {
            return Ok(());
        }
        if spec.faults.error_after.is_some_and(|n| emitted >= n) {
            return Err(Error::VenueUnavailable(format!(
                "generator: injected error after {emitted} tick(s)"
            )));
        }
        if spec.faults.stall_after.is_some_and(|n| emitted >= n) {
            // The half-open socket: alive, connected, silent, forever. `tx` is
            // held (not dropped) so the consumer sees an open-but-quiet feed.
            let _held = tx;
            std::future::pending::<()>().await;
            unreachable!("pending never completes");
        }
        if let Some(d) = spec.faults.delay {
            tokio::time::sleep(d).await;
        }
        if !spec.interval.is_zero() {
            tokio::time::sleep(spec.interval).await;
        }

        let px = spec.price_at(emitted, &mut rng, last);
        last = px;
        let tick = Tick {
            ts: chrono::Utc::now(),
            symbol: symbol.clone(),
            price: Price(
                rust_decimal::Decimal::try_from(px)
                    .map_err(|e| Error::Other(anyhow::anyhow!("generator price: {e}")))?,
            ),
            size: Quantity(
                rust_decimal::Decimal::try_from(spec.size)
                    .map_err(|e| Error::Other(anyhow::anyhow!("generator size: {e}")))?,
            ),
        };
        if tx.send(tick).await.is_err() {
            return Ok(()); // consumer gone — a clean stop, like a real adapter
        }
        emitted += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sym() -> Symbol {
        Symbol::new("TEST-USD").unwrap()
    }

    async fn collect(spec: Spec) -> (Vec<f64>, Result<()>) {
        let (tx, mut rx) = mpsc::channel(256);
        let s = sym();
        let task = tokio::spawn(async move { stream_ticks(&spec, &s, tx).await });
        let mut out = Vec::new();
        while let Some(t) = rx.recv().await {
            out.push(t.price.0.try_into().unwrap_or(f64::NAN));
        }
        (out, task.await.unwrap())
    }

    #[tokio::test]
    async fn waveforms_have_their_documented_shapes() {
        let (flat, r) = collect(Spec::finite(Wave::Flat, 4)).await;
        assert!(r.is_ok());
        assert_eq!(flat, vec![100.0, 100.0, 100.0, 100.0]);

        let (ramp, _) = collect(Spec::finite(Wave::Ramp, 4)).await;
        assert_eq!(ramp, vec![100.0, 101.0, 102.0, 103.0]);

        // Square: `period` low, then `period` high.
        let (sq, _) = collect(Spec {
            period: 2,
            ..Spec::finite(Wave::Square, 6)
        })
        .await;
        assert_eq!(sq, vec![100.0, 100.0, 101.0, 101.0, 100.0, 100.0]);

        // Sine starts at the midpoint and comes back to it after a full period.
        let (sine, _) = collect(Spec {
            period: 4,
            ..Spec::finite(Wave::Sine, 5)
        })
        .await;
        assert!((sine[0] - 100.0).abs() < 1e-9);
        assert!((sine[1] - 101.0).abs() < 1e-9, "quarter period is the peak");
        assert!((sine[4] - 100.0).abs() < 1e-9, "back to the midpoint");
    }

    #[tokio::test]
    async fn a_random_walk_is_reproducible_from_its_seed() {
        let spec = Spec {
            seed: 7,
            ..Spec::finite(Wave::RandomWalk, 20)
        };
        let (a, _) = collect(spec.clone()).await;
        let (b, _) = collect(spec).await;
        assert_eq!(a, b, "the same seed replays the same series exactly");
        // A different seed diverges (otherwise the seed does nothing).
        let (c, _) = collect(Spec {
            seed: 8,
            ..Spec::finite(Wave::RandomWalk, 20)
        })
        .await;
        assert_ne!(a, c);
        // Every step moved by exactly `step`.
        for w in a.windows(2) {
            assert!((((w[1] - w[0]).abs()) - 1.0).abs() < 1e-9);
        }
    }

    #[tokio::test]
    async fn an_injected_error_surfaces_after_the_requested_ticks() {
        let (ticks, r) = collect(Spec {
            faults: Faults {
                error_after: Some(3),
                ..Faults::default()
            },
            ..Spec::finite(Wave::Flat, 100)
        })
        .await;
        assert_eq!(ticks.len(), 3, "emits, then fails");
        match r {
            Err(Error::VenueUnavailable(m)) => assert!(m.contains("injected error")),
            other => panic!("expected a venue error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_injected_close_ends_cleanly() {
        let (ticks, r) = collect(Spec {
            faults: Faults {
                close_after: Some(2),
                ..Faults::default()
            },
            ..Spec::finite(Wave::Flat, 100)
        })
        .await;
        assert_eq!(ticks.len(), 2);
        assert!(r.is_ok(), "a clean close, like a server hangup");
    }

    /// The point of the generator: reproduce a HALF-OPEN socket and prove the
    /// feed idle bound turns it into a reconnect instead of a silent freeze.
    #[tokio::test]
    async fn a_stalled_feed_is_caught_by_the_idle_bound() {
        let (tx, mut rx) = mpsc::channel::<Tick>(8);
        let spec = Spec {
            faults: Faults {
                stall_after: Some(2),
                ..Faults::default()
            },
            ..Spec::finite(Wave::Flat, 100)
        };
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
