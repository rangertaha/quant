//! **Plugins and the node that manages them.**
//!
//! A [`Plugin`] is domain logic and nothing else. The [`Managed`] node around it
//! owns everything the kernel cares about — state, health, counters, panic
//! containment — so a plugin author writes `handle` and stops.
//!
//! ## The state belongs to the node, not the plugin
//!
//! This is the whole point, and it inverts a constraint the kernel has carried
//! from the start. When a plugin owns its own state, the kernel cannot reach it,
//! so restarting means rebuilding from config — with **empty state**. A moving
//! average silently re-warms; a position-tracking gate comes back believing it
//! holds nothing. That is why supervision defaults to *remove* rather than
//! *restart*: not because removal is better, but because restart was unsafe.
//!
//! With the state declared as [`Plugin::State`] and held here, the node can
//! reset it, snapshot it, or carry it across a rebuild. Restart stops being
//! dangerous, and the plugin becomes a function of `(state, event)` — testable
//! without constructing a graph.
//!
//! ## State must be serialisable, and that is the strict part
//!
//! [`Plugin::State`] requires `Serialize + DeserializeOwned`. That buys
//! checkpointing — surviving a PROCESS restart, resuming from a snapshot rather
//! than replaying from the beginning — and it is required up front because a
//! trait bound is viral: free to add with no plugins, a migration with forty.
//!
//! The strictness is the feature. A socket, a file handle, a compiled script AST
//! or a channel cannot be serialised, so a plugin cannot hold one — and combined
//! with `&self`, it cannot hold one anywhere. That forces a clean split:
//!
//! - **Node plugins** are pure compute with serialisable state: restartable and
//!   checkpointable.
//! - **Services** own the I/O — connections, stream positions, credentials — and
//!   are deliberately NOT wrapped here, because they hold exactly what cannot be
//!   checkpointed.
//!
//! A case that genuinely cannot satisfy the bound is the signal that it should
//! have been a service.
//!
//! ## Failing is a ladder, not a switch
//!
//! A plugin that panics has not necessarily corrupted itself. The commonest
//! cause is one malformed Event, and resetting the state for that destroys a
//! warm indicator or a running count to fix something that was never broken —
//! and then replays straight into the same failure on the next Event.
//!
//! So [`Managed`] escalates rather than reacting:
//!
//! 1. **Skip the Event, keep the state.** One bad input is one bad input.
//! 2. **Reset the state** once failures pass `reset_after`. If the plugin keeps
//!    failing, its own memory is the likelier suspect.
//! 3. **Detach** once they pass the recovery budget. Terminal.
//!
//! Each step is reported, and the counters carried in the report are what let an
//! operator tell the cases apart: failing from the first Event is a wiring or
//! config fault; failing after a million is data-dependent.
//!
//! ## What a plugin may not do
//!
//! Hold state the node cannot see. A plugin that keeps something in a field
//! rather than in `State` still *works*, but it silently opts out of restart and
//! checkpointing — the node will reset `State` and the hidden field will
//! survive, which is worse than either. The rule is **declared state or no
//! state**; a plugin that needs to keep something the kernel cannot manage
//! should say so in its recovery policy instead.

use crate::event::Event;
use crate::node::{Node, Ports};
use crate::supervision::{Health, Recovery};

/// Domain logic: what to do with an Event.
///
/// Note `&self` — a plugin is configuration plus behaviour, not a mutable
/// object. Everything that changes lives in [`State`](Self::State), which the
/// node owns. That is what makes the plugin restartable and its state
/// snapshottable, and it is enforced by the signature rather than by convention.
pub trait Plugin: Send {
    /// Everything this plugin remembers between Events.
    ///
    /// `Default` so the node can construct a fresh one to restart, without
    /// asking the plugin — which may be the thing that failed.
    ///
    /// `Serialize + DeserializeOwned` so it can be checkpointed and restored
    /// across a process restart. See the module docs for why this is required
    /// rather than opt-in, and what it deliberately excludes.
    type State: Default + Send + serde::Serialize + serde::de::DeserializeOwned;

    /// The Types consumed and emitted — the wiring contract.
    fn ports(&self) -> Ports;

    /// React to one Event.
    ///
    /// Takes `&mut State` rather than moving it in and out: a plugin on a hot
    /// path should not pay a copy per Event to satisfy a purity that buys
    /// nothing here — the node still owns the value.
    fn handle(&self, state: &mut Self::State, ev: &Event, out: &mut Vec<Event>);

    /// What the kernel should do if this plugin fails.
    ///
    /// Defaults to [`Recovery::STATELESS`] — the opposite of the bare `Node`
    /// default, and safe here precisely BECAUSE the node owns the state. A
    /// restart resets `State` to `Default`, which is exactly what a rebuild
    /// would have produced.
    fn recovery(&self) -> Recovery {
        Recovery::STATELESS
    }
}

/// A plugin plus the state and bookkeeping the kernel manages for it.
///
/// This is what the graph actually holds. Everything a plugin author would
/// otherwise re-implement — and usually forget — lives here once.
pub struct Managed<P: Plugin> {
    plugin: P,
    state: P::State,
    /// Events handled since the last reset. Counted here rather than by each
    /// plugin, so the number means the same thing everywhere.
    handled: u64,
    /// Times the state has been reset by a restart.
    resets: u64,
    /// Supervision state — the node's own, so a failure is visible without
    /// asking the graph.
    health: Health,
    /// Consecutive failures since the last success.
    failures: u64,
    /// How many consecutive failures before the state is suspected and reset.
    reset_after: u64,
    /// Identity, for reports. A failure that cannot be attributed is a failure
    /// nobody can act on.
    id: String,
}

/// Consecutive failures tolerated before the plugin's own state is suspected.
///
/// Low, because the cheap explanation — one malformed Event — is exhausted
/// quickly, and holding a possibly-corrupt state for long is worse than
/// discarding a warm one.
const DEFAULT_RESET_AFTER: u64 = 3;

impl<P: Plugin> Managed<P> {
    pub fn new(plugin: P) -> Managed<P> {
        Managed {
            plugin,
            state: P::State::default(),
            handled: 0,
            resets: 0,
            health: Health::Ok,
            failures: 0,
            reset_after: DEFAULT_RESET_AFTER,
            id: String::from("<unnamed>"),
        }
    }

    /// Name this node, for reports.
    pub fn with_id(mut self, id: impl Into<String>) -> Managed<P> {
        self.id = id.into();
        self
    }

    /// Override how many consecutive failures are tolerated before the state is
    /// suspected and reset.
    pub fn with_reset_after(mut self, n: u64) -> Managed<P> {
        self.reset_after = n.max(1);
        self
    }

    /// Supervision state.
    pub fn health(&self) -> &Health {
        &self.health
    }

    /// Consecutive failures since the last success.
    pub fn failures(&self) -> u64 {
        self.failures
    }

    /// Discard the state and start again, keeping the plugin.
    ///
    /// This is what makes restart safe. The kernel does not have to rebuild the
    /// plugin from config — which could fail, or pick up an edited config
    /// mid-run — it only has to forget what the plugin remembered.
    pub fn restart(&mut self) {
        self.state = P::State::default();
        self.resets += 1;
    }

    /// Read the managed state. For assertions and for reporting; a caller that
    /// mutates through this has taken ownership back.
    pub fn state(&self) -> &P::State {
        &self.state
    }

    /// Snapshot the state for durable storage.
    ///
    /// The node can do this for ANY plugin because the bound guarantees it —
    /// there is no "this one cannot be checkpointed" case to handle at the call
    /// site, which is the whole reason the bound is required rather than opt-in.
    ///
    /// **Exact for floats.** `serde_json`'s default parser is not
    /// correctly-rounded — it lands a unit in the last place away on roughly one
    /// value in eight — so a restored plugin would compute *nearly* what it
    /// computed before, and a replay would diverge from the run it was meant to
    /// reproduce. The crate enables `float_roundtrip` for this reason; see
    /// `a_checkpoint_of_floats_restores_bit_for_bit`.
    ///
    /// **Verified before it is returned.** JSON has no way to write a NaN or an
    /// infinity, so `serde_json` emits `null` and the snapshot silently becomes
    /// one that `restore` will refuse. Writing it succeeds, restoring it fails,
    /// and by then the state it was supposed to preserve is gone. So the
    /// snapshot is parsed back here and the error surfaces at the point where
    /// the operator can still do something about it — the state is still in
    /// memory, and a plugin whose numbers have gone non-finite is worth knowing
    /// about anyway. Costs a second pass over the snapshot, which is affordable
    /// because checkpointing is not on the event path.
    pub fn checkpoint(&self) -> Result<Vec<u8>, serde_json::Error> {
        let bytes = serde_json::to_vec(&self.state)?;
        serde_json::from_slice::<P::State>(&bytes)?;
        Ok(bytes)
    }

    /// Restore state from a snapshot, replacing whatever is held.
    ///
    /// A snapshot that does not deserialise is REFUSED and the current state is
    /// left untouched. Silently falling back to `Default` would present a
    /// blank-slate plugin as a restored one — an indicator reporting values it
    /// has not warmed up for, or a counter starting from zero and looking
    /// authoritative.
    pub fn restore(&mut self, bytes: &[u8]) -> Result<(), serde_json::Error> {
        self.state = serde_json::from_slice(bytes)?;
        Ok(())
    }

    pub fn handled(&self) -> u64 {
        self.handled
    }

    pub fn resets(&self) -> u64 {
        self.resets
    }
}

impl<P: Plugin> Node for Managed<P> {
    fn ports(&self) -> Ports {
        self.plugin.ports()
    }

    fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
        // A detached plugin never runs again. Checked here as well as by the
        // graph, so the guarantee holds for any caller.
        if !self.health.attached() {
            return;
        }

        // Panic containment lives HERE, next to the state it protects — rather
        // than in the graph, which can only detach a node it has no way to
        // repair. Catching it at the node means the escalation ladder below has
        // somewhere to run.
        let plugin = &self.plugin;
        let state = &mut self.state;
        let mut scratch = Vec::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            plugin.handle(state, ev, &mut scratch);
        }));

        match result {
            Ok(()) => {
                out.append(&mut scratch);
                self.handled += 1;
                // A success clears the streak: the ladder measures CONSECUTIVE
                // failures, so an occasional bad Event never accumulates into a
                // removal.
                self.failures = 0;
                if matches!(self.health, Health::Degraded { .. }) {
                    self.health = Health::Ok;
                }
            }
            Err(_) => {
                // Whatever the plugin emitted before panicking is discarded: a
                // partial reaction to an Event is not a reaction, and passing
                // half of one downstream is worse than passing none.
                self.failures += 1;
                crate::telemetry::plugin_panic(
                    &self.id,
                    &ev.measurement,
                    self.handled,
                    self.failures,
                );
                self.health = self.health.after_failure(self.plugin.recovery());

                if !self.health.attached() {
                    crate::telemetry::plugin_removed(
                        &self.id,
                        self.failures,
                        match &self.health {
                            Health::Removed { reason, .. } => reason.as_str(),
                            _ => "unknown",
                        },
                    );
                } else if self.failures >= self.reset_after {
                    // Step 2: the cheap explanation is exhausted. Suspect the
                    // state rather than the input.
                    self.restart();
                    crate::telemetry::plugin_reset(&self.id, self.failures, self.resets);
                }
            }
        }
    }

    fn recovery(&self) -> Recovery {
        self.plugin.recovery()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Value;

    /// A running total — the simplest thing with state worth managing.
    struct Summing {
        output: String,
    }

    #[derive(Default, serde::Serialize, serde::Deserialize)]
    struct Total(f64);

    impl Plugin for Summing {
        type State = Total;

        fn ports(&self) -> Ports {
            Ports::new(&["n"], &[&self.output])
        }

        fn handle(&self, state: &mut Total, ev: &Event, out: &mut Vec<Event>) {
            let Some(v) = ev.get_f64("value") else { return };
            state.0 += v;
            out.push(Event::new(&self.output, ev.ts).field("value", Value::Float(state.0)));
        }
    }

    fn n(v: f64, ts: i64) -> Event {
        Event::new("n", ts).field("value", Value::Float(v))
    }

    fn drive(node: &mut Managed<Summing>, values: &[f64]) -> Vec<f64> {
        let mut seen = Vec::new();
        for (i, v) in values.iter().enumerate() {
            let mut out = Vec::new();
            node.handle(&n(*v, i as i64), &mut out);
            seen.extend(out.iter().filter_map(|e| e.get_f64("value")));
        }
        seen
    }

    #[test]
    fn the_node_carries_the_state_between_events() {
        let mut node = Managed::new(Summing {
            output: "total".into(),
        });
        assert_eq!(drive(&mut node, &[1.0, 2.0, 3.0]), vec![1.0, 3.0, 6.0]);
        assert_eq!(node.state().0, 6.0);
        assert_eq!(node.handled(), 3);
    }

    /// THE point of the wrapper. Restart forgets what the plugin remembered,
    /// without rebuilding the plugin — so it cannot fail, and it cannot pick up
    /// a config edited since startup.
    #[test]
    fn restart_resets_the_state_and_keeps_the_plugin() {
        let mut node = Managed::new(Summing {
            output: "total".into(),
        });
        drive(&mut node, &[10.0, 10.0]);
        assert_eq!(node.state().0, 20.0);

        node.restart();

        assert_eq!(node.state().0, 0.0, "state forgotten");
        assert_eq!(node.resets(), 1);
        // The plugin survived: it still emits under its configured Type.
        let mut out = Vec::new();
        node.handle(&n(5.0, 9), &mut out);
        assert_eq!(out[0].measurement, "total");
        assert_eq!(out[0].get_f64("value"), Some(5.0), "counting from zero");
    }

    /// A managed plugin defaults to RESTARTABLE, the opposite of a bare `Node`.
    /// Safe only because the node owns the state — a restart produces exactly
    /// what rebuilding from config would have produced.
    #[test]
    fn managed_plugins_default_to_restartable() {
        let node = Managed::new(Summing {
            output: "total".into(),
        });
        assert_eq!(node.recovery(), Recovery::STATELESS);
        // ...whereas a bare Node, whose state the kernel cannot reach, does not.
        assert_eq!(Recovery::default(), Recovery::Remove);
    }

    /// A plugin is a function of (state, event), so it can be exercised with no
    /// graph, no runtime, and no node — which is most of what makes plugins
    /// testable.
    #[test]
    fn a_plugin_is_testable_without_a_graph() {
        let p = Summing {
            output: "total".into(),
        };
        let mut state = Total::default();
        let mut out = Vec::new();
        p.handle(&mut state, &n(4.0, 1), &mut out);
        p.handle(&mut state, &n(6.0, 2), &mut out);
        assert_eq!(state.0, 10.0);
        assert_eq!(out.len(), 2);
    }

    /// Checkpointing works for ANY plugin, because the bound guarantees it.
    /// This is what the strict requirement buys: no "cannot be checkpointed"
    /// case for a caller to handle.
    #[test]
    fn state_survives_a_checkpoint_and_restore() {
        let mut node = Managed::new(Summing {
            output: "total".into(),
        });
        drive(&mut node, &[7.0, 8.0]);
        let snapshot = node.checkpoint().expect("serialises");

        // A fresh node — as after a process restart — starts blank...
        let mut revived = Managed::new(Summing {
            output: "total".into(),
        });
        assert_eq!(revived.state().0, 0.0);

        // ...and restoring picks up exactly where the other left off.
        revived.restore(&snapshot).expect("restores");
        assert_eq!(revived.state().0, 15.0);
        let mut out = Vec::new();
        revived.handle(&n(5.0, 3), &mut out);
        assert_eq!(
            out[0].get_f64("value"),
            Some(20.0),
            "continues, not restarts"
        );
    }

    /// A corrupt snapshot is REFUSED, leaving the current state untouched.
    /// Falling back to `Default` would present a blank plugin as a restored one.
    #[test]
    fn a_corrupt_snapshot_is_refused_rather_than_silently_reset() {
        let mut node = Managed::new(Summing {
            output: "total".into(),
        });
        drive(&mut node, &[3.0]);
        assert!(node.restore(b"not json").is_err());
        assert_eq!(node.state().0, 3.0, "state left alone on a bad restore");
    }

    /// Fails only on Events carrying a poison value — the commonest real shape,
    /// where the INPUT is bad and the plugin's own state is fine.
    struct Fragile;

    #[derive(Default, serde::Serialize, serde::Deserialize)]
    struct Count(u64);

    impl Plugin for Fragile {
        type State = Count;
        fn ports(&self) -> Ports {
            Ports::new(&["n"], &["ok"])
        }
        fn handle(&self, state: &mut Count, ev: &Event, out: &mut Vec<Event>) {
            if ev.get_f64("value") == Some(-1.0) {
                panic!("poison");
            }
            state.0 += 1;
            out.push(Event::new("ok", ev.ts));
        }
    }

    fn quietly<T>(f: impl FnOnce() -> T) -> T {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let r = f();
        std::panic::set_hook(prev);
        r
    }

    /// Step 1: one bad Event costs that Event, not the state. Resetting here
    /// would destroy a warm plugin to fix something that was never broken.
    #[test]
    fn one_bad_event_is_skipped_and_the_state_survives() {
        let mut node = Managed::new(Fragile).with_id("fragile");
        let mut out = Vec::new();
        node.handle(&n(1.0, 1), &mut out);
        node.handle(&n(1.0, 2), &mut out);
        assert_eq!(node.state().0, 2);

        quietly(|| node.handle(&n(-1.0, 3), &mut out));

        assert_eq!(node.state().0, 2, "state kept");
        assert_eq!(node.failures(), 1);
        assert_eq!(node.resets(), 0, "not reset for one bad input");
        assert!(node.health().attached());
        // Nothing partial escaped from the failed call.
        assert_eq!(out.len(), 2);
    }

    /// A success clears the streak, so occasional bad Events never accumulate
    /// into a removal.
    #[test]
    fn a_success_clears_the_failure_streak() {
        let mut node = Managed::new(Fragile).with_id("fragile");
        let mut out = Vec::new();
        quietly(|| node.handle(&n(-1.0, 1), &mut out));
        assert_eq!(node.failures(), 1);
        node.handle(&n(1.0, 2), &mut out);
        assert_eq!(node.failures(), 0, "streak reset by a success");
        assert_eq!(node.health(), &Health::Ok);
    }

    /// Step 2: once the cheap explanation is exhausted, suspect the state.
    #[test]
    fn repeated_failures_reset_the_state() {
        let mut node = Managed::new(Fragile).with_id("fragile").with_reset_after(2);
        let mut out = Vec::new();
        node.handle(&n(1.0, 1), &mut out);
        assert_eq!(node.state().0, 1);

        quietly(|| {
            node.handle(&n(-1.0, 2), &mut out);
            node.handle(&n(-1.0, 3), &mut out);
        });

        assert_eq!(node.resets(), 1, "state suspected after 2 consecutive");
        assert_eq!(node.state().0, 0, "and discarded");
    }

    /// Step 3: past the budget it is detached, and a detached plugin never runs
    /// again — checked at the node, so the guarantee does not depend on the
    /// graph remembering.
    #[test]
    fn exhausting_the_budget_detaches_the_plugin_permanently() {
        let mut node = Managed::new(Fragile).with_id("fragile");
        let mut out = Vec::new();
        // STATELESS permits 3 failures; the 4th exceeds it.
        quietly(|| {
            for ts in 0..4 {
                node.handle(&n(-1.0, ts), &mut out);
            }
        });
        assert!(!node.health().attached(), "detached: {:?}", node.health());

        // A good Event now does nothing at all.
        let before = node.handled();
        node.handle(&n(1.0, 99), &mut out);
        assert_eq!(node.handled(), before, "a detached plugin does not run");
    }

    #[test]
    fn ports_come_from_the_plugin() {
        let node = Managed::new(Summing {
            output: "total".into(),
        });
        assert!(node.ports().accepts("n"));
        assert!(node.ports().emits("total"));
    }

    /// **Every plugin holding an `f64` depends on this.** A checkpoint that
    /// comes back a ULP off is worse than one that fails: the plugin resumes
    /// and computes something slightly different for the rest of its life, and
    /// a replay silently stops reproducing the run it is replaying.
    ///
    /// `serde_json`'s default float parser is not correctly-rounded. Without
    /// the crate's `float_roundtrip` feature roughly one value in eight fails
    /// this — verified by removing the feature and watching it go red.
    #[test]
    fn a_checkpoint_of_floats_restores_bit_for_bit() {
        // Awkward on purpose: irrational, subnormal, tiny, negative zero, and
        // the two that actually failed when this was found.
        let awkward: Vec<f64> = vec![
            -0.011_453_528_921_683_843,
            0.189_353_130_424_897_38,
            std::f64::consts::PI,
            std::f64::consts::E * 1e-17,
            1.0 / 3.0,
            f64::MIN_POSITIVE,
            -0.0,
            5e-324, // smallest subnormal
        ];
        let json = serde_json::to_vec(&awkward).expect("serialises");
        let back: Vec<f64> = serde_json::from_slice(&json).expect("deserialises");
        for (i, (a, b)) in awkward.iter().zip(&back).enumerate() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "element {i}: {a:?} came back as {b:?}"
            );
        }

        // And through the real path, on a plugin whose state is a float: a
        // restored plugin must continue from EXACTLY where it stopped.
        let mut node = Managed::new(Summing {
            output: "total".into(),
        });
        let seen = drive(&mut node, &awkward);
        let snapshot = node.checkpoint().expect("checkpoints");

        let mut restored = Managed::new(Summing {
            output: "total".into(),
        });
        restored.restore(&snapshot).expect("restores");
        assert_eq!(
            restored.state().0.to_bits(),
            seen.last().expect("summed").to_bits()
        );
    }

    /// JSON cannot write a NaN or an infinity — `serde_json` emits `null`, and
    /// the snapshot becomes one `restore` will refuse. Discovering that at
    /// restore time is too late: the state is already gone. So it fails at
    /// checkpoint time, while there is still something to save.
    #[test]
    fn a_checkpoint_that_could_not_be_restored_fails_when_it_is_taken() {
        let mut node = Managed::new(Summing {
            output: "total".into(),
        });
        drive(&mut node, &[f64::MAX, f64::MAX]); // overflows to +inf
        assert!(node.state().0.is_infinite(), "state has gone non-finite");

        let err = node.checkpoint().expect_err("refused");
        assert!(
            err.to_string().contains("null"),
            "names what went wrong: {err}"
        );

        // A finite plugin is unaffected — the check costs a pass, not a case.
        let mut ok = Managed::new(Summing {
            output: "total".into(),
        });
        drive(&mut ok, &[1.5, 2.5]);
        assert!(ok.checkpoint().is_ok());
    }
}
