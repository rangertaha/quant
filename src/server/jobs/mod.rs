//! Jobs: built-in, typed background operations.
//!
//! A job is a long-running operation with a schema, not a script — backfill,
//! verify, backtest. Backfill's hard parts (HMAC signing, pagination cursors,
//! rate limits, retry with backoff) are exactly what a sandboxed script is bad
//! at, so they live here as first-class operations invoked over `POST /jobs`
//! and tracked by id.
//!
//! Three rules from docs/guide/extending.md shape the contract:
//!
//! 1. **Report progress.** Anything that can run for more than a few seconds
//!    drives `JobCtx::progress`, or the CLI looks hung.
//! 2. **PARTIAL, not SUCCEEDED, when incomplete.** A backfill that returns four
//!    years when asked for five must say so — silently returning less is how you
//!    backtest a range you do not have.
//! 3. **Register once; reachable everywhere.** A registered kind is available
//!    over HTTP and, by the CLI-parity invariant, on the command line — with no
//!    route to add per job.

mod backtest;
mod data;

pub use backtest::{BacktestJob, CompareJob, ParityJob, SweepJob};
pub use data::{build_job, BackfillJob, VerifyJob};

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{json, Value};

use crate::core::{Error, Result};

/// Where a job is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum JobState {
    Queued,
    Running,
    /// Finished, and the result is complete.
    Succeeded,
    /// Finished, but the result is knowingly incomplete — see rule 2. A caller
    /// that treats this as success backtests a range it does not have.
    Partial,
    Failed,
}

impl JobState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            JobState::Succeeded | JobState::Partial | JobState::Failed
        )
    }
}

/// A job's outcome: its result, and whether that result is complete.
pub struct JobOutcome {
    pub partial: bool,
    pub value: Value,
}

impl JobOutcome {
    /// A complete result.
    pub fn done(value: Value) -> Self {
        JobOutcome {
            partial: false,
            value,
        }
    }

    /// A knowingly-incomplete result. The caller MUST be told it is partial.
    pub fn partial(value: Value) -> Self {
        JobOutcome {
            partial: true,
            value,
        }
    }
}

/// The live record of one submitted job.
#[derive(Debug, Clone, Serialize)]
pub struct JobRecord {
    pub id: String,
    pub kind: String,
    pub state: JobState,
    /// Fraction complete, `[0, 1]`.
    pub progress: f64,
    /// Human-readable current step, for the progress line.
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl JobRecord {
    fn new(id: String, kind: String) -> Self {
        JobRecord {
            id,
            kind,
            state: JobState::Queued,
            progress: 0.0,
            message: "queued".into(),
            result: None,
            error: None,
        }
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({ "id": self.id }))
    }
}

/// The handle a running job uses to report progress.
///
/// Cheap to hold and thread-safe: a job that fans work across tasks can clone
/// it. Progress is advisory — dropping an update loses only a UI tick, never
/// correctness — so it takes an uncontended lock and never blocks the work.
#[derive(Clone)]
pub struct JobCtx {
    record: Arc<Mutex<JobRecord>>,
}

impl JobCtx {
    /// Report how far along the job is. `fraction` is clamped to `[0, 1]`.
    pub fn progress(&self, fraction: f64, message: impl Into<String>) {
        let mut r = self.record.lock().expect("uncontended");
        r.progress = fraction.clamp(0.0, 1.0);
        r.message = message.into();
    }
}

/// A built-in operation with a typed schema.
#[async_trait]
pub trait Job: Send + Sync {
    /// The type string a request names, e.g. `"backfill"`.
    fn kind(&self) -> &str;

    /// Run to completion, reporting progress. `params` is the request body — a
    /// job reads the fields it needs and validates them, so a bad request fails
    /// as `JOB.BAD_PARAMS` here rather than midway through.
    async fn run(&self, params: Value, ctx: JobCtx) -> Result<JobOutcome>;

    /// The parameters this job accepts, as a schema a UI can render a
    /// submission form from — the same `FieldSpec` shape the plugin descriptors
    /// use. Empty by default; each job declares its own. `GET /jobs/schema`
    /// serves these so a client builds a form for any job type from data alone,
    /// without hardcoding each one's fields.
    fn params(&self) -> Vec<crate::server::plugins::FieldSpec> {
        Vec::new()
    }
}

/// Build a `FieldSpec` for a job parameter. A small constructor so a job's
/// `params()` reads as a list of fields rather than struct-literal noise.
pub(crate) fn param(
    key: &'static str,
    kind: crate::server::plugins::FieldKind,
    required: bool,
    default: Option<Value>,
    help: &'static str,
) -> crate::server::plugins::FieldSpec {
    crate::server::plugins::FieldSpec {
        key,
        kind,
        required,
        default,
        help,
    }
}

/// The job type strings `build_job` knows, so `GET /jobs/schema` can enumerate
/// them without duplicating the match. A test asserts the two stay in step.
pub const JOB_KINDS: &[&str] = &[
    "backfill",
    "verify",
    "reconcile",
    "backtest",
    "sweep",
    "compare",
    "parity",
];

/// How many job records `Jobs` retains before evicting the oldest terminal ones.
/// A 24/7 `serve` with scheduled jobs would otherwise grow `records` — each
/// holding a full result Value (equity curves, fills) — for its whole process
/// lifetime. The cap is generous: a completed job stays fetchable long past any
/// realistic poll window, and only records well beyond it are reclaimed.
const MAX_JOB_RECORDS: usize = 1024;

/// The id→record map plus an insertion-order queue, so eviction is oldest-first.
#[derive(Default)]
struct Registry {
    by_id: BTreeMap<String, Arc<Mutex<JobRecord>>>,
    /// Submission order of the ids in `by_id`, front = oldest. Drives eviction.
    order: VecDeque<String>,
}

impl Registry {
    /// Reclaim the oldest *terminal* records once over the cap. A still-running
    /// or queued job is never evicted — its task holds the same `Arc` and a
    /// poller must still find it — so the cap is soft under a burst of many
    /// concurrently-running jobs, and hard once they finish.
    fn evict_over_cap(&mut self) {
        while self.by_id.len() > MAX_JOB_RECORDS {
            let by_id = &self.by_id;
            let victim = self
                .order
                .iter()
                .find(|id| {
                    by_id
                        .get(*id)
                        .is_some_and(|r| r.lock().expect("uncontended").state.is_terminal())
                })
                .cloned();
            match victim {
                Some(id) => {
                    self.by_id.remove(&id);
                    self.order.retain(|x| x != &id);
                }
                // Every remaining record is still active — stop rather than
                // strand a running job's record; the next submit retries.
                None => break,
            }
        }
    }
}

/// The registry of submitted jobs and their live state.
///
/// A job runs on its own task; this holds the shared record each task updates
/// and each `GET /jobs/:id` reads. Records are retained so a completed job's
/// result stays fetchable (the submitter may be a script that polls after the
/// fact), but bounded to [`MAX_JOB_RECORDS`]: the oldest terminal records evict
/// first, so a long-lived server does not grow this map without limit.
#[derive(Clone, Default)]
pub struct Jobs {
    records: Arc<Mutex<Registry>>,
}

/// Whether `e`'s message could carry raw backend detail (a filesystem path, an
/// S3/GCS bucket/key) that must not be persisted into a job record served back
/// over `GET /jobs/:id`. `Error::Io` is always a genuine `std::io::Error` (no
/// hand-authored construction exists anywhere in this crate — see
/// `core::Error`'s definition). `Error::Other` is used for BOTH that same class
/// of wrapped foreign error (an `object_store::Error` from a Catalog read/write)
/// AND ordinary hand-authored validation messages (`JOB.BAD_PARAMS: ...`), so it
/// is only flagged when the wrapped `anyhow::Error` actually downcasts to a
/// known backend error type — never by guessing from the code string alone,
/// which would blank out the common, safe validation-message case too.
fn leaks_backend_detail(e: &Error) -> bool {
    match e {
        Error::Io(_) => true,
        Error::Other(inner) => inner.is::<object_store::Error>() || inner.is::<std::io::Error>(),
        _ => false,
    }
}

impl Jobs {
    pub fn new() -> Self {
        Self::default()
    }

    /// Submit a job. Returns its id immediately; the work runs on a task.
    ///
    /// `id_seed` makes the id — the caller passes a unique token (a UUID in the
    /// server) rather than this module reaching for a clock or RNG, so the
    /// registry stays free of ambient nondeterminism and is trivially testable.
    pub fn submit(&self, job: Arc<dyn Job>, params: Value, id_seed: &str) -> String {
        let id = format!("job_{id_seed}");
        let record = Arc::new(Mutex::new(JobRecord::new(id.clone(), job.kind().into())));
        {
            let mut reg = self.records.lock().expect("uncontended");
            reg.by_id.insert(id.clone(), record.clone());
            reg.order.push_back(id.clone());
            reg.evict_over_cap();
        }

        let ctx = JobCtx {
            record: record.clone(),
        };
        tokio::spawn(async move {
            record.lock().expect("uncontended").state = JobState::Running;

            // A job runs on a spawned task, so a *panic* inside `run` (not just an
            // `Err`) would unwind the task and run neither arm below — stranding
            // the record in `Running` forever, which a poller waits on
            // indefinitely. Catch the panic and turn it into a terminal `Failed`.
            use futures_util::FutureExt;
            let outcome = std::panic::AssertUnwindSafe(job.run(params, ctx))
                .catch_unwind()
                .await;

            // Recover the guard even if the panic poisoned the record lock — the
            // whole point is to always reach a terminal state.
            let mut r = record.lock().unwrap_or_else(|p| p.into_inner());
            match outcome {
                Ok(Ok(outcome)) => {
                    r.state = if outcome.partial {
                        JobState::Partial
                    } else {
                        JobState::Succeeded
                    };
                    r.progress = 1.0;
                    r.message = "done".into();
                    r.result = Some(outcome.value);
                }
                Ok(Err(e)) => {
                    r.state = JobState::Failed;
                    let code = e.code();
                    tracing::error!(code = %code, error = %e, "job failed");
                    r.error = Some(if leaks_backend_detail(&e) {
                        // `GET /jobs/:id` is reachable by any caller holding the
                        // bearer token (no per-route privilege tiers). A raw
                        // io::Error or object_store::Error's Display can carry
                        // filesystem path or S3/GCS bucket/key detail — the same
                        // risk http.rs's `internal()` redacts for HTTP routes.
                        // Job code, unlike those routes, ALSO uses `Error::Other`
                        // pervasively for hand-authored, safe validation messages
                        // (`JOB.BAD_PARAMS: bad date '...'`) — redacting on the
                        // code string alone (as `internal()` does) would blank
                        // out that common, useful case, so this checks the
                        // WRAPPED error's actual type instead of guessing from
                        // the code.
                        format!("{code}: internal error — see server logs")
                    } else {
                        format!("{code}: {e}")
                    });
                }
                Err(panic) => {
                    let msg = panic
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "panicked".into());
                    r.state = JobState::Failed;
                    r.error = Some(format!("JOB.PANIC: {msg}"));
                }
            }
        });
        id
    }

    /// The current record for a job, or `None` if the id is unknown.
    pub fn get(&self, id: &str) -> Option<JobRecord> {
        self.records
            .lock()
            .expect("uncontended")
            .by_id
            .get(id)
            .map(|r| r.lock().expect("uncontended").clone())
    }

    /// Every job, newest ids last (ids sort lexically; callers that need
    /// recency should sort by their own submission order).
    pub fn list(&self) -> Vec<JobRecord> {
        self.records
            .lock()
            .expect("uncontended")
            .by_id
            .values()
            .map(|r| r.lock().expect("uncontended").clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Insert an id into a `Registry` in one call, as `submit` does, in `state`.
    fn seed(reg: &mut Registry, id: &str, state: JobState) {
        let rec = Arc::new(Mutex::new(JobRecord::new(id.into(), "counter".into())));
        rec.lock().unwrap().state = state;
        reg.by_id.insert(id.into(), rec);
        reg.order.push_back(id.into());
    }

    #[test]
    fn registry_evicts_the_oldest_terminal_record_over_cap() {
        let mut reg = Registry::default();
        for i in 0..MAX_JOB_RECORDS {
            seed(&mut reg, &format!("job_{i:05}"), JobState::Succeeded);
        }
        reg.evict_over_cap();
        assert_eq!(
            reg.by_id.len(),
            MAX_JOB_RECORDS,
            "exactly at cap, no eviction"
        );

        // One more over the cap reclaims the oldest and keeps the newest.
        seed(&mut reg, "job_newest", JobState::Succeeded);
        reg.evict_over_cap();
        assert_eq!(reg.by_id.len(), MAX_JOB_RECORDS);
        assert!(!reg.by_id.contains_key("job_00000"), "oldest evicted");
        assert!(reg.by_id.contains_key("job_newest"), "newest retained");
        // The order queue stays in sync with the map (no dangling id).
        assert_eq!(reg.order.len(), reg.by_id.len());
    }

    #[test]
    fn registry_never_evicts_an_active_record() {
        let mut reg = Registry::default();
        // The oldest is still running; everything after it is terminal.
        seed(&mut reg, "job_00000", JobState::Running);
        for i in 1..=MAX_JOB_RECORDS {
            seed(&mut reg, &format!("job_{i:05}"), JobState::Succeeded);
        }
        reg.evict_over_cap();
        assert_eq!(reg.by_id.len(), MAX_JOB_RECORDS);
        assert!(
            reg.by_id.contains_key("job_00000"),
            "running job is protected"
        );
        assert!(
            !reg.by_id.contains_key("job_00001"),
            "the oldest terminal record is evicted instead"
        );
    }

    /// A job that reports progress then returns a value.
    struct Counter {
        partial: bool,
    }

    #[async_trait]
    impl Job for Counter {
        fn kind(&self) -> &str {
            "counter"
        }
        async fn run(&self, params: Value, ctx: JobCtx) -> Result<JobOutcome> {
            let n = params["n"].as_i64().unwrap_or(0);
            ctx.progress(0.5, "halfway");
            let value = json!({ "counted": n });
            Ok(if self.partial {
                JobOutcome::partial(value)
            } else {
                JobOutcome::done(value)
            })
        }
    }

    struct Boom;
    #[async_trait]
    impl Job for Boom {
        fn kind(&self) -> &str {
            "boom"
        }
        async fn run(&self, _p: Value, _c: JobCtx) -> Result<JobOutcome> {
            Err(crate::core::Error::Other(anyhow::anyhow!(
                "JOB.BAD_PARAMS: nope"
            )))
        }
    }

    /// A job whose failure wraps a genuine `std::io::Error` — the shape a real
    /// Catalog/Storage read/write failure takes, which can carry a filesystem
    /// path in its Display string.
    struct IoBoom;
    #[async_trait]
    impl Job for IoBoom {
        fn kind(&self) -> &str {
            "io-boom"
        }
        async fn run(&self, _p: Value, _c: JobCtx) -> Result<JobOutcome> {
            let io_err = std::io::Error::other("/secret/data/2024.parquet: permission denied");
            Err(crate::core::Error::Other(io_err.into()))
        }
    }

    /// A job whose failure wraps a genuine `object_store::Error` — the shape a
    /// real cloud (S3/GCS) Catalog read/write failure takes, which can carry
    /// a bucket/key in its Display string.
    struct ObjectStoreBoom;
    #[async_trait]
    impl Job for ObjectStoreBoom {
        fn kind(&self) -> &str {
            "object-store-boom"
        }
        async fn run(&self, _p: Value, _c: JobCtx) -> Result<JobOutcome> {
            let os_err = object_store::Error::NotFound {
                path: "s3://my-secret-bucket/2024.parquet".into(),
                source: Box::new(std::io::Error::other("not found")),
            };
            Err(crate::core::Error::Other(os_err.into()))
        }
    }

    /// Poll until the job reaches a terminal state, or fail the test.
    async fn wait_terminal(jobs: &Jobs, id: &str) -> JobRecord {
        for _ in 0..200 {
            let rec = jobs.get(id).expect("job exists");
            if rec.state.is_terminal() {
                return rec;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("job {id} never reached a terminal state");
    }

    #[tokio::test]
    async fn a_job_runs_and_reports_its_result() {
        let jobs = Jobs::new();
        let id = jobs.submit(Arc::new(Counter { partial: false }), json!({ "n": 7 }), "a");

        let rec = wait_terminal(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Succeeded);
        assert_eq!(rec.progress, 1.0);
        assert_eq!(rec.result.unwrap()["counted"], 7);
    }

    /// An incomplete result surfaces as PARTIAL, never SUCCEEDED.
    #[tokio::test]
    async fn an_incomplete_result_is_partial() {
        let jobs = Jobs::new();
        let id = jobs.submit(Arc::new(Counter { partial: true }), json!({ "n": 1 }), "b");
        let rec = wait_terminal(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Partial, "must not read as SUCCEEDED");
    }

    /// A failing job records the error code, and does not panic the task.
    #[tokio::test]
    async fn a_failing_job_is_recorded_not_lost() {
        let jobs = Jobs::new();
        let id = jobs.submit(Arc::new(Boom), json!({}), "c");
        let rec = wait_terminal(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Failed);
        assert!(rec.error.unwrap().contains("JOB.BAD_PARAMS"));
    }

    /// Regression test: `GET /jobs/:id` is reachable by any caller holding the
    /// bearer token, so a job failure that wraps a genuine io/object-store
    /// error must not persist that error's raw Display string (which can carry
    /// a filesystem path or S3/GCS bucket/key) into the record. A hand-authored
    /// validation message (the common case — `JOB.BAD_PARAMS: ...`, covered by
    /// `a_failing_job_is_recorded_not_lost` above) must NOT be redacted, since
    /// it carries no backend detail and is the normal, useful error a caller
    /// needs to see.
    #[tokio::test]
    async fn a_backend_error_is_redacted_but_a_validation_message_is_not() {
        let jobs = Jobs::new();

        let id = jobs.submit(Arc::new(IoBoom), json!({}), "io");
        let rec = wait_terminal(&jobs, &id).await;
        let msg = rec.error.unwrap();
        assert!(
            !msg.contains("/secret/data"),
            "an io::Error's path must not reach the caller: {msg}"
        );
        assert!(
            msg.contains("INTERNAL.UNEXPECTED"),
            "code is preserved: {msg}"
        );

        let id = jobs.submit(Arc::new(ObjectStoreBoom), json!({}), "os");
        let rec = wait_terminal(&jobs, &id).await;
        let msg = rec.error.unwrap();
        assert!(
            !msg.contains("my-secret-bucket"),
            "an object_store::Error's bucket/key must not reach the caller: {msg}"
        );

        // The common case: a hand-authored validation message is unaffected.
        let id = jobs.submit(Arc::new(Boom), json!({}), "validation");
        let rec = wait_terminal(&jobs, &id).await;
        assert!(
            rec.error.unwrap().contains("JOB.BAD_PARAMS: nope"),
            "a safe, hand-authored message must not be redacted"
        );
    }

    /// A job that PANICS (not just returns Err) must still reach a terminal
    /// Failed state — otherwise the record is stranded in Running forever and any
    /// poller hangs.
    #[tokio::test]
    async fn a_panicking_job_fails_terminally_not_forever_running() {
        struct Panic;
        #[async_trait]
        impl Job for Panic {
            fn kind(&self) -> &str {
                "panic"
            }
            async fn run(&self, _p: Value, _c: JobCtx) -> Result<JobOutcome> {
                panic!("kaboom in a job");
            }
        }

        let jobs = Jobs::new();
        let id = jobs.submit(Arc::new(Panic), json!({}), "p");
        let rec = wait_terminal(&jobs, &id).await;
        assert_eq!(rec.state, JobState::Failed);
        assert!(
            rec.error.unwrap().contains("JOB.PANIC"),
            "the panic is recorded as a terminal failure"
        );
    }

    #[test]
    fn an_unknown_job_id_is_none() {
        let jobs = Jobs::new();
        assert!(jobs.get("job_missing").is_none());
    }

    #[tokio::test]
    async fn submitted_jobs_are_listed() {
        let jobs = Jobs::new();
        jobs.submit(Arc::new(Counter { partial: false }), json!({ "n": 1 }), "x");
        jobs.submit(Arc::new(Counter { partial: false }), json!({ "n": 2 }), "y");
        assert_eq!(jobs.list().len(), 2);
    }
}
