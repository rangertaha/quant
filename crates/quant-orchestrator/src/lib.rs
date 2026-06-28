//! # quant-orchestrator
//!
//! One entry point for **both** graph engines, and the place that runs **many
//! graphs at once**. The agent or CLI authors a single [`GraphSpec`]; the
//! orchestrator dispatches it by mode:
//!
//! - [`GraphBody::Batch`] → `quant-dag` (finite, run-to-completion),
//! - [`GraphBody::Streaming`] → `quant-stream` (long-lived operator graph).
//!
//! ## Concurrency
//! Multiple graphs run **concurrently** via [`Orchestrator::run_many`], bounded by
//! a [`tokio::sync::Semaphore`] so we don't overload the machine. This is safe
//! because the batch [`Executor`] runs through `&self` with `Send + Sync`
//! handlers; the streaming runtime is shared behind a `Mutex` (topology updates
//! serialize, which is what we want).
//!
//! Shared concerns (cron schedule, audit, the `DataStore`) live here. The two
//! engines keep their own node models — this is a thin façade, not a forced merge.

use std::sync::Arc;

use anyhow::Result;
use futures::future::join_all;
use quant_core::DataStore;
use quant_dag::{Executor, RunOutcome, TaskGraph};
use quant_stream::{diff, Topology, UpdateAction};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

/// Default number of graphs allowed to run at the same time.
pub const DEFAULT_MAX_CONCURRENT: usize = 8;

/// A submittable graph: metadata + the engine-specific body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphSpec {
    pub id: String,
    pub name: String,
    /// Optional cron expression; a scheduler fires this spec on the cadence.
    #[serde(default)]
    pub schedule: Option<String>,
    pub body: GraphBody,
}

/// Which engine runs the graph. `#[serde(tag = "mode")]` makes the config
/// self-describing: `{ "mode": "batch", ... }` or `{ "mode": "streaming", ... }`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum GraphBody {
    Batch(TaskGraph),
    Streaming(Topology),
}

/// The result of running a spec, tagged by which engine ran it.
#[derive(Debug)]
pub enum Outcome {
    Batch(RunOutcome),
    Streaming(Vec<UpdateAction>),
}

/// Holds the batch engine and routes specs to it, with bounded concurrency.
/// Streaming graphs are long-lived and run via the streaming runtime directly;
/// here a streaming spec returns a diff **plan** (what would be provisioned).
pub struct Orchestrator {
    batch: Arc<Executor>,
    limit: Arc<Semaphore>,
}

impl Orchestrator {
    /// Create an orchestrator with the default concurrency limit.
    pub fn new(batch: Executor) -> Self {
        Self::with_concurrency(batch, DEFAULT_MAX_CONCURRENT)
    }

    /// Alias for [`Orchestrator::new`] (batch engine only).
    pub fn batch_only(batch: Executor) -> Self {
        Self::new(batch)
    }

    /// Create an orchestrator that runs at most `max_concurrent` graphs at once.
    pub fn with_concurrency(batch: Executor, max_concurrent: usize) -> Self {
        Orchestrator {
            batch: Arc::new(batch),
            limit: Arc::new(Semaphore::new(max_concurrent.max(1))),
        }
    }

    /// Run (or apply) one spec on the appropriate engine. Takes a concurrency
    /// permit first, so concurrent callers respect the limit automatically.
    pub async fn run(
        &self,
        run_id: &str,
        spec: &GraphSpec,
        store: &dyn DataStore,
    ) -> Result<Outcome> {
        let _permit = self.limit.clone().acquire_owned().await?;
        match &spec.body {
            GraphBody::Batch(graph) => {
                tracing::info!(spec = %spec.id, run_id, "running batch graph");
                let outcome = self.batch.run(run_id, graph, store).await?;
                Ok(Outcome::Batch(outcome))
            }
            GraphBody::Streaming(topology) => {
                tracing::info!(spec = %spec.id, run_id, "planning streaming topology");
                // Plan: what operators this topology would provision (diff vs empty).
                let actions = diff(&Topology::default(), topology);
                Ok(Outcome::Streaming(actions))
            }
        }
    }

    /// Run **many** specs at the same time, bounded by the concurrency limit.
    /// Each spec's `id` is used as its run id. Results are returned in input order.
    pub async fn run_many(
        &self,
        specs: &[GraphSpec],
        store: &dyn DataStore,
    ) -> Vec<Result<Outcome>> {
        // These futures are polled concurrently; the per-run semaphore permit
        // caps how many actually execute at once.
        let futures = specs.iter().map(|spec| self.run(&spec.id, spec, store));
        join_all(futures).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quant_core::MemStore;
    use quant_dag::{TaskContext, TaskGraph, TaskHandler, TaskNode, TaskOutput};

    struct NoopHandler;
    #[async_trait::async_trait]
    impl TaskHandler for NoopHandler {
        async fn execute(&self, node: &TaskNode, _ctx: &TaskContext) -> Result<TaskOutput> {
            Ok(serde_json::json!({ "ran": node.id }))
        }
    }

    fn batch_spec(id: &str) -> GraphSpec {
        let mut graph = TaskGraph::new();
        graph.add(TaskNode::new("a", "noop", serde_json::Value::Null));
        GraphSpec {
            id: id.into(),
            name: "demo".into(),
            schedule: None,
            body: GraphBody::Batch(graph),
        }
    }

    fn orchestrator() -> Orchestrator {
        let mut exec = Executor::new();
        exec.register("noop", Box::new(NoopHandler));
        Orchestrator::new(exec)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dispatches_batch() {
        let store = MemStore::new();
        match orchestrator()
            .run("run-1", &batch_spec("g1"), &store)
            .await
            .unwrap()
        {
            Outcome::Batch(o) => assert_eq!(o.outputs.len(), 1),
            _ => panic!("expected batch outcome"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn runs_many_graphs_concurrently() {
        let store = MemStore::new();
        let specs = vec![batch_spec("g1"), batch_spec("g2"), batch_spec("g3")];
        let results = orchestrator().run_many(&specs, &store).await;
        assert_eq!(results.len(), 3);
        assert!(results.iter().all(|r| r.is_ok()));
    }
}
