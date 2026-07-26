//! **Stream to feature vector** — windowing a stream of Events, per subject.
//!
//! A network wants a fixed-width vector; a stream gives you one Event at a
//! time, for many subjects, interleaved. [`Window`] is the piece between them,
//! and [`Decode`] is the piece that turns a prediction back into an Event.
//!
//! ## Per subject, always
//!
//! Events for many subjects share a stream — many instruments, many venues,
//! many accounts. A window that keeps ONE buffer mixes them into a series that
//! never existed, and every feature it produces is a plausible-looking lie.
//! [`Window`] keys its buffers on the Event's **tags**, which is what identifies
//! the subject, so the interleaving is handled rather than assumed away.
//!
//! ## Scale has to go
//!
//! Raw values cannot go into a layer. An instrument priced at 50,000 and one
//! priced at 0.50 would produce activations four orders of magnitude apart from
//! identical *behaviour*, and the weights would spend their capacity on the
//! units. [`Normalize::PerFieldReturn`] divides each field by its own most
//! recent value, so what reaches the network is proportional change and two
//! instruments that moved the same way look the same.
//!
//! ## What this does not give you
//!
//! A prediction worth anything. Nothing here learns — see [`crate::nn`]. What it
//! gives you is the whole path, so that the only thing missing is the thing
//! that is actually missing.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::event::{Event, Value};
use crate::nn::vector;
use crate::node::Ports;
use crate::plugin::Plugin;

/// What identifies the subject an Event is about: its tags, in order.
///
/// The whole tag set rather than one chosen key, because which tags matter is
/// the caller's business — `symbol` alone would merge the same instrument on two
/// venues, and a venue that reports a different tag set is a different subject
/// whether or not anyone declared it.
pub fn subject(ev: &Event) -> String {
    let mut key = String::new();
    for (k, v) in &ev.tags {
        if !key.is_empty() {
            key.push('\u{1f}');
        }
        key.push_str(k);
        key.push('=');
        key.push_str(v);
    }
    key
}

/// How to take the scale out of a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Normalize {
    /// None — the raw values. Correct only when they are already comparable.
    None,
    /// Each field divided by its own most recent value, minus one: proportional
    /// change against the newest observation.
    ///
    /// Uniform across fields, which is the point — one rule, no per-field
    /// config, and it works for a price and a volume alike. The cost is that
    /// fields lose comparability WITH EACH OTHER (a high and a close are each
    /// relative to their own history, not to a common base). When that matters,
    /// a `RelativeTo(field)` variant is the thing to add.
    PerFieldReturn,
}

/// Fixed-width windows over a stream, one per subject.
pub struct Window {
    input: String,
    output: String,
    fields: Vec<String>,
    size: usize,
    normalize: Normalize,
}

/// One buffer per subject, plus what the node has and has not managed to do.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Windows {
    /// Subject → the last `size` rows, oldest first.
    pub by_subject: BTreeMap<String, VecDeque<Vec<f64>>>,
    /// Windows emitted.
    pub emitted: u64,
    /// Events that could not be used: a missing field, or a base of zero.
    /// Counted, not just logged — "this node is receiving nothing usable" has
    /// to be visible in the checkpoint.
    pub skipped: u64,
}

impl Window {
    /// Take `fields` from each `input` Event and emit a vector of the last
    /// `size` rows as `output`.
    pub fn new(input: &str, output: &str, fields: &[&str], size: usize) -> Window {
        Window {
            input: input.into(),
            output: output.into(),
            fields: fields.iter().map(|s| s.to_string()).collect(),
            size: size.max(1),
            normalize: Normalize::PerFieldReturn,
        }
    }

    pub fn with_normalize(mut self, normalize: Normalize) -> Window {
        self.normalize = normalize;
        self
    }

    /// Width of the vector this emits: one element per field per row.
    pub fn width(&self) -> usize {
        self.fields.len() * self.size
    }

    /// Flatten a full window, row-major, oldest row first.
    ///
    /// Returns `None` when normalisation cannot be applied — a base of zero,
    /// which would produce an infinity and poison every layer downstream.
    fn features(&self, rows: &VecDeque<Vec<f64>>) -> Option<Vec<f64>> {
        match self.normalize {
            Normalize::None => Some(rows.iter().flatten().copied().collect()),
            Normalize::PerFieldReturn => {
                let base = rows.back()?;
                if base.contains(&0.0) {
                    return None;
                }
                Some(
                    rows.iter()
                        .flat_map(|row| row.iter().zip(base).map(|(x, b)| x / b - 1.0))
                        .collect(),
                )
            }
        }
    }
}

impl Plugin for Window {
    type State = Windows;

    fn ports(&self) -> Ports {
        Ports::new(&[&self.input], &[&self.output])
    }

    fn handle(&self, state: &mut Windows, ev: &Event, out: &mut Vec<Event>) {
        let mut row = Vec::with_capacity(self.fields.len());
        for f in &self.fields {
            let Some(v) = ev.fields.get(f).and_then(Value::as_f64) else {
                state.skipped += 1;
                tracing::warn!(
                    event_type = %ev.measurement,
                    field = %f,
                    skipped = state.skipped,
                    "SERIES.MISSING_FIELD: event skipped — a window must not \
                     invent a value it was not given"
                );
                return;
            };
            row.push(v);
        }

        let rows = state.by_subject.entry(subject(ev)).or_default();
        rows.push_back(row);
        while rows.len() > self.size {
            rows.pop_front();
        }
        if rows.len() < self.size {
            return; // still filling — a partial window is not a window
        }

        let Some(features) = self.features(rows) else {
            state.skipped += 1;
            tracing::warn!(
                event_type = %ev.measurement,
                skipped = state.skipped,
                "SERIES.ZERO_BASE: cannot normalise against zero — event skipped"
            );
            return;
        };
        match vector::pack_from(ev, &self.output, &features) {
            Ok(packed) => {
                state.emitted += 1;
                out.push(packed);
            }
            Err(err) => {
                state.skipped += 1;
                tracing::warn!(error = %err, "SERIES.UNWRITABLE: window could not be packed");
            }
        }
    }
}

/// Turn a predicted vector back into an Event.
///
/// A network emits proportional change; an Event needs values. `Decode` holds
/// the most recent `reference` Event per subject and applies the prediction to
/// it, so what comes out is the same shape as what went in — which is what
/// makes the prediction comparable to the thing it is predicting.
pub struct Decode {
    prediction: String,
    reference: String,
    output: String,
    fields: Vec<String>,
    horizon: i64,
}

/// The last reference Event seen per subject: its field values and timestamp.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Last {
    pub by_subject: BTreeMap<String, (i64, Vec<f64>)>,
    pub decoded: u64,
    pub skipped: u64,
}

impl Decode {
    /// `prediction` is the vector Type; `reference` is the Event Type it is a
    /// prediction ABOUT; `horizon` is how far ahead the prediction lands, in
    /// nanoseconds.
    pub fn new(
        prediction: &str,
        reference: &str,
        output: &str,
        fields: &[&str],
        horizon: i64,
    ) -> Decode {
        Decode {
            prediction: prediction.into(),
            reference: reference.into(),
            output: output.into(),
            fields: fields.iter().map(|s| s.to_string()).collect(),
            horizon,
        }
    }
}

impl Plugin for Decode {
    type State = Last;

    fn ports(&self) -> Ports {
        Ports::new(&[&self.prediction, &self.reference], &[&self.output])
    }

    fn handle(&self, state: &mut Last, ev: &Event, out: &mut Vec<Event>) {
        let key = subject(ev);

        // The reference arrives first — it is what produced the window that
        // produced the prediction. Streaming guarantees that ordering: one
        // Event and everything it causes settle before the next is seeded.
        if ev.measurement == self.reference {
            let mut row = Vec::with_capacity(self.fields.len());
            for f in &self.fields {
                match ev.fields.get(f).and_then(Value::as_f64) {
                    Some(v) => row.push(v),
                    None => return, // Window will have skipped it too
                }
            }
            state.by_subject.insert(key, (ev.ts, row));
            return;
        }

        let deltas = match vector::unpack(ev) {
            Ok(v) => v,
            Err(err) => {
                state.skipped += 1;
                tracing::warn!(error = %err, "SERIES.UNREADABLE: prediction skipped");
                return;
            }
        };
        let Some((ts, base)) = state.by_subject.get(&key) else {
            state.skipped += 1;
            tracing::warn!(
                subject = %key,
                "SERIES.NO_REFERENCE: a prediction arrived for a subject with no \
                 reference Event — nothing to apply it to"
            );
            return;
        };
        if deltas.len() != self.fields.len() {
            state.skipped += 1;
            tracing::warn!(
                got = deltas.len(),
                want = self.fields.len(),
                "SERIES.SHAPE: prediction is not one value per field"
            );
            return;
        }

        let mut next = ev.derive(&self.output);
        next.ts = ts + self.horizon;
        for ((f, b), d) in self.fields.iter().zip(base).zip(&deltas) {
            next.fields.insert(f.clone(), Value::Float(b * (1.0 + d)));
        }
        state.decoded += 1;
        out.push(next);
    }
}

/// The prediction every model has to beat: **the next Event looks like this
/// one**.
///
/// Trivial, and that is the point. A model whose error is not compared against
/// persistence is a model nobody has evidence for — on a smooth series the naive
/// answer is very hard to beat, and a network that has learned nothing at all
/// will still look like it is tracking.
pub struct Persistence {
    input: String,
    output: String,
    horizon: i64,
}

impl Persistence {
    pub fn new(input: &str, output: &str, horizon: i64) -> Persistence {
        Persistence {
            input: input.into(),
            output: output.into(),
            horizon,
        }
    }
}

impl Plugin for Persistence {
    type State = u64;

    fn ports(&self) -> Ports {
        Ports::new(&[&self.input], &[&self.output])
    }

    fn handle(&self, state: &mut u64, ev: &Event, out: &mut Vec<Event>) {
        let mut next = ev.derive(&self.output);
        next.ts = ev.ts + self.horizon;
        next.fields = ev.fields.clone();
        *state += 1;
        out.push(next);
    }
}

/// The **truth** for a prediction made one Event ago.
///
/// A next-event prediction cannot be scored when it is made — the answer has
/// not happened yet. `Target` holds the previous Event per subject and, when the
/// next one arrives, emits the realised per-field change between them. That
/// vector is what the prediction made at the previous Event was trying to be, so
/// it is stamped with the PREVIOUS timestamp: it belongs to that moment, not to
/// the one that revealed it.
///
/// It must reach the learner BEFORE the new features do, or the learner
/// overwrites the forward pass this target was meant to answer. Wiring it
/// earlier in topological order is what arranges that.
pub struct Target {
    input: String,
    output: String,
    fields: Vec<String>,
}

impl Target {
    pub fn new(input: &str, output: &str, fields: &[&str]) -> Target {
        Target {
            input: input.into(),
            output: output.into(),
            fields: fields.iter().map(|s| s.to_string()).collect(),
        }
    }
}

impl Plugin for Target {
    type State = Last;

    fn ports(&self) -> Ports {
        Ports::new(&[&self.input], &[&self.output])
    }

    fn handle(&self, state: &mut Last, ev: &Event, out: &mut Vec<Event>) {
        let mut row = Vec::with_capacity(self.fields.len());
        for f in &self.fields {
            let Some(v) = ev.fields.get(f).and_then(Value::as_f64) else {
                state.skipped += 1;
                return;
            };
            row.push(v);
        }
        let key = subject(ev);
        if let Some((prev_ts, prev)) = state.by_subject.get(&key) {
            if !prev.contains(&0.0) {
                let realised: Vec<f64> = row.iter().zip(prev).map(|(n, p)| n / p - 1.0).collect();
                match vector::pack_from(ev, &self.output, &realised) {
                    Ok(mut packed) => {
                        packed.ts = *prev_ts; // it belongs to the moment predicted FROM
                        state.decoded += 1;
                        out.push(packed);
                    }
                    Err(err) => {
                        state.skipped += 1;
                        tracing::warn!(error = %err, "SERIES.UNWRITABLE: target not packed");
                    }
                }
            } else {
                state.skipped += 1;
            }
        }
        state.by_subject.insert(key, (ev.ts, row));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nn::{Activation, Dense};
    use crate::plugin::Managed;
    use crate::tnn::Tnn;

    const OHLCV: [&str; 5] = ["open", "high", "low", "close", "vol"];
    const MINUTE: i64 = 60_000_000_000;

    fn bar(symbol: &str, ts: i64, c: f64, v: f64) -> Event {
        Event::new("bar", ts)
            .tag("market", "crypto")
            .tag("symbol", symbol)
            .field("open", Value::Float(c * 0.999))
            .field("high", Value::Float(c * 1.002))
            .field("low", Value::Float(c * 0.998))
            .field("close", Value::Float(c))
            .field("vol", Value::Float(v))
    }

    fn fire<P: Plugin>(p: &P, s: &mut P::State, ev: &Event) -> Vec<Event> {
        let mut out = Vec::new();
        p.handle(s, ev, &mut out);
        out
    }

    /// **The one that matters.** Two instruments share the stream; a single
    /// buffer would splice them into a series that never existed, and every
    /// feature would look entirely reasonable.
    #[test]
    fn two_subjects_never_share_a_window() {
        let w = Window::new("bar", "win", &OHLCV, 3).with_normalize(Normalize::None);
        let mut s = Windows::default();

        // Interleaved, and BTC alone reaches three rows.
        assert!(fire(&w, &mut s, &bar("BTC", 1, 100.0, 10.0)).is_empty());
        assert!(fire(&w, &mut s, &bar("ETH", 1, 5.0, 99.0)).is_empty());
        assert!(fire(&w, &mut s, &bar("BTC", 2, 101.0, 11.0)).is_empty());
        assert!(fire(&w, &mut s, &bar("ETH", 2, 6.0, 98.0)).is_empty());
        let out = fire(&w, &mut s, &bar("BTC", 3, 102.0, 12.0));

        assert_eq!(out.len(), 1, "BTC's third bar completes BTC's window");
        assert_eq!(s.by_subject.len(), 2, "two buffers, not one");
        let v = vector::unpack(&out[0]).expect("unpacks");
        assert_eq!(v.len(), w.width());
        // Closes are at index 3 of each 5-wide row: 100, 101, 102 — no ETH.
        assert_eq!([v[3], v[8], v[13]], [100.0, 101.0, 102.0]);
        assert_eq!(
            out[0].tags.get("symbol").map(String::as_str),
            Some("BTC"),
            "and the window is still about BTC"
        );
    }

    /// A partial window is not a window. Emitting one would hand the network a
    /// vector whose older half is whatever `Default` happened to be.
    #[test]
    fn nothing_is_emitted_until_the_window_is_full() {
        let w = Window::new("bar", "win", &["close"], 4);
        let mut s = Windows::default();
        for (i, px) in [10.0, 11.0, 12.0].iter().enumerate() {
            assert!(fire(&w, &mut s, &bar("BTC", i as i64, *px, 1.0)).is_empty());
        }
        assert_eq!(s.emitted, 0);
        assert_eq!(fire(&w, &mut s, &bar("BTC", 3, 13.0, 1.0)).len(), 1);
        assert_eq!(s.emitted, 1);
        // And it keeps emitting, one per Event, once full.
        assert_eq!(fire(&w, &mut s, &bar("BTC", 4, 14.0, 1.0)).len(), 1);
    }

    /// Scale has to go, or the weights spend their capacity on units. Two
    /// instruments four orders of magnitude apart, moving identically, must
    /// reach the network as the same vector.
    #[test]
    fn identical_behaviour_at_different_prices_is_the_same_vector() {
        let w = Window::new("bar", "win", &OHLCV, 3);
        let feats = |scale: f64| {
            let mut s = Windows::default();
            let mut last = Vec::new();
            for (i, mult) in [1.0, 1.01, 0.995].iter().enumerate() {
                let out = fire(
                    &w,
                    &mut s,
                    &bar("X", i as i64, scale * mult, 1_000.0 * mult),
                );
                if let Some(e) = out.first() {
                    last = vector::unpack(e).expect("unpacks");
                }
            }
            last
        };
        let big = feats(50_000.0);
        let small = feats(0.5);
        assert_eq!(big.len(), 15);
        for (a, b) in big.iter().zip(&small) {
            assert!((a - b).abs() < 1e-12, "{a} vs {b}");
        }
        // The newest row is the base, so it is all zeros by construction.
        assert!(
            big[10..].iter().all(|x| x.abs() < 1e-12),
            "{:?}",
            &big[10..]
        );
    }

    /// A missing field is skipped and counted, never zeroed. A window must not
    /// invent a value it was not given.
    #[test]
    fn a_missing_field_is_skipped_and_counted() {
        let w = Window::new("bar", "win", &OHLCV, 2);
        let mut s = Windows::default();
        let mut broken = bar("BTC", 1, 100.0, 1.0);
        broken.fields.remove("vol");

        assert!(fire(&w, &mut s, &broken).is_empty());
        assert_eq!(s.skipped, 1);
        assert!(s.by_subject.is_empty(), "nothing partial was buffered");

        // A normalisation base of zero would produce an infinity.
        let w0 = Window::new("bar", "win", &["close"], 2);
        let mut s0 = Windows::default();
        fire(&w0, &mut s0, &bar("BTC", 1, 5.0, 1.0));
        assert!(fire(&w0, &mut s0, &bar("BTC", 2, 0.0, 1.0)).is_empty());
        assert_eq!(s0.skipped, 1);
    }

    /// A prediction has to come back out as the same shape it went in as, or it
    /// cannot be compared with the thing it is predicting.
    #[test]
    fn a_prediction_decodes_into_an_event_of_the_same_shape() {
        let d = Decode::new("pred", "bar", "forecast", &OHLCV, MINUTE);
        let mut s = Last::default();

        let reference = bar("BTC", 1_000, 100.0, 50.0);
        assert!(
            fire(&d, &mut s, &reference).is_empty(),
            "reference is stashed"
        );

        // +1% on every field.
        let pred = vector::pack_from(&reference, "pred", &[0.01; 5]).expect("packs");
        let out = fire(&d, &mut s, &pred);

        assert_eq!(out.len(), 1);
        let f = &out[0];
        assert_eq!(f.measurement, "forecast");
        assert_eq!(f.ts, 1_000 + MINUTE, "it is about the NEXT bar");
        assert_eq!(f.tags, reference.tags, "still about BTC on crypto");
        let close = f
            .fields
            .get("close")
            .and_then(Value::as_f64)
            .expect("close");
        assert!((close - 101.0).abs() < 1e-9, "{close}");
        assert_eq!(s.decoded, 1);
    }

    /// A prediction for a subject nothing has been seen for is refused, not
    /// applied to whatever reference happened to be lying around.
    #[test]
    fn a_prediction_with_no_reference_is_refused() {
        let d = Decode::new("pred", "bar", "forecast", &OHLCV, MINUTE);
        let mut s = Last::default();
        fire(&d, &mut s, &bar("BTC", 1, 100.0, 1.0));

        let orphan = vector::pack("pred", 1, &[0.01; 5])
            .expect("packs")
            .tag("market", "crypto")
            .tag("symbol", "DOGE");
        assert!(fire(&d, &mut s, &orphan).is_empty(), "not applied to BTC");
        assert_eq!(s.skipped, 1);
        assert_eq!(s.decoded, 0);
    }

    /// The whole path, through the kernel: bars in, a forecast Event out, still
    /// tagged with what it is about and stamped a bar ahead.
    ///
    /// The numbers are meaningless — nothing has trained — and the persistence
    /// baseline running alongside is the reason that will be obvious rather than
    /// flattering.
    #[test]
    fn a_cascade_turns_bars_into_a_forecast_event() {
        let size = 4;
        let width = size * OHLCV.len();
        let mut g = Tnn::new()
            .stage(
                "window",
                Managed::new(Window::new("bar", "win", &OHLCV, size)).with_id("window"),
            )
            .stage(
                "hidden",
                Managed::new(
                    Dense::new("win", "h", width, 8)
                        .with_seed(11)
                        .with_activation(Activation::Relu),
                )
                .with_id("hidden"),
            )
            .stage(
                "readout",
                Managed::new(Dense::new("h", "pred", 8, OHLCV.len()).with_seed(12))
                    .with_id("readout"),
            )
            .stage(
                "decode",
                Managed::new(Decode::new("pred", "bar", "forecast", &OHLCV, MINUTE))
                    .with_id("decode"),
            )
            .build()
            .expect("builds");

        let mut forecasts = 0;
        for i in 0..8 {
            let px = 100.0 + (i as f64) * 0.5;
            let log = g.run(vec![bar("BTC", i * MINUTE, px, 1_000.0)]);
            for ev in log.iter().filter(|e| e.measurement == "forecast") {
                forecasts += 1;
                assert_eq!(ev.tags.get("symbol").map(String::as_str), Some("BTC"));
                assert_eq!(ev.ts, i * MINUTE + MINUTE, "one bar ahead");
                assert_eq!(ev.fields.len(), OHLCV.len());
                assert!(
                    ev.fields.values().all(|v| v.as_f64().unwrap().is_finite()),
                    "{:?}",
                    ev.fields
                );
            }
        }
        assert_eq!(forecasts, 5, "one per bar once the window filled");
    }

    /// The baseline the network has to beat. On a series like this it is very
    /// hard to beat, which is exactly why it has to be measured rather than
    /// assumed.
    #[test]
    fn persistence_predicts_the_current_event_unchanged() {
        let p = Persistence::new("bar", "naive", MINUTE);
        let mut n = 0u64;
        let now = bar("BTC", 1_000, 100.0, 50.0);
        let out = fire(&p, &mut n, &now);

        assert_eq!(out.len(), 1);
        assert_eq!(out[0].ts, 1_000 + MINUTE);
        assert_eq!(out[0].tags, now.tags);
        assert_eq!(out[0].fields, now.fields, "the naive answer: no change");
        assert_eq!(n, 1);
    }

    /// The truth is stamped with the moment it was predicted FROM, not the
    /// moment that revealed it — otherwise it identifies with the wrong
    /// prediction.
    #[test]
    fn a_target_is_the_realised_change_stamped_at_the_prediction() {
        let t = Target::new("bar", "truth", &["close"]);
        let mut s = Last::default();

        assert!(
            fire(&t, &mut s, &bar("BTC", 1_000, 100.0, 1.0)).is_empty(),
            "the first Event has nothing before it to be the truth about"
        );
        let out = fire(&t, &mut s, &bar("BTC", 2_000, 101.0, 1.0));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].ts, 1_000, "belongs to the moment predicted from");
        let v = vector::unpack(&out[0]).expect("unpacks");
        assert!((v[0] - 0.01).abs() < 1e-12, "a 1% rise: {v:?}");
        assert_eq!(out[0].tags.get("symbol").map(String::as_str), Some("BTC"));
    }

    /// One subject's truth is never another's.
    #[test]
    fn targets_do_not_cross_subjects() {
        let t = Target::new("bar", "truth", &["close"]);
        let mut s = Last::default();
        fire(&t, &mut s, &bar("BTC", 1, 100.0, 1.0));
        assert!(
            fire(&t, &mut s, &bar("ETH", 2, 5.0, 1.0)).is_empty(),
            "ETH's first bar is not a truth about BTC"
        );
        let out = fire(&t, &mut s, &bar("ETH", 3, 5.5, 1.0));
        let v = vector::unpack(&out[0]).expect("unpacks");
        assert!((v[0] - 0.1).abs() < 1e-12, "ETH's own 10%: {v:?}");
    }
}
