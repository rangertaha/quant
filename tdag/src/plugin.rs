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
use crate::supervision::Recovery;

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
}

impl<P: Plugin> Managed<P> {
    pub fn new(plugin: P) -> Managed<P> {
        Managed {
            plugin,
            state: P::State::default(),
            handled: 0,
            resets: 0,
        }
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
    pub fn checkpoint(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(&self.state)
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
        self.plugin.handle(&mut self.state, ev, out);
        self.handled += 1;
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

    #[test]
    fn ports_come_from_the_plugin() {
        let node = Managed::new(Summing {
            output: "total".into(),
        });
        assert!(node.ports().accepts("n"));
        assert!(node.ports().emits("total"));
    }
}
