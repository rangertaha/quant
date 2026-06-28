//! # quant-stream — the streaming operator graph (with live hot-swap)
//!
//! A live pipeline is a graph of **long-lived operators** (each a `tokio` task)
//! wired by **channels**. The runtime builds the channels, spawns every operator,
//! and lets data flow edge-to-edge until the sources end (drop-based shutdown).
//!
//! ## Live updates (hot-swap)
//! Each operator also gets a **control channel**. [`RunningGraph::apply`] diffs a
//! new [`Topology`] against the running one and pushes control messages:
//! - **update-in-place** (params-only change) → [`OperatorControl::UpdateParams`],
//!   so the operator mutates its config **without losing state** (decision Q7);
//! - **remove** → [`OperatorControl::Shutdown`].
//!
//! Structural changes (add / rewire) that need new channels are reported but not
//! hot-applied (they need a restart) — an honest boundary of the in-place design.
//!
//! ## What this crate teaches (Rust)
//! - A concurrent dataflow graph with `tokio::sync::mpsc` + `spawn`.
//! - A **control plane** alongside the data plane (`tokio::select!`, biased).
//! - Drop-based termination + explicit shutdown signaling.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use quant_core::DataStore;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// A typed message flowing between operators (structured JSON payload).
#[derive(Debug, Clone)]
pub struct StreamMsg(pub serde_json::Value);

/// Out-of-band control sent to a running operator.
#[derive(Debug, Clone)]
pub enum OperatorControl {
    /// Update the operator's parameters in place (preserving its state).
    UpdateParams(serde_json::Value),
    /// Ask the operator to finish and exit.
    Shutdown,
}

/// Context handed to a running operator (e.g. for persistence).
#[derive(Clone)]
pub struct OperatorContext {
    pub store: Arc<dyn DataStore>,
}

/// A long-lived stream operator. One `tokio` task per operator.
#[async_trait]
pub trait Operator: Send {
    fn id(&self) -> &str;

    /// Apply a live parameter update. Return `true` if applied in place (state
    /// preserved), `false` if a structural replace would be required.
    fn update_params(&mut self, _params: &serde_json::Value) -> bool {
        false
    }

    /// Run until the input closes or a [`OperatorControl::Shutdown`] arrives.
    /// `input` is the merged upstream stream (empty for a source); `outputs` are
    /// the senders to every downstream operator; `control` is the control plane.
    async fn run(
        &mut self,
        ctx: OperatorContext,
        input: mpsc::Receiver<StreamMsg>,
        outputs: Vec<mpsc::Sender<StreamMsg>>,
        control: mpsc::Receiver<OperatorControl>,
    ) -> Result<()>;
}

/// Send `msg` to every downstream operator (ignoring any that have gone away).
pub async fn emit(outputs: &[mpsc::Sender<StreamMsg>], msg: StreamMsg) {
    for tx in outputs {
        let _ = tx.send(msg.clone()).await;
    }
}

/// Declarative description of one operator in a topology (the "config").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorSpec {
    pub id: String,
    pub kind: String,
    pub params: serde_json::Value,
    #[serde(default)]
    pub inputs: Vec<String>,
}

/// A whole streaming topology (the desired state).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Topology {
    pub operators: Vec<OperatorSpec>,
}

impl Topology {
    fn get(&self, id: &str) -> Option<&OperatorSpec> {
        self.operators.iter().find(|o| o.id == id)
    }
}

/// One change to converge the running graph to a new spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateAction {
    Add(String),
    Remove(String),
    UpdateInPlace(String),
    Replace(String),
}

/// Compute the minimal set of changes to go from `current` to `next`.
pub fn diff(current: &Topology, next: &Topology) -> Vec<UpdateAction> {
    let current_ids: BTreeSet<&str> = current.operators.iter().map(|o| o.id.as_str()).collect();
    let next_ids: BTreeSet<&str> = next.operators.iter().map(|o| o.id.as_str()).collect();

    let mut actions = Vec::new();
    for id in next_ids.difference(&current_ids) {
        actions.push(UpdateAction::Add((*id).to_string()));
    }
    for id in current_ids.difference(&next_ids) {
        actions.push(UpdateAction::Remove((*id).to_string()));
    }
    for id in current_ids.intersection(&next_ids) {
        let (a, b) = (current.get(id).unwrap(), next.get(id).unwrap());
        let structural = a.kind != b.kind || a.inputs != b.inputs;
        if structural {
            actions.push(UpdateAction::Replace((*id).to_string()));
        } else if a.params != b.params {
            actions.push(UpdateAction::UpdateInPlace((*id).to_string()));
        }
    }
    actions
}

/// A running graph: handles to each operator task + its control channel.
pub struct RunningGraph {
    controls: HashMap<String, mpsc::Sender<OperatorControl>>,
    handles: Vec<(String, JoinHandle<()>)>,
    topology: Topology,
}

impl RunningGraph {
    /// Hot-apply `next` to the running graph. In-place param updates and removes
    /// are applied live; structural add/rewire is reported but needs a restart.
    pub async fn apply(&mut self, next: Topology) -> Vec<UpdateAction> {
        let actions = diff(&self.topology, &next);
        for action in &actions {
            match action {
                UpdateAction::UpdateInPlace(id) => {
                    if let (Some(spec), Some(control)) = (next.get(id), self.controls.get(id)) {
                        let _ = control
                            .send(OperatorControl::UpdateParams(spec.params.clone()))
                            .await;
                        tracing::info!(operator = %id, "applied in-place param update");
                    }
                }
                UpdateAction::Remove(id) => {
                    if let Some(control) = self.controls.get(id) {
                        let _ = control.send(OperatorControl::Shutdown).await;
                        tracing::info!(operator = %id, "removed (shutdown)");
                    }
                }
                UpdateAction::Add(_) | UpdateAction::Replace(_) => {
                    tracing::warn!(
                        ?action,
                        "structural change needs a restart; not hot-applied"
                    );
                }
            }
        }
        self.topology = next;
        actions
    }

    /// Ask every operator to shut down.
    pub async fn shutdown(&self) {
        for control in self.controls.values() {
            let _ = control.send(OperatorControl::Shutdown).await;
        }
    }

    /// Wait for every operator task to finish.
    pub async fn join(self) {
        for (_id, handle) in self.handles {
            let _ = handle.await;
        }
    }
}

/// Builds and runs streaming graphs.
#[derive(Default)]
pub struct StreamRuntime;

impl StreamRuntime {
    /// Spawn a graph and return a handle for live updates. Wiring matches
    /// `topology`; each operator gets a data input, downstream outputs, and a
    /// control channel.
    pub fn start(
        topology: &Topology,
        operators: Vec<Box<dyn Operator>>,
        ctx: OperatorContext,
    ) -> Result<RunningGraph> {
        const CAP: usize = 256;

        let mut input_senders: HashMap<String, mpsc::Sender<StreamMsg>> = HashMap::new();
        let mut input_receivers: HashMap<String, mpsc::Receiver<StreamMsg>> = HashMap::new();
        for spec in &topology.operators {
            let (tx, rx) = mpsc::channel(CAP);
            input_senders.insert(spec.id.clone(), tx);
            input_receivers.insert(spec.id.clone(), rx);
        }

        let mut controls = HashMap::new();
        let mut handles = Vec::new();
        for mut op in operators {
            let id = op.id().to_string();
            let rx = input_receivers
                .remove(&id)
                .ok_or_else(|| anyhow!("operator '{id}' has no matching spec in the topology"))?;
            let outputs: Vec<mpsc::Sender<StreamMsg>> = topology
                .operators
                .iter()
                .filter(|consumer| consumer.inputs.iter().any(|i| i == &id))
                .filter_map(|consumer| input_senders.get(&consumer.id).cloned())
                .collect();

            let (ctrl_tx, ctrl_rx) = mpsc::channel(16);
            controls.insert(id.clone(), ctrl_tx);

            let ctx = ctx.clone();
            let task_id = id.clone();
            handles.push((
                id,
                tokio::spawn(async move {
                    if let Err(e) = op.run(ctx, rx, outputs, ctrl_rx).await {
                        tracing::error!(operator = %task_id, error = %e, "operator failed");
                    }
                }),
            ));
        }

        // Drop the senders we still hold so sources finishing closes channels.
        drop(input_senders);

        Ok(RunningGraph {
            controls,
            handles,
            topology: topology.clone(),
        })
    }

    /// Convenience: start a graph and wait for it to finish.
    pub async fn run(
        topology: &Topology,
        operators: Vec<Box<dyn Operator>>,
        ctx: OperatorContext,
    ) -> Result<()> {
        Self::start(topology, operators, ctx)?.join().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quant_core::MemStore;
    use serde_json::json;

    fn op(id: &str, kind: &str, inputs: &[&str]) -> OperatorSpec {
        OperatorSpec {
            id: id.into(),
            kind: kind.into(),
            params: serde_json::Value::Null,
            inputs: inputs.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn ctx() -> OperatorContext {
        OperatorContext {
            store: Arc::new(MemStore::new()),
        }
    }

    // --- source -> increment -> sink ---

    struct Source {
        id: String,
        count: i64,
    }
    #[async_trait]
    impl Operator for Source {
        fn id(&self) -> &str {
            &self.id
        }
        async fn run(
            &mut self,
            _ctx: OperatorContext,
            _input: mpsc::Receiver<StreamMsg>,
            outputs: Vec<mpsc::Sender<StreamMsg>>,
            _control: mpsc::Receiver<OperatorControl>,
        ) -> Result<()> {
            for n in 0..self.count {
                emit(&outputs, StreamMsg(json!({ "n": n }))).await;
            }
            Ok(())
        }
    }

    struct Increment {
        id: String,
    }
    #[async_trait]
    impl Operator for Increment {
        fn id(&self) -> &str {
            &self.id
        }
        async fn run(
            &mut self,
            _ctx: OperatorContext,
            mut input: mpsc::Receiver<StreamMsg>,
            outputs: Vec<mpsc::Sender<StreamMsg>>,
            _control: mpsc::Receiver<OperatorControl>,
        ) -> Result<()> {
            while let Some(msg) = input.recv().await {
                let n = msg.0["n"].as_i64().unwrap_or(0);
                emit(&outputs, StreamMsg(json!({ "n": n + 1 }))).await;
            }
            Ok(())
        }
    }

    struct Sink {
        id: String,
        collected: Arc<std::sync::Mutex<Vec<i64>>>,
    }
    #[async_trait]
    impl Operator for Sink {
        fn id(&self) -> &str {
            &self.id
        }
        async fn run(
            &mut self,
            _ctx: OperatorContext,
            mut input: mpsc::Receiver<StreamMsg>,
            _outputs: Vec<mpsc::Sender<StreamMsg>>,
            _control: mpsc::Receiver<OperatorControl>,
        ) -> Result<()> {
            while let Some(msg) = input.recv().await {
                self.collected
                    .lock()
                    .unwrap()
                    .push(msg.0["n"].as_i64().unwrap_or(0));
            }
            Ok(())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn data_flows_through_the_graph() {
        let topology = Topology {
            operators: vec![
                op("src", "source", &[]),
                op("inc", "increment", &["src"]),
                op("sink", "sink", &["inc"]),
            ],
        };
        let collected = Arc::new(std::sync::Mutex::new(Vec::new()));
        let operators: Vec<Box<dyn Operator>> = vec![
            Box::new(Source {
                id: "src".into(),
                count: 3,
            }),
            Box::new(Increment { id: "inc".into() }),
            Box::new(Sink {
                id: "sink".into(),
                collected: collected.clone(),
            }),
        ];
        StreamRuntime::run(&topology, operators, ctx())
            .await
            .unwrap();
        let mut out = collected.lock().unwrap().clone();
        out.sort_unstable();
        assert_eq!(out, vec![1, 2, 3]);
    }

    // --- a stateful operator with live, in-place param update ---

    struct Multiplier {
        id: String,
        factor: i64,
        seen: i64, // state that must survive an in-place update
    }
    #[async_trait]
    impl Operator for Multiplier {
        fn id(&self) -> &str {
            &self.id
        }
        fn update_params(&mut self, params: &serde_json::Value) -> bool {
            if let Some(f) = params.get("factor").and_then(|v| v.as_i64()) {
                self.factor = f;
                return true; // applied in place; `seen` is preserved
            }
            false
        }
        async fn run(
            &mut self,
            _ctx: OperatorContext,
            mut input: mpsc::Receiver<StreamMsg>,
            outputs: Vec<mpsc::Sender<StreamMsg>>,
            mut control: mpsc::Receiver<OperatorControl>,
        ) -> Result<()> {
            loop {
                tokio::select! {
                    // Control is biased first so an update applies before the
                    // next data item is processed.
                    biased;
                    ctrl = control.recv() => match ctrl {
                        Some(OperatorControl::UpdateParams(p)) => { self.update_params(&p); }
                        Some(OperatorControl::Shutdown) | None => break,
                    },
                    msg = input.recv() => match msg {
                        Some(m) => {
                            self.seen += 1;
                            let n = m.0["n"].as_i64().unwrap_or(0);
                            emit(&outputs, StreamMsg(json!({ "out": n * self.factor, "seen": self.seen }))).await;
                        }
                        None => break,
                    },
                }
            }
            Ok(())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn in_place_update_preserves_state() {
        // Drive a single Multiplier directly so the sequence is deterministic.
        let (in_tx, in_rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let (ctrl_tx, ctrl_rx) = mpsc::channel(8);
        let mut op = Multiplier {
            id: "mul".into(),
            factor: 1,
            seen: 0,
        };
        let handle = tokio::spawn(async move {
            op.run(ctx(), in_rx, vec![out_tx], ctrl_rx).await.unwrap();
        });

        // factor = 1
        in_tx.send(StreamMsg(json!({ "n": 5 }))).await.unwrap();
        let r1 = out_rx.recv().await.unwrap().0;
        assert_eq!(r1["out"], 5);
        assert_eq!(r1["seen"], 1);

        // Hot update: factor = 10 (state `seen` must persist).
        ctrl_tx
            .send(OperatorControl::UpdateParams(json!({ "factor": 10 })))
            .await
            .unwrap();
        in_tx.send(StreamMsg(json!({ "n": 5 }))).await.unwrap();
        let r2 = out_rx.recv().await.unwrap().0;
        assert_eq!(r2["out"], 50); // new factor applied
        assert_eq!(r2["seen"], 2); // state preserved across the update

        ctrl_tx.send(OperatorControl::Shutdown).await.unwrap();
        handle.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn apply_computes_actions() {
        let current = Topology {
            operators: vec![op("a", "sma", &[])],
        };
        let mut next = current.clone();
        next.operators[0].params = json!({ "n": 20 });
        assert_eq!(
            diff(&current, &next),
            vec![UpdateAction::UpdateInPlace("a".into())]
        );
    }
}
