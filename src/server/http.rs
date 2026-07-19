//! The axum control plane.
//!
//! Reads are REST; **every mutation goes through `/commands`**. Managing
//! credentials makes this a credential endpoint, so authentication is not a
//! follow-up — an unauthenticated API that holds venue keys is a credential
//! endpoint with the door open.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::json;

use std::path::PathBuf;

use crate::core::{Error, Price, Result};
use crate::server::commands::{Action, Command, CommandResult, ItemResult};
use crate::server::jobs::{build_job, Jobs};
use crate::server::secrets::SecretStore;
use crate::server::supervisor::Supervisor;

pub struct AppState {
    /// Shared with the feed runner: HTTP commands and market data drive the
    /// same supervisor, so a `flatten` lands against live positions.
    pub supervisor: Arc<Mutex<Supervisor>>,
    pub secrets: Mutex<SecretStore>,
    /// Bootstrap token. It comes from file or env — never from the API, which
    /// would be a circular dependency that locks you out.
    pub token: String,
    /// Applied idempotency keys, so a retried flatten is a no-op rather than a
    /// second market sell.
    pub applied: Mutex<std::collections::BTreeMap<String, CommandResult>>,
    pub last_price: Arc<Mutex<Decimal>>,
    /// Submitted jobs and their live state.
    pub jobs: Jobs,
    /// Catalogue root, so a data job knows where to read and write.
    pub data_dir: PathBuf,
}

type Shared = Arc<AppState>;

/// A domain rejection is a SUCCESS at the transport layer: the request worked,
/// the answer was no. 4xx is reserved for malformed requests.
#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({ "code": self.code, "message": self.message })),
        )
            .into_response()
    }
}

fn unauthorized() -> ApiError {
    ApiError {
        status: StatusCode::UNAUTHORIZED,
        code: "AUTH.INVALID_TOKEN",
        message: "missing or invalid bearer token".into(),
    }
}

fn check_auth(state: &Shared, headers: &HeaderMap) -> std::result::Result<(), ApiError> {
    let presented = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();

    // Length-independent compare would be better still; this at least avoids
    // an early-exit on the first differing byte.
    if presented.len() == state.token.len()
        && presented
            .bytes()
            .zip(state.token.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
    {
        Ok(())
    } else {
        Err(unauthorized())
    }
}

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/bots", get(list_bots))
        .route("/account", get(account))
        .route("/commands", post(run_command))
        .route("/jobs", get(list_jobs).post(submit_job))
        .route("/jobs/{id}", get(get_job))
        .route("/secrets", get(list_secrets).post(set_secret))
        .route("/secrets/{name}", delete(remove_secret))
        .route("/secrets/{name}/test", post(test_secret))
        .route("/health", get(|| async { "ok" }))
        .with_state(state)
}

async fn list_bots(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    check_auth(&state, &headers)?;
    let sup = state.supervisor.lock().expect("supervisor lock");
    let bots: Vec<_> = sup
        .bots
        .iter()
        .map(|b| {
            json!({
                "name": b.name,
                "instrument": b.instrument.as_str(),
                "state": format!("{:?}", b.state).to_uppercase(),
                "sleeve": sup.allocator.sleeve(&b.name).to_string(),
                "position": b.position.to_string(),
                "last_target": b.last_target,
            })
        })
        .collect();
    Ok(Json(json!({ "bots": bots })))
}

async fn account(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    check_auth(&state, &headers)?;
    let sup = state.supervisor.lock().expect("supervisor lock");
    let price = *state.last_price.lock().expect("price lock");
    Ok(Json(json!({
        "equity": sup.equity.to_string(),
        "kill_switch": sup.kill_switch,
        "allocated": sup.allocator.total_allocated().to_string(),
        "exposure": sup.exposure("BTC-USD", Price(price)).to_string(),
    })))
}

/// `POST /jobs { "type": "backfill", ... }` — submit a typed operation.
///
/// The whole body is handed to the job as its params; the job reads the fields
/// it needs. An unknown `type` is a client error (`400`), not a domain no —
/// there is no such operation to run.
async fn submit_job(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    check_auth(&state, &headers)?;

    let kind = body.get("type").and_then(|v| v.as_str()).ok_or(ApiError {
        status: StatusCode::BAD_REQUEST,
        code: "JOB.BAD_PARAMS",
        message: "missing job \"type\"".into(),
    })?;

    let job = build_job(kind, state.data_dir.clone()).ok_or(ApiError {
        status: StatusCode::BAD_REQUEST,
        code: "JOB.UNKNOWN_TYPE",
        message: format!("no such job type: {kind}"),
    })?;

    // A UUID seeds the id here — the registry stays free of ambient randomness.
    let id = state
        .jobs
        .submit(job, body, &uuid::Uuid::new_v4().to_string());
    Ok(Json(json!({ "id": id, "state": "QUEUED" })))
}

/// `GET /jobs/:id` — status, progress, and result once terminal.
async fn get_job(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    check_auth(&state, &headers)?;
    match state.jobs.get(&id) {
        Some(rec) => Ok(Json(rec.to_json())),
        None => Err(ApiError {
            status: StatusCode::NOT_FOUND,
            code: "JOB.NOT_FOUND",
            message: format!("no such job: {id}"),
        }),
    }
}

/// `GET /jobs` — every submitted job.
async fn list_jobs(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    check_auth(&state, &headers)?;
    let jobs: Vec<_> = state.jobs.list().iter().map(|r| r.to_json()).collect();
    Ok(Json(json!({ "jobs": jobs })))
}

async fn run_command(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(cmd): Json<Command>,
) -> std::result::Result<Response, ApiError> {
    check_auth(&state, &headers)?;

    // A timeout leaves you unsure whether a flatten applied. With a key the
    // retry is safe; without one, retrying risks a second market sell.
    if let Some(key) = &cmd.idempotency_key {
        if let Some(prior) = state.applied.lock().expect("lock").get(key) {
            return Ok((StatusCode::OK, Json(json!(prior))).into_response());
        }
    }

    let mut sup = state.supervisor.lock().expect("supervisor lock");
    let names: Vec<String> = sup.bots.iter().map(|b| b.name.clone()).collect();
    let selected = cmd.select.resolve(&names);

    if selected.is_empty() && !matches!(cmd.action, Action::Kill | Action::Release) {
        return Ok((
            StatusCode::OK,
            Json(json!({
                "code": "COMMAND.NO_MATCH",
                "message": "selector matched zero targets"
            })),
        )
            .into_response());
    }

    let results: Vec<ItemResult> = if cmd.dry_run {
        selected
            .iter()
            .map(|n| ItemResult {
                bot: n.clone(),
                ok: true,
                status: Some("WOULD_APPLY".into()),
                code: None,
            })
            .collect()
    } else {
        match cmd.action {
            Action::Pause => apply_states(sup.pause(&selected), "PAUSED"),
            Action::Resume => apply_states(sup.resume(&selected), "RUNNING"),
            Action::Flatten => {
                let price = *state.last_price.lock().expect("price lock");
                let orders = sup.flatten_all(Price(price));
                let flattened: Vec<String> = orders.iter().map(|(n, _)| n.clone()).collect();
                selected
                    .iter()
                    .map(|n| ItemResult {
                        bot: n.clone(),
                        ok: true,
                        status: Some(if flattened.contains(n) {
                            "FLATTENING".into()
                        } else {
                            "STOPPED".into()
                        }),
                        code: None,
                    })
                    .collect()
            }
            Action::Kill => {
                sup.kill_switch = true;
                vec![]
            }
            Action::Release => {
                sup.kill_switch = false;
                vec![]
            }
        }
    };

    let result = CommandResult {
        command_id: format!("cmd_{}", uuid::Uuid::new_v4()),
        results,
        dry_run: cmd.dry_run,
    };

    if let Some(key) = cmd.idempotency_key.clone() {
        state
            .applied
            .lock()
            .expect("lock")
            .insert(key, result.clone_shallow());
    }

    // 207 when outcomes are mixed. A blanket 200 hiding a failed flatten is
    // discovered later, holding a position believed closed.
    let status = if result.is_mixed() {
        StatusCode::MULTI_STATUS
    } else {
        StatusCode::OK
    };
    Ok((status, Json(json!(result))).into_response())
}

fn apply_states(applied: Vec<(String, bool)>, ok_status: &str) -> Vec<ItemResult> {
    applied
        .into_iter()
        .map(|(bot, ok)| ItemResult {
            bot,
            ok,
            status: ok.then(|| ok_status.to_string()),
            code: (!ok).then(|| "COMMAND.INVALID_STATE".to_string()),
        })
        .collect()
}

async fn list_secrets(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    check_auth(&state, &headers)?;
    // Names and fingerprints only. Never values.
    let listed = state.secrets.lock().expect("secrets lock").list();
    Ok(Json(json!({ "secrets": listed })))
}

#[derive(Deserialize)]
struct SetSecret {
    name: String,
    value: String,
}

async fn set_secret(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<SetSecret>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    check_auth(&state, &headers)?;
    // NOTE: this handler must never log its body. Rotation is audited by NAME
    // and fingerprint, never by value.
    let mut store = state.secrets.lock().expect("secrets lock");
    store.set(&body.name, &body.value);
    let fingerprint = store
        .get(&body.name)
        .map(|s| s.fingerprint())
        .unwrap_or_default();
    tracing::info!(secret = %body.name, %fingerprint, "secret rotated");
    Ok(Json(
        json!({ "name": body.name, "set": true, "fingerprint": fingerprint }),
    ))
}

async fn remove_secret(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    check_auth(&state, &headers)?;
    let removed = state.secrets.lock().expect("secrets lock").remove(&name);
    Ok(Json(json!({ "name": name, "removed": removed })))
}

/// Verify a credential works, WITHOUT returning it.
///
/// The point is to find out a key is wrong before arming live trading, rather
/// than at the first order. The response carries ok/error only — never
/// material.
async fn test_secret(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    check_auth(&state, &headers)?;
    let store = state.secrets.lock().expect("secrets lock");
    match store.get(&name) {
        None => Ok(Json(json!({
            "name": name,
            "ok": false,
            "code": "SECRET.NOT_FOUND"
        }))),
        Some(secret) => {
            // A real venue probe lands with the live broker at M6. Until then
            // this validates shape, which still catches an empty or truncated
            // paste — the common case.
            let plausible = secret.expose().len() >= 8;
            Ok(Json(json!({
                "name": name,
                "ok": plausible,
                "fingerprint": secret.fingerprint(),
                "code": if plausible { serde_json::Value::Null }
                        else { json!("SECRET.TEST_FAILED") },
            })))
        }
    }
}

/// Bind and serve.
///
/// Refuses a non-loopback bind without TLS: secrets over plain HTTP are
/// plaintext on the wire, and this is the one mistake that cannot be undone
/// after the fact.
pub async fn serve(state: Shared, addr: SocketAddr, tls_configured: bool) -> Result<()> {
    if !addr.ip().is_loopback() && !tls_configured {
        return Err(Error::Other(anyhow::anyhow!(
            "refusing to bind {addr} without TLS — this API manages credentials. \
             Bind 127.0.0.1, or configure tls_cert (see docs/config.md)."
        )));
    }

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| Error::Other(e.into()))?;
    tracing::info!(%addr, "control plane listening");
    axum::serve(listener, router(state))
        .await
        .map_err(|e| Error::Other(e.into()))
}

impl CommandResult {
    fn clone_shallow(&self) -> CommandResult {
        CommandResult {
            command_id: self.command_id.clone(),
            results: self.results.clone(),
            dry_run: self.dry_run,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    fn state() -> Shared {
        Arc::new(AppState {
            supervisor: Arc::new(Mutex::new(Supervisor::new(Decimal::from(100_000)))),
            secrets: Mutex::new(SecretStore::new()),
            token: "test-token".into(),
            applied: Mutex::new(Default::default()),
            last_price: Arc::new(Mutex::new(Decimal::from(42_000))),
            jobs: Jobs::new(),
            data_dir: std::env::temp_dir(),
        })
    }

    fn bearer(token: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("authorization", format!("Bearer {token}").parse().unwrap());
        h
    }

    #[test]
    fn a_correct_token_authenticates() {
        assert!(check_auth(&state(), &bearer("test-token")).is_ok());
    }

    #[test]
    fn a_wrong_or_missing_token_is_refused() {
        let s = state();
        assert!(check_auth(&s, &bearer("wrong")).is_err());
        assert!(check_auth(&s, &bearer("")).is_err());
        assert!(check_auth(&s, &HeaderMap::new()).is_err());
    }

    #[test]
    fn a_token_without_the_bearer_prefix_is_refused() {
        let mut h = HeaderMap::new();
        h.insert("authorization", "test-token".parse().unwrap());
        assert!(check_auth(&state(), &h).is_err());
    }

    /// Secrets over plain HTTP are plaintext on the wire. This is the one
    /// mistake that cannot be undone after the fact.
    #[tokio::test]
    async fn binding_publicly_without_tls_is_refused() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let err = serve(state(), addr, false).await.expect_err("must refuse");
        assert!(err.to_string().contains("without TLS"));
    }

    #[tokio::test]
    async fn loopback_without_tls_is_allowed() {
        // Bind on an ephemeral port and immediately drop; we only need to know
        // the guard let it through.
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let fut = serve(state(), addr, false);
        let timed = tokio::time::timeout(std::time::Duration::from_millis(80), fut).await;
        assert!(timed.is_err(), "should still be serving, not rejected");
    }

    // -- jobs over HTTP ---------------------------------------------------

    async fn poll_job(s: &Shared, id: &str) -> serde_json::Value {
        for _ in 0..200 {
            let body = get_job(State(s.clone()), bearer("test-token"), Path(id.to_string()))
                .await
                .unwrap()
                .0;
            let terminal = matches!(
                body["state"].as_str(),
                Some("SUCCEEDED") | Some("PARTIAL") | Some("FAILED")
            );
            if terminal {
                return body;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("job never finished");
    }

    #[tokio::test]
    async fn a_submitted_job_runs_and_is_fetchable_by_id() {
        // A temp catalogue with a clean day of bars, so the verify job succeeds.
        let dir = tempfile::tempdir().unwrap();
        let catalog = crate::data::Catalog::new(dir.path());
        let start = 1_704_067_200i64; // 2024-01-01T00:00Z
        let bars: Vec<_> = (0..24)
            .map(|i| {
                crate::core::Bar::new(
                    crate::core::Venue::Coinbase,
                    crate::core::Symbol::new("BTC-USD").unwrap(),
                    crate::core::Timeframe::H1,
                    chrono::TimeZone::timestamp_opt(&chrono::Utc, start + i * 3600, 0).unwrap(),
                    Price(Decimal::from(100)),
                    Price(Decimal::from(110)),
                    Price(Decimal::from(90)),
                    Price(Decimal::from(105)),
                    crate::core::Quantity(Decimal::from(1)),
                )
            })
            .collect();
        catalog.write(&bars).unwrap();

        let s = Arc::new(AppState {
            supervisor: Arc::new(Mutex::new(Supervisor::new(Decimal::from(100_000)))),
            secrets: Mutex::new(SecretStore::new()),
            token: "test-token".into(),
            applied: Mutex::new(Default::default()),
            last_price: Arc::new(Mutex::new(Decimal::from(42_000))),
            jobs: Jobs::new(),
            data_dir: dir.path().to_path_buf(),
        });

        let submitted = submit_job(
            State(s.clone()),
            bearer("test-token"),
            Json(json!({ "type": "verify", "symbol": "BTC-USD", "timeframe": "1h" })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(submitted["state"], "QUEUED");
        let id = submitted["id"].as_str().unwrap();

        let done = poll_job(&s, id).await;
        assert_eq!(done["state"], "SUCCEEDED");
        assert_eq!(done["result"]["bars"], 24);
    }

    #[tokio::test]
    async fn an_unknown_job_type_is_a_client_error() {
        let s = state();
        let err = submit_job(
            State(s),
            bearer("test-token"),
            Json(json!({ "type": "teleport" })),
        )
        .await
        .expect_err("unknown type");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.code, "JOB.UNKNOWN_TYPE");
    }

    #[tokio::test]
    async fn fetching_an_unknown_job_is_404() {
        let s = state();
        let err = get_job(State(s), bearer("test-token"), Path("job_nope".into()))
            .await
            .expect_err("not found");
        assert_eq!(err.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn jobs_require_authentication() {
        let s = state();
        assert!(list_jobs(State(s.clone()), bearer("wrong")).await.is_err());
        assert!(
            submit_job(State(s), bearer("wrong"), Json(json!({ "type": "verify" })))
                .await
                .is_err()
        );
    }
}
