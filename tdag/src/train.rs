//! **A network that learns** — forward, loss, backpropagation, update.
//!
//! [`Mlp`] is a stack of dense layers as ONE node. That is deliberate, and it is
//! the shape the kernel's own constraints force:
//!
//! Backpropagation needs the error at the last layer to reach the first. As
//! separate nodes that is a backward reach of `n-1`, which is exactly what
//! [`TnnError::OutOfBand`](crate::tnn::TnnError::OutOfBand) refuses — and
//! routing it as feedback would make every gradient a round stale, which is a
//! different algorithm (delayed gradients), not backprop. Inside one node the
//! reverse pass is just a loop, the kernel schedules the node, and nothing has
//! to be bent. The kernel stays a dataflow kernel; the autodiff stays in the
//! model, which is where every framework puts it.
//!
//! ## Learning on a stream
//!
//! Prediction and truth do not arrive together. The network emits a prediction
//! when features arrive and learns when the target arrives — which, for
//! next-event prediction, is one event later. So [`Mlp`] caches its forward pass
//! **per subject** and applies the update when the matching target turns up. A
//! target for a subject it never predicted for is refused, not applied to
//! whichever activations happened to be cached.
//!
//! ## What is deliberately not here
//!
//! Momentum, Adam, weight decay, batching, learning-rate schedules. Plain SGD on
//! one sample is the version whose gradient can be checked against a numerical
//! derivative and whose failure has one cause. The optimiser is the easy part to
//! add once the gradient is known correct.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::event::{Event, Value};
use crate::nn::{vector, Activation, Weights};
use crate::node::Ports;
use crate::plugin::Plugin;
use crate::series::subject;
use crate::supervision::Recovery;

/// One layer's shape and activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layer {
    pub width: usize,
    pub activation: Activation,
}

impl Layer {
    pub fn relu(width: usize) -> Layer {
        Layer {
            width,
            activation: Activation::Relu,
        }
    }
    pub fn tanh(width: usize) -> Layer {
        Layer {
            width,
            activation: Activation::Tanh,
        }
    }
    /// A readout. Linear, because squashing the output would bound what the
    /// network can predict to the range of the activation.
    pub fn linear(width: usize) -> Layer {
        Layer {
            width,
            activation: Activation::Linear,
        }
    }
}

/// The parameters, and what the network is in the middle of.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Net {
    /// One [`Weights`] per layer.
    pub layers: Vec<Weights>,
    /// Subject → the activations of its last forward pass, `a0 … aL`, waiting
    /// for the target that will turn them into an update.
    pub pending: BTreeMap<String, Vec<Vec<f64>>>,
    /// Updates applied.
    pub steps: u64,
    /// The most recent loss, and the running mean over every step.
    pub loss: f64,
    pub mean_loss: f64,
    /// Predictions and targets that could not be used.
    pub skipped: u64,
}

/// A multi-layer perceptron trained by backpropagation.
pub struct Mlp {
    input: String,
    target: String,
    output: String,
    loss_output: String,
    /// `[fan_in, layer1, layer2, …]` — `shape[0]` is the input width.
    widths: Vec<usize>,
    activations: Vec<Activation>,
    lr: f64,
    seed: u64,
    /// Cap on how many subjects may have an un-answered forward pass. Without
    /// it a stream whose targets never arrive grows `pending` forever.
    max_pending: usize,
}

/// Default cap on outstanding forward passes. Generous for a per-instrument
/// stream, small enough that a target-less stream is bounded rather than fatal.
pub const MAX_PENDING: usize = 4_096;

impl Mlp {
    /// A network taking `fan_in` features, through `layers`, emitting the width
    /// of the last one.
    pub fn new(input: &str, target: &str, output: &str, fan_in: usize, layers: &[Layer]) -> Mlp {
        let mut widths = vec![fan_in];
        widths.extend(layers.iter().map(|l| l.width));
        Mlp {
            input: input.into(),
            target: target.into(),
            output: output.into(),
            loss_output: "loss".into(),
            widths,
            activations: layers.iter().map(|l| l.activation).collect(),
            lr: 0.01,
            seed: 0,
            max_pending: MAX_PENDING,
        }
    }

    pub fn with_lr(mut self, lr: f64) -> Mlp {
        self.lr = lr;
        self
    }

    pub fn with_seed(mut self, seed: u64) -> Mlp {
        self.seed = seed;
        self
    }

    pub fn with_loss_output(mut self, ty: &str) -> Mlp {
        self.loss_output = ty.into();
        self
    }

    pub fn depth(&self) -> usize {
        self.activations.len()
    }

    pub fn fan_in(&self) -> usize {
        self.widths[0]
    }

    pub fn fan_out(&self) -> usize {
        *self.widths.last().expect("at least one layer")
    }

    /// The starting parameters — a pure function of the seed and the shape.
    ///
    /// Each layer is seeded from `seed + i` rather than continuing one
    /// generator, so inserting a layer does not silently re-roll every layer
    /// after it.
    pub fn init(&self) -> Net {
        let layers = (0..self.depth())
            .map(|i| {
                crate::nn::Dense::new("", "", self.widths[i], self.widths[i + 1])
                    .with_seed(self.seed.wrapping_add(i as u64))
                    .with_activation(self.activations[i])
                    .init()
            })
            .collect();
        Net {
            layers,
            ..Net::default()
        }
    }

    /// Every activation, `a0 … aL`, with `a0` the input. Kept whole because the
    /// backward pass needs each one.
    pub fn forward(&self, net: &Net, x: &[f64]) -> Vec<Vec<f64>> {
        let mut acts = Vec::with_capacity(self.depth() + 1);
        acts.push(x.to_vec());
        for i in 0..self.depth() {
            let (fan_in, fan_out) = (self.widths[i], self.widths[i + 1]);
            let w = &net.layers[i];
            let prev = &acts[i];
            let next = (0..fan_out)
                .map(|o| {
                    let row = &w.w[o * fan_in..(o + 1) * fan_in];
                    let sum = row.iter().zip(prev).map(|(a, b)| a * b).sum::<f64>() + w.b[o];
                    self.activations[i].apply(sum)
                })
                .collect();
            acts.push(next);
        }
        acts
    }

    /// Half the sum of squared error.
    ///
    /// The half is not cosmetic: it makes `dL/da = a - y` exactly, with no
    /// factor of two to lose track of between the loss and the gradient — which
    /// is the discrepancy a gradient check would otherwise report as a bug in
    /// backprop.
    pub fn loss(prediction: &[f64], target: &[f64]) -> f64 {
        0.5 * prediction
            .iter()
            .zip(target)
            .map(|(o, t)| (o - t) * (o - t))
            .sum::<f64>()
    }

    /// `(dW, db)` for every layer, by backpropagation.
    ///
    /// Each layer's incoming delta is computed from the OLD weights before that
    /// layer is touched — the gradients are all derived from the parameters the
    /// forward pass actually used.
    pub fn gradients(
        &self,
        net: &Net,
        acts: &[Vec<f64>],
        target: &[f64],
    ) -> (Vec<Vec<f64>>, Vec<Vec<f64>>) {
        let depth = self.depth();
        let mut dw: Vec<Vec<f64>> = vec![Vec::new(); depth];
        let mut db: Vec<Vec<f64>> = vec![Vec::new(); depth];

        // dL/dz at the output: (a - y) scaled by the output activation's slope.
        let last = &acts[depth];
        let mut delta: Vec<f64> = last
            .iter()
            .zip(target)
            .map(|(a, t)| (a - t) * self.activations[depth - 1].slope_from_output(*a))
            .collect();

        for i in (0..depth).rev() {
            let (fan_in, fan_out) = (self.widths[i], self.widths[i + 1]);
            let prev = &acts[i];

            let mut grad_w = vec![0.0; fan_in * fan_out];
            for (o, d) in delta.iter().enumerate() {
                for (j, a) in prev.iter().enumerate() {
                    grad_w[o * fan_in + j] = d * a;
                }
            }
            dw[i] = grad_w;
            db[i] = delta.clone();

            if i > 0 {
                // Wᵀδ, then through the previous layer's slope. Uses the
                // weights as they were, which is why the update happens after.
                let w = &net.layers[i];
                delta = (0..fan_in)
                    .map(|j| {
                        let sum: f64 = delta
                            .iter()
                            .enumerate()
                            .map(|(o, d)| w.w[o * fan_in + j] * d)
                            .sum();
                        sum * self.activations[i - 1].slope_from_output(prev[j])
                    })
                    .collect();
            }
        }
        (dw, db)
    }

    /// One SGD step: `w -= lr * dw`.
    pub fn apply(&self, net: &mut Net, dw: &[Vec<f64>], db: &[Vec<f64>]) {
        for i in 0..self.depth() {
            for (w, g) in net.layers[i].w.iter_mut().zip(&dw[i]) {
                *w -= self.lr * g;
            }
            for (b, g) in net.layers[i].b.iter_mut().zip(&db[i]) {
                *b -= self.lr * g;
            }
        }
        net.steps += 1;
    }

    /// Forward, loss, backward, update — the whole step, for one sample.
    /// Returns the loss before the update.
    pub fn learn(&self, net: &mut Net, x: &[f64], y: &[f64]) -> f64 {
        let acts = self.forward(net, x);
        let loss = Mlp::loss(&acts[self.depth()], y);
        let (dw, db) = self.gradients(net, &acts, y);
        self.apply(net, &dw, &db);
        loss
    }

    fn record(&self, net: &mut Net, loss: f64) {
        net.loss = loss;
        // Running mean, so a single spike does not read as a trend.
        let n = net.steps as f64;
        net.mean_loss += (loss - net.mean_loss) / n.max(1.0);
    }
}

impl Plugin for Mlp {
    type State = Net;

    fn ports(&self) -> Ports {
        Ports::new(
            &[&self.input, &self.target],
            &[&self.output, &self.loss_output],
        )
    }

    fn handle(&self, net: &mut Net, ev: &Event, out: &mut Vec<Event>) {
        if net.layers.is_empty() {
            *net = self.init();
        }
        let key = subject(ev);
        let v = match vector::unpack(ev) {
            Ok(v) => v,
            Err(err) => {
                net.skipped += 1;
                tracing::warn!(
                    event_type = %ev.measurement,
                    error = %err,
                    "TRAIN.UNREADABLE: event skipped"
                );
                return;
            }
        };

        if ev.measurement == self.input {
            if v.len() != self.fan_in() {
                net.skipped += 1;
                tracing::warn!(
                    got = v.len(),
                    want = self.fan_in(),
                    "TRAIN.SHAPE: features are the wrong width — event skipped"
                );
                return;
            }
            // A stream whose targets never arrive must not grow `pending`
            // without bound. Refusing the NEW one keeps whatever is already
            // outstanding answerable, and says so once per occurrence.
            if !net.pending.contains_key(&key) && net.pending.len() >= self.max_pending {
                net.skipped += 1;
                tracing::warn!(
                    pending = net.pending.len(),
                    "TRAIN.PENDING_FULL: too many subjects await a target — \
                     forward pass skipped"
                );
                return;
            }
            let acts = self.forward(net, &v);
            match vector::pack_from(ev, &self.output, &acts[self.depth()]) {
                Ok(pred) => out.push(pred),
                Err(err) => {
                    net.skipped += 1;
                    tracing::warn!(error = %err, "TRAIN.UNWRITABLE: prediction not packed");
                    return;
                }
            }
            net.pending.insert(key, acts);
            return;
        }

        // A target. It answers a forward pass for the SAME subject or nothing.
        if v.len() != self.fan_out() {
            net.skipped += 1;
            tracing::warn!(
                got = v.len(),
                want = self.fan_out(),
                "TRAIN.SHAPE: target is the wrong width — event skipped"
            );
            return;
        }
        let Some(acts) = net.pending.remove(&key) else {
            net.skipped += 1;
            tracing::warn!(
                subject = %key,
                "TRAIN.NO_FORWARD: a target arrived for a subject with no \
                 outstanding prediction — nothing to learn from"
            );
            return;
        };

        let loss = Mlp::loss(&acts[self.depth()], &v);
        let (dw, db) = self.gradients(net, &acts, &v);
        self.apply(net, &dw, &db);
        self.record(net, loss);

        out.push(
            ev.derive(&self.loss_output)
                .field("loss", Value::Float(loss))
                .field("mean_loss", Value::Float(net.mean_loss))
                .field("steps", Value::Int(net.steps as i64)),
        );
    }

    /// **Remove, not restart.** A restart resets `State` to `Default`, and for a
    /// network that means every update it has ever applied is discarded and
    /// silently replaced by the initial weights. Nothing downstream could tell:
    /// the predictions keep coming, they are just worthless. A layer that only
    /// runs forward can be STATELESS because its weights are reproducible from
    /// the seed; the moment it learns, they are not.
    fn recovery(&self) -> Recovery {
        Recovery::Remove
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xor_net() -> Mlp {
        Mlp::new("x", "y", "pred", 2, &[Layer::tanh(6), Layer::linear(1)])
            .with_seed(7)
            .with_lr(0.5)
    }

    /// **The test backpropagation lives or dies by.** Every analytic gradient is
    /// compared with a central finite difference of the loss. If a single index
    /// is transposed, a slope is wrong, or a delta is computed from already-
    /// updated weights, this fails and nothing else has to be trusted.
    #[test]
    fn every_gradient_matches_a_numerical_derivative() {
        let m = Mlp::new(
            "x",
            "y",
            "p",
            3,
            &[Layer::tanh(4), Layer::relu(3), Layer::linear(2)],
        )
        .with_seed(21);
        let net = m.init();
        let x = [0.4, -1.1, 0.7];
        let y = [0.3, -0.6];

        let acts = m.forward(&net, &x);
        let (dw, db) = m.gradients(&net, &acts, &y);

        let eps = 1e-6;
        let loss_with = |net: &Net| Mlp::loss(&m.forward(net, &x)[m.depth()], &y);

        for layer in 0..m.depth() {
            for (idx, analytic) in dw[layer].iter().enumerate() {
                let mut up = net.clone();
                up.layers[layer].w[idx] += eps;
                let mut down = net.clone();
                down.layers[layer].w[idx] -= eps;
                let numeric = (loss_with(&up) - loss_with(&down)) / (2.0 * eps);
                assert!(
                    (numeric - analytic).abs() < 1e-6,
                    "W layer {layer} index {idx}: numeric {numeric}, analytic {analytic}"
                );
            }
            for (idx, analytic) in db[layer].iter().enumerate() {
                let mut up = net.clone();
                up.layers[layer].b[idx] += eps;
                let mut down = net.clone();
                down.layers[layer].b[idx] -= eps;
                let numeric = (loss_with(&up) - loss_with(&down)) / (2.0 * eps);
                assert!(
                    (numeric - analytic).abs() < 1e-6,
                    "b layer {layer} index {idx}: numeric {numeric}, analytic {analytic}"
                );
            }
        }
    }

    /// The loss and the gradient have to agree about the factor of two, or a
    /// gradient check reports a bug that is really a bookkeeping slip.
    #[test]
    fn the_loss_is_half_the_squared_error() {
        assert_eq!(Mlp::loss(&[3.0], &[1.0]), 2.0); // 0.5 * 2²
        assert_eq!(Mlp::loss(&[1.0, 2.0], &[1.0, 2.0]), 0.0);
    }

    /// XOR: not linearly separable, so learning it is evidence the hidden layer
    /// and the backward pass through it are both doing something.
    #[test]
    fn it_learns_xor() {
        let m = xor_net();
        let mut net = m.init();
        let data = [
            ([0.0, 0.0], [0.0]),
            ([0.0, 1.0], [1.0]),
            ([1.0, 0.0], [1.0]),
            ([1.0, 1.0], [0.0]),
        ];

        let before: f64 = data
            .iter()
            .map(|(x, y)| Mlp::loss(&m.forward(&net, x)[m.depth()], y))
            .sum();
        for _ in 0..4_000 {
            for (x, y) in &data {
                m.learn(&mut net, x, y);
            }
        }
        let after: f64 = data
            .iter()
            .map(|(x, y)| Mlp::loss(&m.forward(&net, x)[m.depth()], y))
            .sum();

        assert!(after < before * 0.01, "loss {before} -> {after}");
        for (x, y) in &data {
            let p = m.forward(&net, x)[m.depth()][0];
            assert!((p - y[0]).abs() < 0.1, "{x:?} -> {p}, want {}", y[0]);
        }
    }

    /// A linear readout with no hidden layer CANNOT learn XOR. If this passed,
    /// `it_learns_xor` would be proving nothing about the hidden layer.
    #[test]
    fn a_network_with_no_hidden_layer_cannot_learn_xor() {
        let m = Mlp::new("x", "y", "p", 2, &[Layer::linear(1)])
            .with_seed(7)
            .with_lr(0.1);
        let mut net = m.init();
        let data = [
            ([0.0, 0.0], [0.0]),
            ([0.0, 1.0], [1.0]),
            ([1.0, 0.0], [1.0]),
            ([1.0, 1.0], [0.0]),
        ];
        for _ in 0..4_000 {
            for (x, y) in &data {
                m.learn(&mut net, x, y);
            }
        }
        let worst = data
            .iter()
            .map(|(x, y)| (m.forward(&net, x)[m.depth()][0] - y[0]).abs())
            .fold(0.0_f64, f64::max);
        assert!(worst > 0.4, "a linear model should not manage XOR: {worst}");
    }

    /// Training is a pure function of the seed and the data. Two runs of the
    /// same blueprint must produce the same network, or a result cannot be
    /// attributed to the change that was made.
    #[test]
    fn training_is_reproducible() {
        let run = || {
            let m = xor_net();
            let mut net = m.init();
            for i in 0..200 {
                let x = [(i % 3) as f64, (i % 2) as f64];
                m.learn(&mut net, &x, &[(i % 5) as f64 * 0.1]);
            }
            net
        };
        assert_eq!(run(), run());
    }

    // ---- as a node ---------------------------------------------------------

    fn fire(m: &Mlp, net: &mut Net, ev: &Event) -> Vec<Event> {
        let mut out = Vec::new();
        m.handle(net, ev, &mut out);
        out
    }

    fn vec_ev(ty: &str, symbol: &str, v: &[f64]) -> Event {
        vector::pack(ty, 1, v).expect("packs").tag("symbol", symbol)
    }

    /// Features in, prediction out; target in, loss out and weights moved.
    #[test]
    fn a_prediction_is_emitted_first_and_the_update_waits_for_the_target() {
        let m = xor_net();
        let mut net = Net::default();

        let out = fire(&m, &mut net, &vec_ev("x", "BTC", &[1.0, 0.0]));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].measurement, "pred");
        assert_eq!(net.steps, 0, "nothing has been learned yet");
        assert_eq!(net.pending.len(), 1, "the forward pass is held");
        let before = net.layers[0].w.clone();

        let out = fire(&m, &mut net, &vec_ev("y", "BTC", &[1.0]));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].measurement, "loss");
        assert!(out[0].fields.contains_key("loss"));
        assert_eq!(net.steps, 1);
        assert!(net.pending.is_empty(), "answered and released");
        assert_ne!(net.layers[0].w, before, "the weights moved");
    }

    /// A target must answer the SAME subject's forward pass. Applying BTC's
    /// truth to ETH's activations would train the network on a pairing that
    /// never happened, and nothing would report it.
    #[test]
    fn a_target_never_answers_another_subjects_prediction() {
        let m = xor_net();
        let mut net = Net::default();

        fire(&m, &mut net, &vec_ev("x", "BTC", &[1.0, 0.0]));
        let out = fire(&m, &mut net, &vec_ev("y", "ETH", &[1.0]));

        assert!(out.is_empty(), "no loss: there was nothing to answer");
        assert_eq!(net.steps, 0, "and nothing was learned");
        assert_eq!(net.skipped, 1);
        assert_eq!(net.pending.len(), 1, "BTC is still waiting");
    }

    /// Two subjects learn independently through one network — each target lands
    /// on its own forward pass.
    #[test]
    fn two_subjects_train_the_same_network_without_crossing() {
        let m = xor_net();
        let mut net = Net::default();

        fire(&m, &mut net, &vec_ev("x", "BTC", &[1.0, 0.0]));
        fire(&m, &mut net, &vec_ev("x", "ETH", &[0.0, 1.0]));
        assert_eq!(net.pending.len(), 2);

        fire(&m, &mut net, &vec_ev("y", "ETH", &[1.0]));
        fire(&m, &mut net, &vec_ev("y", "BTC", &[1.0]));
        assert_eq!(net.steps, 2);
        assert_eq!(net.skipped, 0);
        assert!(net.pending.is_empty());
    }

    /// A stream whose targets never arrive must not grow `pending` for ever.
    #[test]
    fn outstanding_forward_passes_are_bounded() {
        let mut m = xor_net();
        m.max_pending = 3;
        let mut net = Net::default();

        for i in 0..10 {
            fire(&m, &mut net, &vec_ev("x", &format!("S{i}"), &[1.0, 0.0]));
        }
        assert_eq!(net.pending.len(), 3, "capped");
        assert_eq!(net.skipped, 7);

        // A subject already outstanding may still predict again — the cap is on
        // how many SUBJECTS are unanswered, not on refusing everyone once full.
        let out = fire(&m, &mut net, &vec_ev("x", "S0", &[0.0, 1.0]));
        assert_eq!(out.len(), 1);
    }

    /// A network that learns cannot be restarted: a reset silently replaces
    /// every update it ever applied with the initial weights, and the
    /// predictions keep coming, worthless and indistinguishable.
    #[test]
    fn a_learning_network_is_removed_rather_than_restarted() {
        assert_eq!(xor_net().recovery(), Recovery::Remove);
    }

    /// The wrong width is refused on both sides rather than reshaped.
    #[test]
    fn wrongly_shaped_features_or_targets_are_skipped() {
        let m = xor_net();
        let mut net = Net::default();

        assert!(fire(&m, &mut net, &vec_ev("x", "BTC", &[1.0])).is_empty());
        assert!(fire(&m, &mut net, &vec_ev("x", "BTC", &[1.0, 2.0, 3.0])).is_empty());
        assert_eq!(net.skipped, 2);

        fire(&m, &mut net, &vec_ev("x", "BTC", &[1.0, 0.0]));
        assert!(fire(&m, &mut net, &vec_ev("y", "BTC", &[1.0, 2.0])).is_empty());
        assert_eq!(net.skipped, 3);
        assert_eq!(net.steps, 0);
    }
}
