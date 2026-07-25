//! **Synthetic signal generation** — deterministic values, and failures on cue.
//!
//! A test needs two things a real source cannot give it: the same series every
//! run, and the ability to misbehave when asked. This module is that engine, and
//! it knows nothing about any domain — it produces `f64` values and fault
//! outcomes from a spec. What those values *mean* is the caller's business: the
//! market-data generator dresses them as ticks, the dataflow
//! [`signal_source`](crate::dataflow::builtin) dresses them as kernel Events.
//!
//! Keeping one engine matters because the FAULTS are the reason it exists. If
//! each consumer re-implemented "stall after N", the half-open-socket case
//! would drift apart between them, and the resilience path proven in one would
//! not be the path exercised in the other.
//!
//! Everything here is pure and synchronous. Pacing is *reported*
//! ([`Generator::pacing`]) rather than performed, so the caller owns its own
//! sleeping and a test can drive the whole series instantly.

use std::time::Duration;

/// The shape of the generated series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Wave {
    /// A flat line at `start` — the "quiet source" case, useful for proving a
    /// stall detector does NOT fire on legitimately idle-but-alive producers.
    Flat,
    /// A seeded random walk: ±`step` per emission, reproducible from `seed`.
    #[default]
    RandomWalk,
    /// A sine oscillation of amplitude `step` with period `period` emissions —
    /// gives a consumer predictable crossings to act on.
    Sine,
    /// A monotonic ramp of `step` per emission (a trend).
    Ramp,
    /// A square wave: `period` emissions at `start`, then `period` at
    /// `start + step`, repeating — clean, unambiguous crossings.
    Square,
}

impl Wave {
    /// Parse a wave name from configuration. Unknown names are the caller's to
    /// reject — this returns `None` rather than silently picking a default,
    /// because a typo that quietly produced a flat line would look like a
    /// working source that never triggers anything.
    pub fn parse(s: &str) -> Option<Wave> {
        match s.trim().to_ascii_lowercase().as_str() {
            "flat" => Some(Wave::Flat),
            "random_walk" | "randomwalk" | "walk" => Some(Wave::RandomWalk),
            "sine" => Some(Wave::Sine),
            "ramp" => Some(Wave::Ramp),
            "square" => Some(Wave::Square),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Wave::Flat => "flat",
            Wave::RandomWalk => "random_walk",
            Wave::Sine => "sine",
            Wave::Ramp => "ramp",
            Wave::Square => "square",
        }
    }
}

/// How the generated source should MISBEHAVE, so resilience paths can be
/// exercised on demand. All counts are emissions so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Faults {
    /// Fail after this many emissions (a source error).
    pub error_after: Option<u64>,
    /// Finish cleanly after this many emissions (an orderly end of stream).
    pub close_after: Option<u64>,
    /// After this many emissions, stop producing but DO NOT end — forever. This
    /// is the half-open socket: no error, no EOF, just silence. It is the
    /// failure that hangs a naive reader, and the one an idle bound exists to
    /// catch.
    pub stall_after: Option<u64>,
    /// Wait this long before each emission (a slow producer / high latency).
    pub delay: Option<Duration>,
}

/// A generated series: what to produce, how fast, and how it should fail.
#[derive(Debug, Clone)]
pub struct Spec {
    pub wave: Wave,
    /// The starting value.
    pub start: f64,
    /// Per-emission movement: the walk step, the sine amplitude, the ramp
    /// slope, or the square-wave height.
    pub step: f64,
    /// Emissions per cycle for [`Wave::Sine`] / [`Wave::Square`].
    pub period: u64,
    /// Seed for [`Wave::RandomWalk`] — the same seed always yields the same
    /// series, so a failing test reproduces exactly.
    pub seed: u64,
    /// Stop after this many emissions (`None` = until the consumer goes away).
    pub count: Option<u64>,
    /// Gap between emissions. Zero produces as fast as the consumer accepts.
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

    /// The value at emission `i` (0-based), given the running PRNG state and the
    /// previous value. Pure apart from the walk's state, so a series is fully
    /// determined by the spec.
    fn value_at(&self, i: u64, rng: &mut Lcg, last: f64) -> f64 {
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

/// What the generator wants the caller to do next.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Produce this value (the `n`th, 0-based).
    Emit { i: u64, value: f64 },
    /// The series ended cleanly.
    Done,
    /// The source failed, with this reason.
    Fail(String),
    /// Produce nothing, ever, but stay alive — the half-open case. The caller
    /// must hold its channel open and park.
    Stall,
}

/// A tiny deterministic PRNG (LCG). Vendored rather than pulled in: the point is
/// REPRODUCIBILITY, and a fixed, documented recurrence is easier to trust than a
/// dependency whose stream could change between versions.
pub struct Lcg(u64);

impl Lcg {
    pub fn new(seed: u64) -> Lcg {
        // Avoid the all-zero state, which would never advance.
        Lcg(seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1))
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
    /// Use a high bit: the low bits of an LCG have short periods.
    pub fn next_bool(&mut self) -> bool {
        (self.next_u64() >> 33) & 1 == 1
    }
    /// A fraction in `[0, 1)`, taken from the high bits.
    pub fn next_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// A running series. Call [`next`](Generator::next) for each step and act on the
/// [`Step`] it returns; consult [`pacing`](Generator::pacing) for how long to
/// wait first.
pub struct Generator {
    spec: Spec,
    rng: Lcg,
    last: f64,
    emitted: u64,
    /// A terminal [`Step`] has been yielded. The series yields its values, then
    /// exactly ONE terminal step, then nothing — so a consumer that keeps
    /// pulling gets `None` rather than an endless repeat of the ending.
    finished: bool,
}

impl Generator {
    pub fn new(spec: Spec) -> Generator {
        let rng = Lcg::new(spec.seed);
        let last = spec.start;
        Generator {
            spec,
            rng,
            last,
            emitted: 0,
            finished: false,
        }
    }

    /// How long to wait before the next emission — the configured interval plus
    /// any injected delay. Reported, not slept, so the caller owns its timer and
    /// a test can drive the series instantly.
    pub fn pacing(&self) -> Duration {
        self.spec.interval + self.spec.faults.delay.unwrap_or(Duration::ZERO)
    }

    /// How many values have been emitted so far.
    pub fn emitted(&self) -> u64 {
        self.emitted
    }

    /// Compute the next step. Faults are checked BEFORE emitting, so
    /// `*_after: 0` fires immediately, and in a fixed order (close, error,
    /// stall) so a spec setting several is deterministic rather than
    /// order-of-field dependent.
    fn advance(&mut self) -> Step {
        let n = self.emitted;
        if self.spec.count.is_some_and(|c| n >= c) {
            return Step::Done;
        }
        if self.spec.faults.close_after.is_some_and(|c| n >= c) {
            return Step::Done;
        }
        if self.spec.faults.error_after.is_some_and(|c| n >= c) {
            return Step::Fail(format!("injected error after {n} emission(s)"));
        }
        if self.spec.faults.stall_after.is_some_and(|c| n >= c) {
            return Step::Stall;
        }
        let value = self.spec.value_at(n, &mut self.rng, self.last);
        self.last = value;
        self.emitted += 1;
        Step::Emit { i: n, value }
    }
}

/// A generated series IS a sequence, so it is an [`Iterator`] rather than a
/// look-alike with its own `next`. Consumers get `for`, `take`, `collect`, and
/// every other adapter for free, and no reader has to check whether this
/// particular `next` means what `next` normally means.
///
/// It yields each value as [`Step::Emit`], then exactly ONE terminal step
/// ([`Step::Done`] / [`Step::Fail`] / [`Step::Stall`]) describing HOW it ended,
/// then `None`. The ending is part of the sequence because for a fault-injecting
/// source the ending is the interesting part.
impl Iterator for Generator {
    type Item = Step;

    fn next(&mut self) -> Option<Step> {
        if self.finished {
            return None;
        }
        let step = self.advance();
        if !matches!(step, Step::Emit { .. }) {
            self.finished = true;
        }
        Some(step)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drive a spec to its conclusion, returning the values and how it ended.
    fn drive(spec: Spec, cap: usize) -> (Vec<f64>, Step) {
        let mut g = Generator::new(spec);
        let mut out = Vec::new();
        for _ in 0..cap {
            match g.next() {
                Some(Step::Emit { value, .. }) => out.push(value),
                Some(end) => {
                    assert_eq!(g.next(), None, "the terminal step is the last one");
                    return (out, end);
                }
                None => panic!("ended without a terminal step"),
            }
        }
        panic!("did not terminate within {cap} steps");
    }

    #[test]
    fn each_waveform_has_its_documented_shape() {
        let (flat, end) = drive(Spec::finite(Wave::Flat, 4), 64);
        assert_eq!(flat, vec![100.0; 4]);
        assert_eq!(end, Step::Done);

        let (ramp, _) = drive(Spec::finite(Wave::Ramp, 4), 64);
        assert_eq!(ramp, vec![100.0, 101.0, 102.0, 103.0]);

        // A square wave alternates every `period` emissions.
        let (square, _) = drive(
            Spec {
                period: 2,
                ..Spec::finite(Wave::Square, 8)
            },
            64,
        );
        assert_eq!(
            square,
            vec![100.0, 100.0, 101.0, 101.0, 100.0, 100.0, 101.0, 101.0]
        );

        // A sine returns to its start after one full period.
        let (sine, _) = drive(
            Spec {
                period: 4,
                ..Spec::finite(Wave::Sine, 5)
            },
            64,
        );
        assert!((sine[0] - 100.0).abs() < 1e-9);
        assert!((sine[1] - 101.0).abs() < 1e-9);
        assert!((sine[4] - sine[0]).abs() < 1e-9);
    }

    /// The whole point of a seeded walk: the same seed replays exactly, and a
    /// different one diverges.
    #[test]
    fn a_random_walk_is_reproducible_from_its_seed() {
        let spec = Spec::finite(Wave::RandomWalk, 32);
        let (a, _) = drive(spec.clone(), 64);
        let (b, _) = drive(spec.clone(), 64);
        assert_eq!(a, b);
        let (c, _) = drive(
            Spec {
                seed: 7,
                ..spec.clone()
            },
            64,
        );
        assert_ne!(a, c);
        // Every step moves by exactly ±step.
        for pair in a.windows(2) {
            assert!((pair[1] - pair[0]).abs() - 1.0 < 1e-9);
        }
    }

    #[test]
    fn faults_fire_before_the_emission_they_are_counted_at() {
        let (v, end) = drive(
            Spec {
                faults: Faults {
                    error_after: Some(3),
                    ..Faults::default()
                },
                ..Spec::finite(Wave::Ramp, 100)
            },
            64,
        );
        assert_eq!(v.len(), 3, "three emitted, then the failure");
        assert!(matches!(end, Step::Fail(_)), "{end:?}");

        let (v, end) = drive(
            Spec {
                faults: Faults {
                    close_after: Some(2),
                    ..Faults::default()
                },
                ..Spec::finite(Wave::Ramp, 100)
            },
            64,
        );
        assert_eq!(v.len(), 2);
        assert_eq!(end, Step::Done);

        let (v, end) = drive(
            Spec {
                faults: Faults {
                    stall_after: Some(1),
                    ..Faults::default()
                },
                ..Spec::finite(Wave::Ramp, 100)
            },
            64,
        );
        assert_eq!(v.len(), 1);
        assert_eq!(end, Step::Stall, "alive, silent, forever");
    }

    /// `*_after: 0` fails on the very first step, with nothing emitted.
    #[test]
    fn a_zero_fault_fires_immediately() {
        for faults in [
            Faults {
                error_after: Some(0),
                ..Faults::default()
            },
            Faults {
                close_after: Some(0),
                ..Faults::default()
            },
            Faults {
                stall_after: Some(0),
                ..Faults::default()
            },
        ] {
            let (v, end) = drive(
                Spec {
                    faults,
                    ..Spec::finite(Wave::Ramp, 100)
                },
                64,
            );
            assert!(v.is_empty(), "nothing emitted before the fault: {end:?}");
        }
    }

    /// Pacing is the sum of the interval and any injected latency — and it is
    /// reported, never slept, so a test drives a paced series instantly.
    #[test]
    fn pacing_reports_the_interval_plus_injected_delay() {
        let g = Generator::new(Spec {
            interval: Duration::from_millis(10),
            faults: Faults {
                delay: Some(Duration::from_millis(5)),
                ..Faults::default()
            },
            ..Spec::default()
        });
        assert_eq!(g.pacing(), Duration::from_millis(15));
    }

    #[test]
    fn an_unknown_wave_name_is_rejected_rather_than_defaulted() {
        assert_eq!(Wave::parse("sine"), Some(Wave::Sine));
        assert_eq!(Wave::parse("  RANDOM_WALK "), Some(Wave::RandomWalk));
        assert_eq!(Wave::parse("sawtooth"), None);
        for w in [
            Wave::Flat,
            Wave::RandomWalk,
            Wave::Sine,
            Wave::Ramp,
            Wave::Square,
        ] {
            assert_eq!(Wave::parse(w.as_str()), Some(w), "round trip");
        }
    }
}
