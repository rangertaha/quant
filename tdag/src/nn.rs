//! **Dense layers as plugins** — the forward pass, nothing else.
//!
//! This is a *node library*, not kernel machinery: nothing else in the crate
//! depends on it, and it is here because a TNN is already the shape of a
//! recurrent network — forward `i → i+1`, feedback `i ← i+k` one round stale,
//! [`Walk`](crate::tnn::Walk) doing the time-unrolling. It can move out to its
//! own crate the moment there is somewhere for it to go.
//!
//! ## What this deliberately does NOT do
//!
//! There is no learning here. No gradients, no loss, no update. A layer with an
//! untrained forward pass is a thing you can test exactly — matrix, bias,
//! activation — and a layer that also learns is a thing where a wrong answer has
//! two possible causes. Learning arrives once this is known-good.
//!
//! ## The Event-carries-a-vector problem
//!
//! An [`Event`] is an InfluxDB point, and line protocol has no tensor. Every way
//! of putting a vector on one is a compromise:
//!
//! | | cost |
//! |---|---|
//! | one field per element | a `BTreeMap` entry per neuron per round |
//! | a new `Value::Vec` variant | line protocol cannot express it — egress breaks |
//! | a handle into a side table | the Event stops being self-describing |
//!
//! [`vector`] takes the first, and is the ONLY place that decision is written
//! down — layers call `pack`/`unpack` and never touch `fields`. Changing it
//! later is a change to one module, not to every layer. It is the wrong choice
//! for a wide layer on a hot path and the right one for making the shape work
//! first.
//!
//! ## Determinism
//!
//! Weights initialise from a **seed in the plugin's config**, never from a clock
//! or the OS. Two runs of the same blueprint produce bit-identical weights,
//! which is what makes an EventLog replayable — a network seeded from entropy
//! would make every replay a different network.

use serde::{Deserialize, Serialize};

use crate::event::{Event, Value};
use crate::node::Ports;
use crate::plugin::Plugin;
use crate::supervision::Recovery;

/// Packing a vector of `f64` onto an [`Event`], and reading it back.
///
/// The one place the tensor-on-an-Event decision lives. Elements are separate
/// fields under zero-padded keys (`v0000`, `v0001`, …) with the length in
/// [`LEN`]. Decoding looks each index up by key rather than iterating the map,
/// so map ordering cannot corrupt a vector — the padding exists only so a human
/// reading the EventLog sees them in order.
pub mod vector {
    use super::*;

    /// Field holding the element count.
    pub const LEN: &str = "len";

    /// Longest vector that fits the key width. A cap rather than a wider key,
    /// because a layer this wide should not be shipping per-element fields at
    /// all — hitting this is a signal to change the encoding, not the padding.
    pub const MAX: usize = 10_000;

    /// Field key for element `i`.
    pub fn key(i: usize) -> String {
        format!("v{i:04}")
    }

    /// Why a vector could not be read off an Event, or written to one.
    #[derive(Debug, thiserror::Error, PartialEq)]
    pub enum TensorError {
        #[error("NN.TOO_LONG: {len} elements exceeds the {MAX} the field encoding holds")]
        TooLong { len: usize },
        #[error("NN.NO_LEN: event '{measurement}' has no '{LEN}' field — not a vector")]
        NoLen { measurement: String },
        #[error("NN.BAD_LEN: '{LEN}' is {got}, which is not a usable length")]
        BadLen { got: i64 },
        #[error("NN.MISSING_ELEMENT: element {index} of {len} is absent — the vector is torn")]
        Missing { index: usize, len: usize },
        #[error("NN.NOT_NUMERIC: element {index} is not a number")]
        NotNumeric { index: usize },
    }

    /// Write `v` onto a new Event of `measurement` at `ts`, about nothing in
    /// particular. For a layer's OUTPUT use [`pack_from`], which keeps the
    /// subject the input was about.
    pub fn pack(measurement: &str, ts: i64, v: &[f64]) -> Result<Event, TensorError> {
        write(Event::new(measurement, ts), v)
    }

    /// Write `v` onto an Event **about the same thing as `src`** — same tags,
    /// same timestamp, new measurement.
    ///
    /// An activation that has lost its tags cannot be told apart from any other
    /// instrument's activation, and a stateful layer downstream would fold two
    /// subjects into one series. The layer is the last place that information
    /// exists, so it is the layer's job to carry it.
    pub fn pack_from(src: &Event, measurement: &str, v: &[f64]) -> Result<Event, TensorError> {
        write(src.derive(measurement), v)
    }

    fn write(mut ev: Event, v: &[f64]) -> Result<Event, TensorError> {
        if v.len() > MAX {
            return Err(TensorError::TooLong { len: v.len() });
        }
        ev.fields.insert(LEN.into(), Value::Int(v.len() as i64));
        for (i, x) in v.iter().enumerate() {
            ev.fields.insert(key(i), Value::Float(*x));
        }
        Ok(ev)
    }

    /// Read a vector back off an Event.
    ///
    /// A missing element is an error rather than a zero: silently substituting
    /// one would turn a torn Event into a plausible activation, and every layer
    /// downstream would go on computing as if nothing had happened.
    pub fn unpack(ev: &Event) -> Result<Vec<f64>, TensorError> {
        let raw = ev
            .fields
            .get(LEN)
            .and_then(Value::as_int)
            .ok_or_else(|| TensorError::NoLen {
                measurement: ev.measurement.clone(),
            })?;
        let len = usize::try_from(raw).map_err(|_| TensorError::BadLen { got: raw })?;
        if len > MAX {
            return Err(TensorError::TooLong { len });
        }
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let f = ev
                .fields
                .get(&key(i))
                .ok_or(TensorError::Missing { index: i, len })?;
            out.push(f.as_f64().ok_or(TensorError::NotNumeric { index: i })?);
        }
        Ok(out)
    }
}

/// What a layer applies to its pre-activations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Activation {
    /// None. The layer is an affine map.
    Linear,
    Relu,
    Tanh,
}

impl Activation {
    pub fn apply(self, x: f64) -> f64 {
        match self {
            Activation::Linear => x,
            Activation::Relu => x.max(0.0),
            Activation::Tanh => x.tanh(),
        }
    }

    /// The slope, computed from the activation's OWN OUTPUT rather than from
    /// the pre-activation.
    ///
    /// Backpropagation needs `act'(z)`, but caching `z` as well as `a` doubles
    /// what a layer has to remember for no gain: every activation here can be
    /// differentiated from its output. ReLU is `a > 0` (exact — `relu(z) > 0`
    /// exactly when `z > 0`, and at `z = 0` the output is 0 and the slope is
    /// taken as 0), and tanh is the identity `1 - a²`.
    pub fn slope_from_output(self, a: f64) -> f64 {
        match self {
            Activation::Linear => 1.0,
            Activation::Relu => {
                if a > 0.0 {
                    1.0
                } else {
                    0.0
                }
            }
            Activation::Tanh => 1.0 - a * a,
        }
    }

    /// The initialisation this activation wants, as a standard deviation.
    ///
    /// **He** for ReLU (`√(2/fan_in)`), which compensates for ReLU discarding
    /// half its input; **Glorot** for the symmetric ones (`√(2/(fan_in+fan_out))`),
    /// which keeps variance stable in both directions. Choosing by activation
    /// rather than by a flag means a layer cannot be configured into the pairing
    /// that makes deep stacks vanish.
    pub fn init_std(self, fan_in: usize, fan_out: usize) -> f64 {
        match self {
            Activation::Relu => (2.0 / fan_in.max(1) as f64).sqrt(),
            _ => (2.0 / (fan_in + fan_out).max(1) as f64).sqrt(),
        }
    }
}

/// **SplitMix64** — a small, standard, seedable generator.
///
/// Not `rand`: the kernel takes a dependency only when it needs one, and what is
/// needed here is reproducibility, not statistical quality for simulation. This
/// is the algorithm `rand`'s own xoshiro seeder uses, and it is a pure function
/// of the seed, which is the property that matters for replay.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)` — the top 53 bits, which is the whole mantissa.
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// Standard normal, by Box–Muller. One of the two values is discarded,
    /// which costs a little and keeps the generator's state a single number.
    fn next_normal(&mut self) -> f64 {
        let u1 = self.next_f64().max(f64::MIN_POSITIVE); // ln(0) is -inf
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }
}

/// Everything a layer remembers: its parameters, and what it has done.
///
/// `Default` is EMPTY, not random — a layer initialises on first use from its
/// configured seed. Randomising in `Default` would mean the kernel's own
/// restart path silently produced a different network from the one that was
/// running.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Weights {
    /// Row-major, `fan_out` rows of `fan_in`.
    pub w: Vec<f64>,
    pub b: Vec<f64>,
    /// Events that produced an activation.
    pub forwards: u64,
    /// Events that did not: unreadable, or the wrong shape. Counted rather than
    /// only logged, so "this layer is receiving nothing usable" is visible in
    /// the checkpoint and not just in a log nobody is reading.
    pub dropped: u64,
}

/// A fully-connected layer: `activation(Wx + b)`.
pub struct Dense {
    input: String,
    output: String,
    fan_in: usize,
    fan_out: usize,
    seed: u64,
    activation: Activation,
}

impl Dense {
    /// A layer consuming `input` and emitting `output`, shaped `fan_in → fan_out`.
    ///
    /// The seed defaults to 0 and the activation to `Linear`: both explicit
    /// values rather than an implicit "sensible" one, so a network that was
    /// never configured is obviously unconfigured instead of quietly plausible.
    pub fn new(input: &str, output: &str, fan_in: usize, fan_out: usize) -> Dense {
        Dense {
            input: input.into(),
            output: output.into(),
            fan_in,
            fan_out,
            seed: 0,
            activation: Activation::Linear,
        }
    }

    pub fn with_seed(mut self, seed: u64) -> Dense {
        self.seed = seed;
        self
    }

    pub fn with_activation(mut self, activation: Activation) -> Dense {
        self.activation = activation;
        self
    }

    pub fn shape(&self) -> (usize, usize) {
        (self.fan_in, self.fan_out)
    }

    /// The parameters this layer starts with — a pure function of the seed and
    /// the shape, so it is the same on every machine and every replay.
    ///
    /// Biases start at zero. There is nothing to break the symmetry between
    /// biases that the weights have not already broken, and a nonzero start is
    /// one more thing to explain.
    pub fn init(&self) -> Weights {
        let mut rng = SplitMix64(self.seed);
        let std = self.activation.init_std(self.fan_in, self.fan_out);
        Weights {
            w: (0..self.fan_in * self.fan_out)
                .map(|_| rng.next_normal() * std)
                .collect(),
            b: vec![0.0; self.fan_out],
            forwards: 0,
            dropped: 0,
        }
    }

    /// `activation(Wx + b)`. Panics only if `state` is the wrong shape for this
    /// layer, which [`handle`](Plugin::handle) makes unreachable by initialising
    /// from `self`.
    pub fn forward(&self, w: &Weights, x: &[f64]) -> Vec<f64> {
        (0..self.fan_out)
            .map(|o| {
                let row = &w.w[o * self.fan_in..(o + 1) * self.fan_in];
                let sum = row.iter().zip(x).map(|(a, b)| a * b).sum::<f64>() + w.b[o];
                self.activation.apply(sum)
            })
            .collect()
    }
}

impl Plugin for Dense {
    type State = Weights;

    fn ports(&self) -> Ports {
        Ports::new(&[&self.input], &[&self.output])
    }

    /// One forward pass.
    ///
    /// A malformed or wrongly-shaped Event is **dropped and counted**, never a
    /// panic. `Managed` would catch a panic, but it would also count it against
    /// the failure budget and eventually detach the layer — so a stream of bad
    /// input from upstream would take down a layer that is working perfectly.
    /// Bad data is not a failing node.
    fn handle(&self, state: &mut Weights, ev: &Event, out: &mut Vec<Event>) {
        if state.w.is_empty() {
            *state = self.init();
        }
        let x = match vector::unpack(ev) {
            Ok(x) => x,
            Err(err) => {
                state.dropped += 1;
                tracing::warn!(
                    event_type = %ev.measurement,
                    error = %err,
                    dropped = state.dropped,
                    "NN.UNREADABLE: layer input could not be decoded — event skipped"
                );
                return;
            }
        };
        if x.len() != self.fan_in {
            state.dropped += 1;
            tracing::warn!(
                event_type = %ev.measurement,
                got = x.len(),
                want = self.fan_in,
                dropped = state.dropped,
                "NN.SHAPE: layer input is the wrong width — event skipped"
            );
            return;
        }
        let y = self.forward(state, &x);
        match vector::pack_from(ev, &self.output, &y) {
            Ok(ev) => {
                state.forwards += 1;
                out.push(ev);
            }
            Err(err) => {
                state.dropped += 1;
                tracing::warn!(error = %err, "NN.UNWRITABLE: activation could not be packed");
            }
        }
    }

    /// Safe **only while the layer does not learn**.
    ///
    /// A restart resets `State` to `Default`, and the next Event re-initialises
    /// it from the seed — bit-identical to what was there before, so nothing is
    /// lost. The moment weights are updated that stops being true, and a restart
    /// would silently discard the training rather than reporting it. Learning
    /// must bring [`Recovery::Remove`] with it.
    fn recovery(&self) -> Recovery {
        Recovery::STATELESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::Managed;
    use crate::tnn::Tnn;

    fn fire(d: &Dense, w: &mut Weights, x: &[f64]) -> Vec<Vec<f64>> {
        let mut out = Vec::new();
        d.handle(w, &vector::pack("x", 1, x).expect("packs"), &mut out);
        out.iter()
            .map(|e| vector::unpack(e).expect("unpacks"))
            .collect()
    }

    // ---- the encoding ------------------------------------------------------

    /// Decoding must not depend on map order. A `BTreeMap` sorts keys as
    /// strings, so "v10" would sort before "v2" — the reason elements are read
    /// by index rather than by iterating.
    #[test]
    fn a_vector_survives_a_round_trip_past_ten_elements() {
        let v: Vec<f64> = (0..25).map(|i| i as f64 * -1.5).collect();
        let ev = vector::pack("act", 7, &v).expect("packs");
        assert_eq!(ev.ts, 7);
        assert_eq!(vector::unpack(&ev).expect("unpacks"), v);
    }

    #[test]
    fn an_empty_vector_round_trips() {
        let ev = vector::pack("act", 1, &[]).expect("packs");
        assert_eq!(vector::unpack(&ev).expect("unpacks"), Vec::<f64>::new());
    }

    /// A torn Event is an ERROR, not a zero. Substituting one would turn damage
    /// into a plausible activation and every layer downstream would carry on.
    #[test]
    fn a_missing_element_is_refused_rather_than_zeroed() {
        let mut ev = vector::pack("act", 1, &[1.0, 2.0, 3.0]).expect("packs");
        ev.fields.remove(&vector::key(1));
        assert_eq!(
            vector::unpack(&ev),
            Err(vector::TensorError::Missing { index: 1, len: 3 })
        );
    }

    #[test]
    fn an_event_that_is_not_a_vector_is_refused() {
        let plain = Event::new("tick", 1);
        assert_eq!(
            vector::unpack(&plain),
            Err(vector::TensorError::NoLen {
                measurement: "tick".into()
            })
        );
        let mut negative = Event::new("act", 1);
        negative.fields.insert(vector::LEN.into(), Value::Int(-2));
        assert_eq!(
            vector::unpack(&negative),
            Err(vector::TensorError::BadLen { got: -2 })
        );
    }

    // ---- the forward pass --------------------------------------------------

    /// The arithmetic, against a hand-computed result. An identity matrix with
    /// a bias is enough to catch a transposed index, which is the mistake this
    /// layer is most likely to contain.
    #[test]
    fn the_forward_pass_is_wx_plus_b() {
        let d = Dense::new("x", "y", 3, 2);
        let w = Weights {
            // row 0 selects x0 + 2*x2 ; row 1 selects 3*x1
            w: vec![1.0, 0.0, 2.0, 0.0, 3.0, 0.0],
            b: vec![10.0, -1.0],
            ..Weights::default()
        };
        assert_eq!(d.forward(&w, &[1.0, 2.0, 4.0]), vec![19.0, 5.0]);
    }

    /// Row-major, and asymmetric on purpose: a transposed read would produce
    /// the same answer on a square layer and be invisible.
    #[test]
    fn weights_are_row_major_fan_out_by_fan_in() {
        let d = Dense::new("x", "y", 3, 1);
        let w = Weights {
            w: vec![1.0, 10.0, 100.0],
            b: vec![0.0],
            ..Weights::default()
        };
        assert_eq!(d.forward(&w, &[1.0, 2.0, 3.0]), vec![321.0]);
    }

    #[test]
    fn activations_are_applied_to_the_pre_activation() {
        let w = Weights {
            w: vec![1.0],
            b: vec![0.0],
            ..Weights::default()
        };
        let relu = Dense::new("x", "y", 1, 1).with_activation(Activation::Relu);
        assert_eq!(relu.forward(&w, &[-5.0]), vec![0.0]);
        assert_eq!(relu.forward(&w, &[5.0]), vec![5.0]);

        let tanh = Dense::new("x", "y", 1, 1).with_activation(Activation::Tanh);
        // Squashing: monotone, odd, and never outside [-1, 1]. It saturates to
        // exactly ±1.0 in f64 well before x = 50, so the bound is not strict.
        assert_eq!(tanh.forward(&w, &[0.0]), vec![0.0]);
        assert!((tanh.forward(&w, &[1.0])[0] - 0.761_594_155_955_764_9).abs() < 1e-12);
        assert_eq!(tanh.forward(&w, &[-1.0])[0], -tanh.forward(&w, &[1.0])[0]);
        assert!(tanh.forward(&w, &[50.0])[0] <= 1.0);
        assert!(tanh.forward(&w, &[-50.0])[0] >= -1.0);
    }

    // ---- initialisation ----------------------------------------------------

    /// The property that makes an EventLog replayable: the same seed is the same
    /// network, and a different seed is a different one.
    #[test]
    fn initialisation_is_a_pure_function_of_the_seed() {
        let at = |seed| Dense::new("x", "y", 8, 4).with_seed(seed).init();
        assert_eq!(at(42), at(42), "same seed, same network");
        assert_ne!(at(42), at(43), "different seed, different network");
        // And it does not drift with use: init is not stateful.
        let d = Dense::new("x", "y", 8, 4).with_seed(42);
        assert_eq!(d.init(), d.init());
    }

    #[test]
    fn initialisation_fills_the_declared_shape_and_zeroes_the_bias() {
        let w = Dense::new("x", "y", 8, 3).with_seed(1).init();
        assert_eq!(w.w.len(), 24, "fan_in * fan_out");
        assert_eq!(w.b, vec![0.0; 3]);
        assert_eq!((w.forwards, w.dropped), (0, 0));
    }

    /// He for ReLU, Glorot otherwise — checked statistically. Deterministic
    /// seed, so the tolerances cannot make this flaky.
    #[test]
    fn weights_are_scaled_for_the_activation() {
        let stats = |w: &[f64]| {
            let n = w.len() as f64;
            let mean = w.iter().sum::<f64>() / n;
            let var = w.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n;
            (mean, var.sqrt())
        };
        let (fan_in, fan_out) = (64, 64);

        let relu = Dense::new("x", "y", fan_in, fan_out)
            .with_seed(7)
            .with_activation(Activation::Relu)
            .init();
        let (mean, std) = stats(&relu.w);
        let he = (2.0 / fan_in as f64).sqrt();
        assert!(mean.abs() < 0.01, "centred, got {mean}");
        assert!((std - he).abs() < he * 0.05, "He: want {he}, got {std}");

        let lin = Dense::new("x", "y", fan_in, fan_out).with_seed(7).init();
        let glorot = (2.0 / (fan_in + fan_out) as f64).sqrt();
        let (_, std) = stats(&lin.w);
        assert!(
            (std - glorot).abs() < glorot * 0.05,
            "Glorot: want {glorot}, got {std}"
        );
        assert!(glorot < he, "the two schemes are actually different");
    }

    // ---- as a plugin -------------------------------------------------------

    #[test]
    fn a_layer_initialises_itself_on_its_first_event() {
        let d = Dense::new("x", "y", 2, 2).with_seed(5);
        let mut w = Weights::default();
        assert!(w.w.is_empty());
        let out = fire(&d, &mut w, &[1.0, 1.0]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].len(), 2);
        assert_eq!(
            w.w,
            d.init().w,
            "initialised from the seed, not from entropy"
        );
        assert_eq!(w.forwards, 1);
    }

    /// Bad data is not a failing node. If this panicked, `Managed` would count
    /// it against the failure budget and eventually detach a layer that is
    /// working perfectly because something upstream is not.
    #[test]
    fn bad_input_is_dropped_and_counted_never_panicked() {
        let d = Dense::new("x", "y", 3, 2).with_seed(1);
        let mut w = Weights::default();

        assert!(fire(&d, &mut w, &[1.0, 2.0]).is_empty(), "too narrow");
        assert!(
            fire(&d, &mut w, &[1.0, 2.0, 3.0, 4.0]).is_empty(),
            "too wide"
        );

        let mut out = Vec::new();
        d.handle(&mut w, &Event::new("x", 1), &mut out); // no vector at all
        assert!(out.is_empty());

        assert_eq!(w.dropped, 3);
        assert_eq!(w.forwards, 0, "and nothing was counted as a success");
        assert!(
            !fire(&d, &mut w, &[1.0, 2.0, 3.0]).is_empty(),
            "still working"
        );
        assert_eq!(w.forwards, 1);
    }

    /// The claim that `Plugin::State` gives checkpointing for free.
    #[test]
    fn a_layer_survives_a_checkpoint_and_restore() {
        let d = Dense::new("x", "y", 4, 3).with_seed(99);
        let mut w = Weights::default();
        let before = fire(&d, &mut w, &[1.0, -2.0, 0.5, 3.0]);

        let json = serde_json::to_string(&w).expect("serialises");
        let mut restored: Weights = serde_json::from_str(&json).expect("deserialises");
        assert_eq!(restored, w);

        let after = fire(&d, &mut restored, &[1.0, -2.0, 0.5, 3.0]);
        assert_eq!(before, after, "same weights, same answer");
    }

    /// Two layers wired as a cascade, run through the kernel — the point of
    /// building them as plugins rather than as functions.
    #[test]
    fn layers_stack_into_a_cascade_and_run() {
        let mut g = Tnn::new()
            .stage(
                "l1",
                Managed::new(
                    Dense::new("in", "h", 3, 4)
                        .with_seed(1)
                        .with_activation(Activation::Relu),
                )
                .with_id("l1"),
            )
            .stage(
                "l2",
                Managed::new(Dense::new("h", "out", 4, 2).with_seed(2)).with_id("l2"),
            )
            .build()
            .expect("builds");

        let log = g.run(vec![
            vector::pack("in", 1, &[0.5, -1.0, 2.0]).expect("packs")
        ]);
        let out: Vec<&Event> = log.iter().filter(|e| e.measurement == "out").collect();
        assert_eq!(out.len(), 1, "one activation out: {log:?}");
        assert_eq!(vector::unpack(out[0]).expect("unpacks").len(), 2);

        // ReLU actually fired somewhere in the hidden layer.
        let hidden = log.iter().find(|e| e.measurement == "h").expect("hidden");
        let h = vector::unpack(hidden).expect("unpacks");
        assert_eq!(h.len(), 4);
        assert!(h.iter().all(|x| *x >= 0.0), "relu: {h:?}");
    }

    /// A shape mismatch between two stacked layers is silent at build time — the
    /// Types line up, the widths do not. It shows up as a dropped count, which
    /// is why `dropped` is in the checkpoint rather than only in a log.
    #[test]
    fn a_width_mismatch_between_layers_shows_up_as_a_drop() {
        let mut g = Tnn::new()
            .stage(
                "l1",
                Managed::new(Dense::new("in", "h", 3, 4).with_seed(1)).with_id("l1"),
            )
            .stage(
                "l2",
                Managed::new(Dense::new("h", "out", 7, 2).with_seed(2)).with_id("l2"),
            ) // wants 7, gets 4
            .build()
            .expect("builds — the Types match even though the widths do not");

        let log = g.run(vec![vector::pack("in", 1, &[1.0, 2.0, 3.0]).expect("packs")]);
        assert!(
            !log.iter().any(|e| e.measurement == "out"),
            "the second layer produced nothing: {log:?}"
        );
    }

    /// The failure this prevents: two instruments on one stream. Without tags
    /// on the activation, a downstream stateful node folds them into one series
    /// and every value it reports is wrong in a way that looks plausible.
    #[test]
    fn an_activation_stays_attached_to_what_it_is_about() {
        let d = Dense::new("x", "y", 2, 2).with_seed(3);
        let mut w = Weights::default();

        let src = vector::pack("x", 1_700, &[1.0, 2.0])
            .expect("packs")
            .tag("symbol", "BTC")
            .tag("venue", "kraken");
        let mut out = Vec::new();
        d.handle(&mut w, &src, &mut out);

        assert_eq!(out.len(), 1);
        assert_eq!(out[0].measurement, "y");
        assert_eq!(out[0].tags, src.tags, "the activation is still about BTC");
        assert_eq!(out[0].ts, src.ts);
        // The vector is the layer's own answer, not the input's.
        assert_ne!(vector::unpack(&out[0]).expect("unpacks"), vec![1.0, 2.0]);
    }

    /// Tags survive a whole cascade, not just one hop — the property only holds
    /// if EVERY layer carries them.
    #[test]
    fn tags_survive_every_layer_of_a_cascade() {
        let mut g = Tnn::new()
            .stage(
                "l1",
                Managed::new(Dense::new("in", "h", 2, 3).with_seed(1)).with_id("l1"),
            )
            .stage(
                "l2",
                Managed::new(Dense::new("h", "out", 3, 1).with_seed(2)).with_id("l2"),
            )
            .build()
            .expect("builds");

        let log = g.run(vec![vector::pack("in", 5, &[1.0, -1.0])
            .expect("packs")
            .tag("symbol", "SOL")]);
        assert_eq!(log.len(), 2, "one per layer");
        for ev in &log {
            assert_eq!(
                ev.tags.get("symbol").map(String::as_str),
                Some("SOL"),
                "{} lost the subject",
                ev.measurement
            );
        }
    }

    /// An activation is a line-protocol point like anything else — it is not a
    /// separate kind of traffic, and an exporter needs no special case for it.
    #[test]
    fn an_activation_renders_as_an_influx_point() {
        let ev = vector::pack("act", 99, &[0.5])
            .expect("packs")
            .tag("symbol", "BTC");
        assert_eq!(ev.to_line_protocol(), "act,symbol=BTC len=1i,v0000=0.5 99");
    }

    /// Backprop differentiates each activation from its own output, so the two
    /// have to agree with the real slope.
    #[test]
    fn a_slope_matches_a_numerical_derivative() {
        let eps = 1e-6;
        for act in [Activation::Linear, Activation::Relu, Activation::Tanh] {
            for z in [-2.0, -0.5, 0.5, 2.0] {
                let numeric = (act.apply(z + eps) - act.apply(z - eps)) / (2.0 * eps);
                let analytic = act.slope_from_output(act.apply(z));
                assert!(
                    (numeric - analytic).abs() < 1e-5,
                    "{act:?} at {z}: numeric {numeric}, analytic {analytic}"
                );
            }
        }
        // ReLU at exactly zero: the slope is taken as 0, which is the
        // convention and is what `a > 0` gives.
        assert_eq!(Activation::Relu.slope_from_output(0.0), 0.0);
    }
}
