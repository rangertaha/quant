//! The one behavioural interface — a [`Node`] reacts to Events and emits Events.
//!
//! A node declares the Types (measurements) it consumes and emits through its
//! [`Ports`]; the kernel uses those to type-check every edge before the graph
//! runs. This is the *function* archetype — a pure per-Event operator, enough to
//! prove the kernel. Long-lived *service* nodes (sources/sinks with a
//! `start/stop/health` lifecycle) layer a lifecycle on top in a later stage; they
//! still publish [`Ports`] and still emit Events, so the wiring is identical.

use crate::dataflow::event::Event;

/// The Types a node consumes and emits — the wiring contract the kernel
/// type-checks. Measurement names *are* the Types.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ports {
    /// Measurements this node accepts as input. Empty ⇒ a source (driven by an
    /// injected pulse, which it declares like any other input).
    pub inputs: Vec<String>,
    /// Measurements this node may emit.
    pub outputs: Vec<String>,
}

impl Ports {
    /// Ports from input/output measurement lists.
    pub fn new(inputs: &[&str], outputs: &[&str]) -> Self {
        Ports {
            inputs: inputs.iter().map(|s| s.to_string()).collect(),
            outputs: outputs.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// Whether this node accepts an Event of `measurement`.
    pub fn accepts(&self, measurement: &str) -> bool {
        self.inputs.iter().any(|m| m == measurement)
    }

    /// Whether this node may emit `measurement`.
    pub fn emits(&self, measurement: &str) -> bool {
        self.outputs.iter().any(|m| m == measurement)
    }
}

/// A node in the dataflow graph: it declares its [`Ports`] and reacts to one
/// input Event by pushing zero or more output Events into `out`.
///
/// `handle` must be a pure-ish function of the event plus the node's own state —
/// it cannot reach the network, a store, or another node except by emitting an
/// Event. That restriction is what keeps the graph a graph.
pub trait Node: Send {
    /// The Types this node consumes/emits — used to type-check every edge.
    fn ports(&self) -> Ports;

    /// React to one input Event, appending any output Events to `out`.
    fn handle(&mut self, ev: &Event, out: &mut Vec<Event>);

    /// What the kernel should do if this node fails.
    ///
    /// Defaults to [`Recovery::Remove`]: a node that has not thought about it
    /// is assumed to hold state whose loss would change its behaviour, so it is
    /// detached rather than silently restarted with a blank slate. A node that
    /// is a pure function of its input opts in with [`Recovery::STATELESS`].
    ///
    /// [`Recovery::Remove`]: crate::dataflow::supervision::Recovery::Remove
    /// [`Recovery::STATELESS`]: crate::dataflow::supervision::Recovery::STATELESS
    fn recovery(&self) -> crate::dataflow::supervision::Recovery {
        crate::dataflow::supervision::Recovery::default()
    }
}

/// A boxed node is a node — so factories can hand `Box<dyn Node>` straight to
/// the graph builder.
impl Node for Box<dyn Node> {
    fn ports(&self) -> Ports {
        (**self).ports()
    }
    fn handle(&mut self, ev: &Event, out: &mut Vec<Event>) {
        (**self).handle(ev, out)
    }
    fn recovery(&self) -> crate::dataflow::supervision::Recovery {
        (**self).recovery()
    }
}
