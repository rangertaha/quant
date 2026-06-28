//! # quant-dag — the batch orchestrator (Terraform-style)
//!
//! A **deterministic** task-execution engine for finite, run-to-completion work
//! (backfills, backtests, setup, reports). It orchestrates MCP/API work the way
//! Terraform orchestrates infrastructure:
//!
//! - **providers** = MCP servers (typed structured I/O),
//! - **config** = a [`TaskGraph`] (authored by the LLM or by hand — like HCL),
//! - [`Executor::plan`] = a deterministic, side-effect-free **preview**,
//! - [`Executor::run`] = **apply**: execute the graph via registered handlers,
//! - **state** = SurrealDB (node outputs persisted via a [`RunRecorder`]).
//!
//! It **never calls the LLM** — the LLM only *composes* graphs. Streaming/live
//! work lives in the separate `quant-stream` runtime.
//!
//! ## Decisions baked in
//! - **Durability:** outputs are recorded for audit; there is **no auto-resume**
//!   (re-runs start fresh). Handlers therefore need not be idempotent.
//! - **Failure:** per-graph default [`FailurePolicy::FailFast`]; a node may
//!   override it (e.g. [`FailurePolicy::Continue`] to isolate its subtree).
//! - **Plugins & storage:** handlers run **in-process** and receive a
//!   `&dyn DataStore` via [`TaskContext`], so they can persist to the central DB.
//!
//! ## What this crate teaches (Rust)
//! - A real graph algorithm: **topological sort** (Kahn's) with cycle detection.
//! - `BTreeSet` for **deterministic** traversal order.
//! - Trait-object registries and dependency injection (`&dyn DataStore`).

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use quant_core::DataStore;
use serde::{Deserialize, Serialize};

/// Stable identifier of a task within a graph.
pub type TaskId = String;

/// Structured result of a task; passed to dependents and persisted for audit.
pub type TaskOutput = serde_json::Value;

/// What to do when a node's handler errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FailurePolicy {
    /// Abort the whole run immediately (default — safest for trading graphs).
    #[default]
    FailFast,
    /// Fail only this node and its downstream dependents; keep independent
    /// branches running.
    Continue,
}

/// Per-node retry configuration. (Backoff is honored once the async timer is
/// wired in a later milestone; for now `max_attempts` re-runs immediately.)
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub backoff_ms: u64,
}

/// One node in the graph: a unit of work plus its dependencies and policies.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskNode {
    pub id: TaskId,
    /// Handler key, e.g. `"backfill"`, `"backtest"`, `"report"`.
    pub kind: String,
    /// Structured parameters for the handler.
    pub params: serde_json::Value,
    /// Ids of tasks that must complete before this one runs.
    #[serde(default)]
    pub deps: Vec<TaskId>,
    /// Optional override of the graph-level failure policy.
    #[serde(default)]
    pub on_failure: Option<FailurePolicy>,
    /// Optional retry policy for this node.
    #[serde(default)]
    pub retry: Option<RetryPolicy>,
}

impl TaskNode {
    /// A node with no dependencies or overrides.
    pub fn new(id: impl Into<TaskId>, kind: impl Into<String>, params: serde_json::Value) -> Self {
        TaskNode {
            id: id.into(),
            kind: kind.into(),
            params,
            deps: Vec::new(),
            on_failure: None,
            retry: None,
        }
    }

    /// Builder-style dependency setter.
    pub fn with_deps(mut self, deps: &[&str]) -> Self {
        self.deps = deps.iter().map(|s| s.to_string()).collect();
        self
    }
}

/// An in-memory task graph plus its default failure policy.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskGraph {
    pub nodes: Vec<TaskNode>,
    #[serde(default)]
    pub on_failure: FailurePolicy,
    /// Optional cron expression. When set, a scheduler triggers [`Executor::run`]
    /// on this cadence (e.g. `"0 */5 * * * *"` = every 5 minutes). Parsing and
    /// firing are done by the runtime/CLI via the `cron` crate; the engine itself
    /// stays time-agnostic so it remains deterministic and testable.
    #[serde(default)]
    pub schedule: Option<String>,
}

impl TaskGraph {
    pub fn new() -> Self {
        TaskGraph::default()
    }

    pub fn add(&mut self, node: TaskNode) -> &mut Self {
        self.nodes.push(node);
        self
    }

    /// Task ids in a valid execution order (dependencies first).
    ///
    /// Kahn's algorithm with a `BTreeSet` ready-set for stable output. Errors on
    /// a duplicate id, a missing dependency, or a cycle.
    pub fn topo_order(&self) -> Result<Vec<TaskId>> {
        let ids: BTreeSet<&str> = self.nodes.iter().map(|n| n.id.as_str()).collect();
        if ids.len() != self.nodes.len() {
            return Err(anyhow!("duplicate task id in graph"));
        }

        let mut indegree: HashMap<&str, usize> =
            self.nodes.iter().map(|n| (n.id.as_str(), 0usize)).collect();
        let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();

        for node in &self.nodes {
            for dep in &node.deps {
                if !ids.contains(dep.as_str()) {
                    return Err(anyhow!(
                        "task '{}' depends on unknown task '{}'",
                        node.id,
                        dep
                    ));
                }
                dependents
                    .entry(dep.as_str())
                    .or_default()
                    .push(node.id.as_str());
                *indegree.get_mut(node.id.as_str()).unwrap() += 1;
            }
        }

        let mut ready: BTreeSet<&str> = indegree
            .iter()
            .filter(|(_, &d)| d == 0)
            .map(|(&id, _)| id)
            .collect();

        let mut order = Vec::with_capacity(self.nodes.len());
        while let Some(&id) = ready.iter().next() {
            ready.remove(id);
            order.push(id.to_string());
            if let Some(children) = dependents.get(id) {
                for &child in children {
                    let d = indegree.get_mut(child).unwrap();
                    *d -= 1;
                    if *d == 0 {
                        ready.insert(child);
                    }
                }
            }
        }

        if order.len() != self.nodes.len() {
            return Err(anyhow!("cycle detected in task graph"));
        }
        Ok(order)
    }
}

/// What each node runs. Implementations live in higher crates, keeping this
/// engine reusable and free of venue/DB specifics.
#[async_trait]
pub trait TaskHandler: Send + Sync {
    async fn execute(&self, node: &TaskNode, ctx: &TaskContext) -> Result<TaskOutput>;
}

/// Read-only view a handler gets: completed dependency outputs and a handle to
/// the **central** store (in-process plugins persist through this).
pub struct TaskContext<'a> {
    pub outputs: &'a HashMap<TaskId, TaskOutput>,
    pub store: &'a dyn DataStore,
}

/// Status of a node within a run, reported to the [`RunRecorder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Done,
    Failed,
    Skipped,
}

/// Persistence hook for audit. `quant-store` implements this over SurrealDB so a
/// run leaves a full trail; the engine itself stays storage-agnostic.
#[async_trait]
pub trait RunRecorder: Send + Sync {
    async fn record(
        &self,
        run_id: &str,
        node: &TaskNode,
        status: TaskStatus,
        output: Option<&TaskOutput>,
        error: Option<&str>,
    );
}

/// A deterministic preview of what a run will do (Terraform `plan`).
#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub steps: Vec<PlanStep>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanStep {
    pub id: TaskId,
    pub kind: String,
    pub deps: Vec<TaskId>,
}

/// Result of a run: every successful node's output, plus any failures.
#[derive(Debug, Default)]
pub struct RunOutcome {
    pub outputs: HashMap<TaskId, TaskOutput>,
    pub failed: Vec<TaskId>,
    pub skipped: Vec<TaskId>,
}

/// Runs task graphs. Holds the handler registry and an optional audit recorder.
#[derive(Default)]
pub struct Executor {
    handlers: HashMap<String, Box<dyn TaskHandler>>,
    recorder: Option<Box<dyn RunRecorder>>,
}

impl Executor {
    pub fn new() -> Self {
        Executor::default()
    }

    /// Register a handler for a task `kind` (the extension point).
    pub fn register(&mut self, kind: &str, handler: Box<dyn TaskHandler>) -> &mut Self {
        self.handlers.insert(kind.to_string(), handler);
        self
    }

    /// Attach an audit recorder.
    pub fn with_recorder(mut self, recorder: Box<dyn RunRecorder>) -> Self {
        self.recorder = Some(recorder);
        self
    }

    /// Build a deterministic plan: validate every node has a handler, then return
    /// the topo-ordered steps. No side effects (Terraform `plan`).
    pub fn plan(&self, graph: &TaskGraph) -> Result<Plan> {
        let order = graph.topo_order()?;
        let by_id: HashMap<&str, &TaskNode> =
            graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();

        let mut steps = Vec::with_capacity(order.len());
        for id in &order {
            let node = by_id[id.as_str()];
            if !self.handlers.contains_key(&node.kind) {
                return Err(anyhow!(
                    "no handler registered for task kind '{}' (task '{}')",
                    node.kind,
                    node.id
                ));
            }
            steps.push(PlanStep {
                id: node.id.clone(),
                kind: node.kind.clone(),
                deps: node.deps.clone(),
            });
        }
        Ok(Plan { steps })
    }

    /// Execute the graph in dependency order (Terraform `apply`).
    ///
    /// Sequential for now (deterministic and simple); a later milestone runs
    /// independent branches concurrently behind a cap. Honors the failure policy
    /// and records every node's outcome.
    pub async fn run(
        &self,
        run_id: &str,
        graph: &TaskGraph,
        store: &dyn DataStore,
    ) -> Result<RunOutcome> {
        let order = graph.topo_order()?;
        let by_id: HashMap<&str, &TaskNode> =
            graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();

        let mut outcome = RunOutcome::default();
        // Nodes whose subtree must be skipped (a dependency failed under Continue).
        let mut poisoned: HashSet<&str> = HashSet::new();

        for id in &order {
            let node = by_id[id.as_str()];

            // Skip if any dependency failed/was skipped (propagate downstream).
            if node.deps.iter().any(|d| poisoned.contains(d.as_str())) {
                poisoned.insert(node.id.as_str());
                outcome.skipped.push(node.id.clone());
                self.record(run_id, node, TaskStatus::Skipped, None, None)
                    .await;
                continue;
            }

            match self.run_node(node, &outcome.outputs, store).await {
                Ok(output) => {
                    self.record(run_id, node, TaskStatus::Done, Some(&output), None)
                        .await;
                    outcome.outputs.insert(node.id.clone(), output);
                }
                Err(err) => {
                    let msg = err.to_string();
                    self.record(run_id, node, TaskStatus::Failed, None, Some(&msg))
                        .await;
                    outcome.failed.push(node.id.clone());

                    let policy = node.on_failure.unwrap_or(graph.on_failure);
                    match policy {
                        FailurePolicy::FailFast => {
                            return Err(anyhow!("task '{}' failed: {}", node.id, msg));
                        }
                        FailurePolicy::Continue => {
                            poisoned.insert(node.id.as_str());
                        }
                    }
                }
            }
        }
        Ok(outcome)
    }

    /// Run a single node, applying its retry policy.
    async fn run_node(
        &self,
        node: &TaskNode,
        outputs: &HashMap<TaskId, TaskOutput>,
        store: &dyn DataStore,
    ) -> Result<TaskOutput> {
        let handler = self
            .handlers
            .get(&node.kind)
            .ok_or_else(|| anyhow!("no handler registered for task kind '{}'", node.kind))?;

        let attempts = node.retry.map(|r| r.max_attempts.max(1)).unwrap_or(1);
        let ctx = TaskContext { outputs, store };

        let mut last_err = None;
        for attempt in 1..=attempts {
            match handler.execute(node, &ctx).await {
                Ok(output) => return Ok(output),
                Err(err) => {
                    tracing::warn!(task = %node.id, attempt, error = %err, "task attempt failed");
                    last_err = Some(err);
                    // Backoff sleep is added with the async timer in a later milestone.
                }
            }
        }
        Err(last_err.unwrap())
    }

    async fn record(
        &self,
        run_id: &str,
        node: &TaskNode,
        status: TaskStatus,
        output: Option<&TaskOutput>,
        error: Option<&str>,
    ) {
        if let Some(recorder) = &self.recorder {
            recorder.record(run_id, node, status, output, error).await;
        }
        tracing::info!(task = %node.id, kind = %node.kind, ?status, "task recorded");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quant_core::MemStore;

    fn node(id: &str, deps: &[&str]) -> TaskNode {
        TaskNode::new(id, "noop", serde_json::Value::Null).with_deps(deps)
    }

    #[test]
    fn topo_order_is_deterministic_and_valid() {
        let mut g = TaskGraph::new();
        g.add(node("c", &["a", "b"]))
            .add(node("b", &["a"]))
            .add(node("a", &[]));
        assert_eq!(g.topo_order().unwrap(), vec!["a", "b", "c"]);
    }

    #[test]
    fn detects_cycles() {
        let mut g = TaskGraph::new();
        g.add(node("a", &["b"])).add(node("b", &["a"]));
        assert!(g.topo_order().is_err());
    }

    #[test]
    fn detects_missing_dependency() {
        let mut g = TaskGraph::new();
        g.add(node("a", &["ghost"]));
        assert!(g.topo_order().is_err());
    }

    struct NoopHandler;
    #[async_trait]
    impl TaskHandler for NoopHandler {
        async fn execute(&self, node: &TaskNode, ctx: &TaskContext) -> Result<TaskOutput> {
            // Prove in-process handlers can use the injected store.
            ctx.store
                .put("task_log", &node.id, &serde_json::json!({"ran": node.id}))
                .await?;
            Ok(serde_json::json!({ "ran": node.id }))
        }
    }

    struct FailHandler;
    #[async_trait]
    impl TaskHandler for FailHandler {
        async fn execute(&self, _node: &TaskNode, _ctx: &TaskContext) -> Result<TaskOutput> {
            Err(anyhow!("boom"))
        }
    }

    fn executor() -> Executor {
        let mut exec = Executor::new();
        exec.register("noop", Box::new(NoopHandler));
        exec.register("fail", Box::new(FailHandler));
        exec
    }

    #[tokio::test(flavor = "current_thread")]
    async fn plan_validates_and_previews() {
        let mut g = TaskGraph::new();
        g.add(node("a", &[])).add(node("b", &["a"]));
        let plan = executor().plan(&g).unwrap();
        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.steps[0].id, "a");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn runs_in_order_with_store() {
        let mut g = TaskGraph::new();
        g.add(node("a", &[])).add(node("b", &["a"]));
        let store = MemStore::new();
        let outcome = executor().run("run-1", &g, &store).await.unwrap();
        assert_eq!(outcome.outputs.len(), 2);
        assert!(store.get("task_log", "a").await.unwrap().is_some());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn fail_fast_aborts() {
        let mut g = TaskGraph::new();
        g.add(TaskNode::new("a", "fail", serde_json::Value::Null));
        let store = MemStore::new();
        assert!(executor().run("run-2", &g, &store).await.is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn continue_isolates_downstream() {
        let mut g = TaskGraph::new();
        g.on_failure = FailurePolicy::Continue;
        g.add(TaskNode::new("a", "fail", serde_json::Value::Null))
            .add(node("b", &["a"])) // depends on the failing node -> skipped
            .add(node("c", &[])); // independent -> runs
        let store = MemStore::new();
        let outcome = executor().run("run-3", &g, &store).await.unwrap();
        assert!(outcome.failed.contains(&"a".to_string()));
        assert!(outcome.skipped.contains(&"b".to_string()));
        assert!(outcome.outputs.contains_key("c"));
    }
}
