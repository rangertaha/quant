//! # quant-api
//!
//! A small HTTP API so a future **web app or desktop app** can drive the system
//! and **watch graphs run in real time**. Built on `axum`.
//!
//! All endpoints are served under the `/api` prefix (e.g. `/api/health`).
//!
//! ## Real-time monitoring
//! `GET /api/events` is a **Server-Sent Events (SSE)** stream: clients connect once
//! and receive a live feed of [`GraphEvent`]s (a task started/finished, a run
//! completed, a topology changed). Internally an [`EventBus`] (a `tokio` broadcast
//! channel) fans events out to every connected UI.
//!
//! The bridge from the engines is [`ApiRecorder`], which implements the DAG
//! engine's `RunRecorder` hook: the same hook that persists audit records also
//! publishes them to the live stream — one source of truth, two destinations.
//!
//! Status: **wired end-to-end (with stub handlers).** `POST /api/graphs` runs the
//! spec on a shared [`Orchestrator`] whose batch [`Executor`] carries an
//! [`ApiRecorder`] bound to the same [`EventBus`] as `/api/events` — so a real
//! run streams its per-task progress live. The built-in handlers are demo stubs
//! (`noop`, `delay`); ingest/backtest handlers replace them at M1+.
//!
//! ## What this crate teaches (Rust)
//! - `axum` routes, JSON responses, and an **SSE** streaming endpoint.
//! - A `tokio::sync::broadcast` channel as a fan-out **event bus**.
//! - Turning a channel receiver into an async `Stream` with `tokio-stream`.
//! - A composition root: building the orchestrator + recorder + store + bus and
//!   sharing them as `axum` state.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::{
    extract::State,
    response::sse::{Event, KeepAlive, Sse},
    routing::{get, post},
    Json, Router,
};
use futures::Stream;
use quant_core::{DataStore, MemStore};
use quant_dag::{
    Executor, RunRecorder, TaskContext, TaskHandler, TaskNode, TaskOutput, TaskStatus,
};
use quant_orchestrator::{GraphSpec, Orchestrator};
use quant_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio_stream::{wrappers::BroadcastStream, StreamExt};

/// One update about a running graph, pushed to monitoring UIs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GraphEvent {
    pub run_id: String,
    /// `"submitted"`, `"task"`, `"run_finished"`, `"topology"`, ...
    pub kind: String,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    /// Structured payload (e.g. a finished run's task outputs / backtest report).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Fan-out bus: producers publish, every connected SSE client receives.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<GraphEvent>,
}

impl Default for EventBus {
    fn default() -> Self {
        let (tx, _rx) = broadcast::channel(256);
        EventBus { tx }
    }
}

impl EventBus {
    pub fn new() -> Self {
        EventBus::default()
    }

    /// Publish an event to all subscribers (no-op if there are none).
    pub fn publish(&self, event: GraphEvent) {
        let _ = self.tx.send(event);
    }

    /// Subscribe a new listener (used per SSE connection).
    pub fn subscribe(&self) -> broadcast::Receiver<GraphEvent> {
        self.tx.subscribe()
    }
}

/// Shared state handed to handlers: the event bus, the orchestrator that runs
/// graphs, and the central store.
#[derive(Clone)]
pub struct AppState {
    pub bus: EventBus,
    pub orchestrator: Arc<Orchestrator>,
    pub store: Arc<dyn DataStore>,
}

/// Build production server state from a real [`Store`]: registers the real
/// `backfill`/`backtest` handlers (from `quant-handlers`) plus an [`ApiRecorder`]
/// bound to the event bus, and uses the same store as the `DataStore`.
pub fn build_state(store: Arc<Store>) -> AppState {
    let bus = EventBus::new();

    let mut executor = Executor::new();
    quant_handlers::register_builtins(&mut executor, store.clone());
    let executor = executor.with_recorder(Box::new(ApiRecorder::new(bus.clone())));

    // `Arc<Store>` coerces to `Arc<dyn DataStore>` for the generic store handle.
    let store_dyn: Arc<dyn DataStore> = store;
    AppState {
        bus,
        orchestrator: Arc::new(Orchestrator::batch_only(executor)),
        store: store_dyn,
    }
}

/// Build lightweight in-memory state with demo handlers (`noop`, `delay`). Used
/// by tests and for a quick `serve` without a database.
pub fn default_state() -> AppState {
    let bus = EventBus::new();

    let mut executor = Executor::new();
    executor.register("noop", Box::new(NoopHandler));
    executor.register("delay", Box::new(DelayHandler));
    // The recorder publishes every task status to the same bus /api/events reads.
    let executor = executor.with_recorder(Box::new(ApiRecorder::new(bus.clone())));

    AppState {
        bus,
        orchestrator: Arc::new(Orchestrator::batch_only(executor)),
        store: Arc::new(MemStore::new()),
    }
}

/// Path prefix every endpoint lives under.
pub const API_PREFIX: &str = "/api";

/// Build the API router with shared state. All routes are nested under `/api`
/// (e.g. `/api/health`, `/api/events`).
pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/health", get(health))
        .route("/version", get(version))
        .route("/strategies", get(strategies))
        .route("/indicators", get(indicators))
        .route("/graphs", post(submit_graph))
        .route("/events", get(events))
        .with_state(state);
    Router::new().nest(API_PREFIX, api)
}

/// Start the API server with the default wired state, blocking until shutdown.
pub async fn serve(host: &str, port: u16) -> anyhow::Result<()> {
    serve_with_state(host, port, default_state()).await
}

/// Start the API server with caller-provided state (so the orchestrator can
/// share the same [`EventBus`]). Shuts down gracefully on Ctrl-C.
pub async fn serve_with_state(host: &str, port: u16, state: AppState) -> anyhow::Result<()> {
    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(%addr, "quant API listening (endpoints under /api, SSE at /api/events)");
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    tracing::info!("quant API shut down");
    Ok(())
}

/// Resolve when the process is asked to stop (Ctrl-C). Best practice for servers:
/// finish in-flight requests instead of dropping connections on exit.
async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("shutdown signal received");
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn version() -> Json<Value> {
    Json(json!({ "version": env!("CARGO_PKG_VERSION") }))
}

async fn strategies() -> Json<Value> {
    let registry = quant_strategy::StrategyRegistry::with_builtins();
    let mut names = registry.available();
    names.sort_unstable();
    Json(json!({ "strategies": names }))
}

async fn indicators() -> Json<Value> {
    let registry = quant_ta::IndicatorRegistry::with_builtins();
    let mut names = registry.available();
    names.sort_unstable();
    Json(json!({ "indicators": names }))
}

/// Accept a graph spec, then **run it** on the shared orchestrator in the
/// background. The HTTP call returns immediately; the client watches progress on
/// `/api/events` (per-task events come from the orchestrator's [`ApiRecorder`]).
async fn submit_graph(State(state): State<AppState>, Json(value): Json<Value>) -> Json<Value> {
    let spec: GraphSpec = match serde_json::from_value(value) {
        Ok(spec) => spec,
        Err(e) => {
            return Json(json!({ "accepted": false, "error": format!("invalid GraphSpec: {e}") }));
        }
    };
    let id = spec.id.clone();

    state.bus.publish(GraphEvent {
        run_id: id.clone(),
        kind: "submitted".into(),
        task_id: None,
        status: Some("accepted".into()),
        message: None,
        data: None,
    });

    // Run in the background so the response returns now and progress streams live.
    let orchestrator = state.orchestrator.clone();
    let store = state.store.clone();
    let bus = state.bus.clone();
    let run_id = id.clone();
    tokio::spawn(async move {
        let (status, message, data) = match orchestrator.run(&run_id, &spec, store.as_ref()).await {
            // Surface each task's output (e.g. the backtest report) to the UI.
            Ok(quant_orchestrator::Outcome::Batch(outcome)) => (
                "finished".to_string(),
                None,
                serde_json::to_value(&outcome.outputs).ok(),
            ),
            Ok(quant_orchestrator::Outcome::Streaming(_)) => ("applied".to_string(), None, None),
            Err(e) => ("failed".to_string(), Some(e.to_string()), None),
        };
        bus.publish(GraphEvent {
            run_id,
            kind: "run_finished".into(),
            task_id: None,
            status: Some(status),
            message,
            data,
        });
    });

    Json(json!({ "accepted": true, "id": id }))
}

/// Server-Sent Events stream of live graph updates for a monitoring UI.
async fn events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = BroadcastStream::new(state.bus.subscribe()).filter_map(|msg| match msg {
        // Serialize each event as JSON in an SSE frame.
        Ok(event) => Some(Ok(Event::default()
            .json_data(&event)
            .unwrap_or_else(|_| Event::default().data("{\"error\":\"serialize\"}")))),
        // Receiver lagged (slow client) — skip dropped events rather than fail.
        Err(_lagged) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

/// Bridges the DAG engine's audit hook into the live event stream: every task
/// status the engine records is also published to monitoring UIs.
pub struct ApiRecorder {
    bus: EventBus,
}

impl ApiRecorder {
    pub fn new(bus: EventBus) -> Self {
        ApiRecorder { bus }
    }
}

#[async_trait]
impl RunRecorder for ApiRecorder {
    async fn record(
        &self,
        run_id: &str,
        node: &TaskNode,
        status: TaskStatus,
        _output: Option<&TaskOutput>,
        error: Option<&str>,
    ) {
        self.bus.publish(GraphEvent {
            run_id: run_id.to_string(),
            kind: "task".into(),
            task_id: Some(node.id.clone()),
            status: Some(format!("{status:?}").to_lowercase()),
            message: error.map(str::to_string),
            data: None,
        });
    }
}

/// Demo task handler: returns immediately. Stand-in until real handlers (ingest,
/// backtest, ...) are registered at M1+.
struct NoopHandler;

#[async_trait]
impl TaskHandler for NoopHandler {
    async fn execute(&self, node: &TaskNode, _ctx: &TaskContext) -> anyhow::Result<TaskOutput> {
        Ok(json!({ "ran": node.id }))
    }
}

/// Demo task handler: waits `params.ms` milliseconds then completes. Useful for
/// *seeing* events stream out over time on `/api/events`.
struct DelayHandler;

#[async_trait]
impl TaskHandler for DelayHandler {
    async fn execute(&self, node: &TaskNode, _ctx: &TaskContext) -> anyhow::Result<TaskOutput> {
        let ms = node.params.get("ms").and_then(Value::as_u64).unwrap_or(100);
        tokio::time::sleep(Duration::from_millis(ms)).await;
        Ok(json!({ "slept_ms": ms }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quant_dag::{TaskGraph, TaskNode};
    use quant_orchestrator::GraphBody;

    #[test]
    fn router_builds() {
        let _ = router(default_state());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn orchestrator_run_streams_task_events() {
        let state = default_state();
        let mut rx = state.bus.subscribe();

        let mut graph = TaskGraph::new();
        graph.add(TaskNode::new("a", "noop", Value::Null));
        let spec = GraphSpec {
            id: "g1".into(),
            name: "demo".into(),
            schedule: None,
            body: GraphBody::Batch(graph),
        };

        state
            .orchestrator
            .run("g1", &spec, state.store.as_ref())
            .await
            .unwrap();

        // The recorder should have published a task event for node "a".
        let mut saw_task = false;
        while let Ok(ev) = rx.try_recv() {
            if ev.kind == "task" && ev.task_id.as_deref() == Some("a") {
                saw_task = true;
            }
        }
        assert!(saw_task, "expected a streamed task event for node 'a'");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recorder_publishes_to_bus() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let recorder = ApiRecorder::new(bus.clone());

        let node = TaskNode::new("a", "noop", serde_json::Value::Null);
        recorder
            .record("run-1", &node, TaskStatus::Done, None, None)
            .await;

        let event = rx.try_recv().expect("event published");
        assert_eq!(event.run_id, "run-1");
        assert_eq!(event.task_id.as_deref(), Some("a"));
        assert_eq!(event.status.as_deref(), Some("done"));
    }
}
