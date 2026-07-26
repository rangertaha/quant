//! **Collatz as a data source** — a deterministic stream with learnable
//! structure.
//!
//! The Collatz map is `n/2` when `n` is even and `3n+1` when it is odd. Iterating
//! it produces a sequence that looks erratic and is completely reproducible from
//! its seed — no clock, no entropy, no network. That is the same property the
//! kernel demands of everything else: a replay must be the same run.
//!
//! ## Why it is a better test than noise
//!
//! Because it is **not** noise. `3n+1` on an odd `n` always gives an even number,
//! so a rise is ALWAYS followed by a fall. That is a rule a network can learn
//! exactly, from one feature, and it is the reason this stream can tell a working
//! backward pass from a broken one: on pure noise both look identical.
//!
//! The magnitudes vary with `n mod k`, so the direction is learnable and the size
//! is only partly so. A model that learns everything here has learned something
//! real about the generator — and nothing whatsoever about markets. This is a
//! test harness, not a simulation of anything.
//!
//! ## One sequence per symbol
//!
//! Each symbol carries its own `n`, its own seed and its own price. The
//! sequences are independent and interleave on one stream, which is what makes
//! this an honest exercise of the per-subject buffers in [`crate::series`] — a
//! generator with one sequence would let a subject-blind window look correct.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::event::{Event, Value};
use crate::node::Ports;
use crate::plugin::Plugin;

/// Where one symbol's sequence has got to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Seq {
    /// The current Collatz value.
    pub n: u64,
    /// What this sequence started from — restarts derive from it.
    pub seed: u64,
    /// The running price.
    pub price: f64,
    /// Steps taken, and how many times the sequence has been restarted.
    pub steps: u64,
    pub restarts: u64,
}

/// One sequence per symbol.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sequences {
    pub by_symbol: BTreeMap<String, Seq>,
    pub emitted: u64,
}

/// A stream of bars driven by one Collatz sequence per symbol.
pub struct Collatz {
    pulse: String,
    output: String,
    market: String,
    /// `(symbol, seed)`, in emission order.
    symbols: Vec<(String, u64)>,
    start_price: f64,
    rise: f64,
    fall: f64,
}

impl Collatz {
    pub fn new(pulse: &str, output: &str, symbols: &[(&str, u64)]) -> Collatz {
        Collatz {
            pulse: pulse.into(),
            output: output.into(),
            market: "collatz".into(),
            symbols: symbols
                .iter()
                .map(|(s, seed)| (s.to_string(), (*seed).max(2)))
                .collect(),
            start_price: 100.0,
            rise: 0.010,
            fall: 0.006,
        }
    }

    pub fn with_market(mut self, market: &str) -> Collatz {
        self.market = market.into();
        self
    }

    pub fn with_moves(mut self, rise: f64, fall: f64) -> Collatz {
        self.rise = rise;
        self.fall = fall;
        self
    }

    pub fn with_start_price(mut self, price: f64) -> Collatz {
        self.start_price = price;
        self
    }

    pub fn symbols(&self) -> impl Iterator<Item = &str> {
        self.symbols.iter().map(|(s, _)| s.as_str())
    }

    /// Advance one sequence and return the proportional move it implies.
    ///
    /// An odd `n` goes to `3n+1` — a rise — and the result is always even, so the
    /// next step is always a fall. That is the structure a model can find.
    ///
    /// The sequence restarts on reaching 1, and on the overflow `3n+1` can reach
    /// for a large `n`. Restarting rather than saturating keeps the map exact:
    /// a saturated value would no longer be a Collatz trajectory, and the
    /// learnable rule would quietly stop holding.
    fn step(&self, seq: &mut Seq) -> f64 {
        if seq.n <= 1 {
            seq.restarts += 1;
            seq.n = seq.seed.wrapping_add(seq.restarts).max(2);
        }
        let odd = seq.n % 2 == 1;
        let next = if odd {
            seq.n.checked_mul(3).and_then(|v| v.checked_add(1))
        } else {
            Some(seq.n / 2)
        };
        let Some(next) = next else {
            seq.restarts += 1;
            seq.n = seq.seed.wrapping_add(seq.restarts).max(2);
            return 0.0; // a restart is not a move
        };
        // Magnitude varies with the value, so the SIZE of a move is only partly
        // predictable while its DIRECTION is exactly predictable.
        let scale = 1.0 + (seq.n % 4) as f64 / 4.0;
        seq.n = next;
        seq.steps += 1;
        if odd {
            self.rise * scale
        } else {
            -self.fall * scale
        }
    }

    /// The bar one step produces. `high`/`low` bracket the move, and volume
    /// rises with its size — a correlation a model can use, put there on
    /// purpose.
    fn bar(&self, symbol: &str, seq: &Seq, open: f64, ts: i64) -> Event {
        let close = seq.price;
        let (hi, lo) = if close >= open {
            (close, open)
        } else {
            (open, close)
        };
        let wiggle = 1.0 + (seq.n % 7) as f64 / 10_000.0;
        Event::new(&self.output, ts)
            .tag("market", &self.market)
            .tag("symbol", symbol)
            .field("open", Value::Float(open))
            .field("high", Value::Float(hi * wiggle))
            .field("low", Value::Float(lo / wiggle))
            .field("close", Value::Float(close))
            .field(
                "vol",
                Value::Float(1_000.0 * (1.0 + 40.0 * (close / open - 1.0).abs())),
            )
    }
}

impl Plugin for Collatz {
    type State = Sequences;

    fn ports(&self) -> Ports {
        Ports::new(&[&self.pulse], &[&self.output])
    }

    /// One pulse produces one bar per symbol, always in the configured order —
    /// so the interleaving a subject-keyed buffer has to cope with is present,
    /// and is the same on every run.
    fn handle(&self, state: &mut Sequences, ev: &Event, out: &mut Vec<Event>) {
        for (symbol, seed) in &self.symbols {
            let seq = state.by_symbol.entry(symbol.clone()).or_insert(Seq {
                n: *seed,
                seed: *seed,
                price: self.start_price,
                steps: 0,
                restarts: 0,
            });
            let open = seq.price;
            let delta = self.step(seq);
            seq.price *= 1.0 + delta;
            // Bars carry the pulse's time: the pulse is what says when.
            out.push(self.bar(symbol, seq, open, ev.ts));
            state.emitted += 1;
        }
    }
}

/// Emit `count` pulses spaced `interval` apart — the driver for a
/// [`Collatz`] stream in a test or a replay.
pub fn pulses(measurement: &str, count: usize, interval: i64) -> Vec<Event> {
    (0..count)
        .map(|i| Event::new(measurement, i as i64 * interval))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::GraphBuilder;
    use crate::nn::vector;
    use crate::plugin::Managed;
    use crate::series::{Target, Window};
    use crate::train::{Layer, Mlp};

    const OHLCV: [&str; 5] = ["open", "high", "low", "close", "vol"];
    const MINUTE: i64 = 60_000_000_000;

    fn run(gen: &Collatz, state: &mut Sequences, n: usize) -> Vec<Event> {
        let mut all = Vec::new();
        for p in pulses("pulse", n, MINUTE) {
            gen.handle(state, &p, &mut all);
        }
        all
    }

    /// The map itself, against the sequence anyone can check by hand:
    /// 6 → 3 → 10 → 5 → 16 → 8 → 4 → 2 → 1.
    #[test]
    fn it_is_the_collatz_map() {
        let g = Collatz::new("pulse", "bar", &[("A", 6)]);
        let mut seq = Seq {
            n: 6,
            seed: 6,
            price: 1.0,
            steps: 0,
            restarts: 0,
        };
        let mut seen = vec![seq.n];
        for _ in 0..8 {
            g.step(&mut seq);
            seen.push(seq.n);
        }
        assert_eq!(seen, [6, 3, 10, 5, 16, 8, 4, 2, 1]);
    }

    /// **The structure that makes this worth training on.** `3n+1` on an odd `n`
    /// is always even, so a rise is always followed by a fall. A model that
    /// cannot find this has a broken backward pass.
    #[test]
    fn a_rise_is_always_followed_by_a_fall() {
        let g = Collatz::new("pulse", "bar", &[("A", 27)]);
        let mut seq = Seq {
            n: 27,
            seed: 27,
            price: 1.0,
            steps: 0,
            restarts: 0,
        };
        let moves: Vec<f64> = (0..400).map(|_| g.step(&mut seq)).collect();
        let mut checked = 0;
        for pair in moves.windows(2) {
            if pair[0] > 0.0 {
                assert!(pair[1] < 0.0, "a rise must be followed by a fall: {pair:?}");
                checked += 1;
            }
        }
        assert!(checked > 50, "the rule was actually exercised: {checked}");
    }

    /// One sequence per symbol. A generator with a single sequence would let a
    /// subject-blind window look correct.
    #[test]
    fn each_symbol_walks_its_own_sequence() {
        let g = Collatz::new("pulse", "bar", &[("A", 7), ("B", 7), ("C", 99)]);
        let mut s = Sequences::default();
        let bars = run(&g, &mut s, 20);

        assert_eq!(bars.len(), 60, "three symbols per pulse");
        assert_eq!(s.by_symbol.len(), 3);

        let closes = |sym: &str| -> Vec<f64> {
            bars.iter()
                .filter(|e| e.tags.get("symbol").map(String::as_str) == Some(sym))
                .map(|e| e.fields["close"].as_f64().expect("close"))
                .collect()
        };
        assert_eq!(closes("A"), closes("B"), "same seed, same walk");
        assert_ne!(closes("A"), closes("C"), "different seed, different walk");
        assert_eq!(closes("A").len(), 20);
    }

    /// A sequence reaching 1 restarts rather than stopping, and the restart is
    /// counted so a stream that is mostly restarts is visible.
    #[test]
    fn a_finished_sequence_restarts_and_says_so() {
        let g = Collatz::new("pulse", "bar", &[("A", 4)]); // 4 → 2 → 1, quickly
        let mut s = Sequences::default();
        run(&g, &mut s, 30);
        let seq = &s.by_symbol["A"];
        assert!(seq.restarts > 0, "it reached 1 and went again");
        assert!(seq.n > 1, "and is mid-sequence, not stuck");
    }

    /// `3n+1` overflows `u64` for a large enough `n`. Restarting keeps the map
    /// exact — a saturated value is not a Collatz trajectory, and the learnable
    /// rule would quietly stop holding.
    #[test]
    fn an_overflowing_step_restarts_instead_of_wrapping() {
        let g = Collatz::new("pulse", "bar", &[("A", 3)]);
        let mut seq = Seq {
            n: u64::MAX / 2 + 1, // even, halves safely
            seed: 3,
            price: 1.0,
            steps: 0,
            restarts: 0,
        };
        for _ in 0..200 {
            let d = g.step(&mut seq);
            assert!(d.is_finite());
            assert!(seq.n >= 1);
        }
        // Force the odd overflow directly.
        seq.n = u64::MAX;
        let d = g.step(&mut seq);
        assert_eq!(d, 0.0, "a restart is not a move");
        assert!(seq.n > 1 && seq.n < 1_000, "reseeded: {}", seq.n);
    }

    /// Bars have to be well formed, or every downstream test is testing the
    /// generator's bugs.
    #[test]
    fn every_bar_is_well_formed() {
        let g = Collatz::new("pulse", "bar", &[("A", 27), ("B", 97)]);
        let mut s = Sequences::default();
        for b in run(&g, &mut s, 100) {
            let f = |k: &str| b.fields[k].as_f64().expect(k);
            let (o, h, l, c, v) = (f("open"), f("high"), f("low"), f("close"), f("vol"));
            assert!([o, h, l, c, v].iter().all(|x| x.is_finite() && *x > 0.0));
            assert!(h >= o.max(c), "high brackets: {h} vs {o}/{c}");
            assert!(l <= o.min(c), "low brackets: {l} vs {o}/{c}");
            assert_eq!(b.tags.get("market").map(String::as_str), Some("collatz"));
        }
    }

    /// The whole point of a deterministic generator: two runs are one run.
    #[test]
    fn the_stream_is_reproducible() {
        let g = Collatz::new("pulse", "bar", &[("A", 27), ("B", 6)]);
        let once = run(&g, &mut Sequences::default(), 50);
        let twice = run(&g, &mut Sequences::default(), 50);
        assert_eq!(once, twice);
    }

    /// **End to end.** Bars from two independent sequences, through per-subject
    /// windows, into a network trained by backpropagation — and the loss has to
    /// come down. Wired with explicit edges so the truth reaches the learner
    /// BEFORE the next window does; otherwise the forward pass it answers has
    /// already been overwritten.
    #[test]
    fn a_network_learns_the_generator_through_the_kernel() {
        let size = 4;
        let width = size * OHLCV.len();
        let gen = Collatz::new("pulse", "bar", &[("A", 27), ("B", 97)]);

        let mut g = GraphBuilder::new()
            .node(
                "truth",
                Managed::new(Target::new("bar", "truth", &OHLCV)).with_id("truth"),
            )
            .node(
                "window",
                Managed::new(Window::new("bar", "win", &OHLCV, size)).with_id("window"),
            )
            .node(
                "net",
                Managed::new(
                    Mlp::new(
                        "win",
                        "truth",
                        "pred",
                        width,
                        &[Layer::tanh(12), Layer::linear(5)],
                    )
                    .with_seed(5)
                    .with_lr(0.05),
                )
                .with_id("net"),
            )
            .edge("truth", "net")
            .edge("window", "net")
            .build()
            .expect("builds");

        let mut seqs = Sequences::default();
        let mut losses = Vec::new();
        for p in pulses("pulse", 900, MINUTE) {
            let mut bars = Vec::new();
            gen.handle(&mut seqs, &p, &mut bars);
            for ev in g.run(bars) {
                if ev.measurement == "loss" {
                    losses.push(ev.fields["loss"].as_f64().expect("loss"));
                }
            }
        }

        assert!(losses.len() > 1_000, "it trained: {} steps", losses.len());
        let take = 200;
        let first: f64 = losses[..take].iter().sum::<f64>() / take as f64;
        let last: f64 = losses[losses.len() - take..].iter().sum::<f64>() / take as f64;
        println!(
            "TRAINED {first:.4e} -> {last:.4e}  ({} steps)",
            losses.len()
        );
        assert!(
            last < first * 0.5,
            "the loss must come down: {first:.3e} -> {last:.3e}"
        );
        assert!(last.is_finite() && last >= 0.0);
    }

    /// The same network, with the backward pass never invoked, must NOT improve.
    /// Without this, the test above could be measuring a stream that gets easier
    /// rather than a network that learns.
    #[test]
    fn without_training_the_loss_does_not_come_down() {
        let size = 4;
        let width = size * OHLCV.len();
        let gen = Collatz::new("pulse", "bar", &[("A", 27), ("B", 97)]);
        let m = Mlp::new(
            "win",
            "truth",
            "pred",
            width,
            &[Layer::tanh(12), Layer::linear(5)],
        )
        .with_seed(5);
        let net = m.init();

        let w = Window::new("bar", "win", &OHLCV, size);
        let mut ws = crate::series::Windows::default();
        let t = Target::new("bar", "truth", &OHLCV);
        let mut ts = crate::series::Last::default();

        let mut seqs = Sequences::default();
        let mut features: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        let mut losses = Vec::new();
        for p in pulses("pulse", 900, MINUTE) {
            let mut bars = Vec::new();
            gen.handle(&mut seqs, &p, &mut bars);
            for bar in bars {
                let key = crate::series::subject(&bar);
                let mut truths = Vec::new();
                t.handle(&mut ts, &bar, &mut truths);
                for truth in &truths {
                    if let Some(x) = features.get(&key) {
                        let y = vector::unpack(truth).expect("unpacks");
                        // Score, but never call `gradients`.
                        losses.push(Mlp::loss(&m.forward(&net, x)[m.depth()], &y));
                    }
                }
                let mut wins = Vec::new();
                w.handle(&mut ws, &bar, &mut wins);
                for win in &wins {
                    features.insert(key.clone(), vector::unpack(win).expect("unpacks"));
                }
            }
        }

        assert!(losses.len() > 1_000);
        let take = 200;
        let first: f64 = losses[..take].iter().sum::<f64>() / take as f64;
        let last: f64 = losses[losses.len() - take..].iter().sum::<f64>() / take as f64;
        println!("UNTRAINED {first:.4e} -> {last:.4e}");
        assert!(
            last > first * 0.5,
            "an untrained network must not improve: {first:.3e} -> {last:.3e}"
        );
    }
}
