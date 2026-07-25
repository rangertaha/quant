//! The axum control plane.
//!
//! Reads are REST; **every mutation goes through `/commands`**. Managing
//! credentials makes this a credential endpoint, so authentication is not a
//! follow-up — an unauthenticated API that holds venue keys is a credential
//! endpoint with the door open.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::json;

use std::path::PathBuf;

use std::collections::{BTreeMap, HashMap};

use crate::core::signal::SignalName;
use crate::core::{Error, Price, Result};
use crate::plugins::ingress::signal_source::WebhookSink;
use crate::server::commands::{Action, Command, CommandResult, ItemResult};
use crate::server::jobs::{build_job, Jobs};
use crate::server::secrets::SecretStore;
use crate::server::supervisor::Supervisor;
use crate::store::overrides::Scope;

/// Idempotency-key store with a bounded FIFO cap. A 24/7 `serve` taking
/// idempotent commands would otherwise accumulate one entry per key forever.
/// Oldest keys evict first once over [`Applied::CAP`]; a retry of an evicted key
/// re-executes — an accepted tradeoff, since the cap is far larger than any
/// realistic retry window, so only keys long past reuse are ever dropped.
#[derive(Default)]
pub struct Applied {
    map: std::collections::BTreeMap<String, (String, CommandResult)>,
    /// Insertion order of the keys in `map`, front = oldest. Drives eviction.
    order: std::collections::VecDeque<String>,
}

impl Applied {
    const CAP: usize = 4096;

    /// The recorded (fingerprint, result) for `key`, if still retained.
    fn get(&self, key: &str) -> Option<&(String, CommandResult)> {
        self.map.get(key)
    }

    /// Record `key`'s outcome, evicting the oldest keys once over the cap. A
    /// re-insert of an existing key updates in place without touching the order.
    fn insert(&mut self, key: String, value: (String, CommandResult)) {
        if self.map.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
            while self.order.len() > Self::CAP {
                if let Some(oldest) = self.order.pop_front() {
                    self.map.remove(&oldest);
                }
            }
        }
    }
}

/// A small time-bounded cache of full bar series (pre-window), shared by the
/// `/bars` and `/indicators` read paths. Both open the catalog and decode the
/// same Parquet series on every request today, and a dashboard rendering a chart
/// fires one `/bars` plus several `/indicators` over the SAME series in a single
/// frame — decoding it several times over. Caching the decoded series collapses
/// that burst to one read.
///
/// Correctness rests on a short TTL: an entry is served only within
/// [`BarsCache::TTL`] of its fetch, so a just-written bar — from a backfill job
/// in-process, or the CLI in another process (which no in-process invalidation
/// could observe anyway) — appears within that bound. The `from`/`to` window is
/// applied per request to the cached series, so different windows over one series
/// still share the entry. Bounded to [`BarsCache::CAP`] series, oldest-first.
#[derive(Default)]
pub struct BarsCache {
    entries: std::collections::BTreeMap<String, (Instant, Arc<Vec<crate::core::Bar>>)>,
    /// Insertion order of the keys in `entries`, front = oldest. Drives eviction.
    order: std::collections::VecDeque<String>,
}

impl BarsCache {
    /// How long a decoded series may be served before a re-read. Small on
    /// purpose: it collapses a single chart render's burst of reads without
    /// letting the chart lag freshly-written data by more than this.
    const TTL: Duration = Duration::from_secs(2);
    /// Distinct (venue, symbol, timeframe) series retained at once.
    const CAP: usize = 256;

    /// The cached series for `key` if it was fetched within [`Self::TTL`] of
    /// `now`; a stale or absent entry is a miss (`None`).
    fn get_fresh(&self, key: &str, now: Instant) -> Option<Arc<Vec<crate::core::Bar>>> {
        self.entries
            .get(key)
            .and_then(|(at, bars)| (now.duration_since(*at) < Self::TTL).then(|| Arc::clone(bars)))
    }

    /// Store `bars` for `key`, stamped at `now`, evicting the oldest series once
    /// over the cap. Refreshing an existing key updates it in place (new stamp)
    /// without duplicating its order entry.
    fn insert(&mut self, key: String, bars: Arc<Vec<crate::core::Bar>>, now: Instant) {
        if self.entries.insert(key.clone(), (now, bars)).is_none() {
            self.order.push_back(key);
            while self.order.len() > Self::CAP {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                }
            }
        }
    }
}

pub struct AppState {
    /// Shared with the feed runner: HTTP commands and market data drive the
    /// same supervisor, so a `flatten` lands against live positions.
    /// The fleet. Every acquisition RECOVERS from poisoning
    /// (`unwrap_or_else(|p| p.into_inner())`) rather than `expect`ing.
    ///
    /// A panic anywhere holding this guard — the runner holds it across the
    /// whole gate/arithmetic path — poisons it forever, and `expect` then made
    /// every later acquisition panic too. That took out `POST /commands`, so
    /// the KILL SWITCH became unreachable exactly after the engine crashed,
    /// which is precisely when an operator needs it. Recovering may observe
    /// state a panic left half-updated; that is strictly better than having no
    /// way to halt. `jobs` and `alerts` already recover this way.
    pub supervisor: Arc<Mutex<Supervisor>>,
    pub secrets: Mutex<SecretStore>,
    /// Bootstrap token. It comes from file or env — never from the API, which
    /// would be a circular dependency that locks you out.
    pub token: String,
    /// Applied idempotency keys, so a retried flatten is a no-op rather than a
    /// second market sell. Maps a key → (request fingerprint, result); the
    /// fingerprint is the action + selector, so a key reused for a *different*
    /// command is rejected rather than silently replaying the original's result.
    /// Bounded (see [`Applied`]) so a long-lived `serve` does not grow it for the
    /// whole process lifetime.
    pub applied: Mutex<Applied>,
    /// Time-bounded cache of decoded bar series for the `/bars` + `/indicators`
    /// read paths (see [`BarsCache`]), so a chart render's burst of reads over one
    /// series decodes the Parquet once, not once per request.
    pub bars_cache: Mutex<BarsCache>,
    pub last_price: Arc<Mutex<Decimal>>,
    /// Latest L1 quote per (uppercased) symbol, served by `GET /quote/{symbol}`.
    /// Populated by `serve`'s L1 quote feed (`stream_quotes_resilient`, Coinbase)
    /// once it has seen a tick — a symbol not yet quoted is a `404`. The same feed
    /// also drives server-side alert-crossing evaluation (a separate task reads
    /// each quote's mid; see `server::alerts` and `serve`). See
    /// docs/planning/market-data-levels.md.
    pub latest_quotes: Arc<Mutex<std::collections::HashMap<String, crate::core::Quote>>>,
    /// Submitted jobs and their live state.
    pub jobs: Jobs,
    /// Catalogue root, so a data job knows where to read and write.
    pub data_dir: PathBuf,
    /// The pluggable object store (local default; S3/GCS by config), shared by
    /// the DataFusion query layer and any plugin that needs to put/get bytes.
    pub storage: crate::data::Storage,
    /// Platform config directory, holding the `conf.d/` plugin drop-ins that
    /// `GET/PUT /plugins` read and write.
    pub config_dir: PathBuf,
    /// The plugin-config override store (file defaults ⊕ SurrealDB overrides).
    /// `serve` owns the embedded database — the CLI `quant plugin config` form
    /// reads/writes overrides through `GET/PUT /plugins/{name}/override` rather
    /// than opening the single-process DB itself. `None` in tests that do not
    /// exercise the override routes.
    pub config_store: Option<Arc<crate::store::overrides::ConfigStore>>,
    /// The entity/profile database (SurrealDB) behind `/entity/*` — the
    /// meta-schema store that also holds dataflow plugin schemas + configs.
    /// `None` in tests that do not exercise the entity routes (they 503).
    pub entity_store: Option<Arc<crate::store::entity::EntityStore>>,
    /// The multi-user auth store (SQLite RBAC). `Some` when `QUANT_AUTH_PEPPER` is
    /// set; `None` falls back to the break-glass `QUANT_TOKEN` only. A JWT or an
    /// opaque API token resolves through this to a user + permissions.
    pub auth: Option<Arc<crate::store::auth::AuthStore>>,
    /// The JWT codec for session tokens. `Some` when `QUANT_JWT_SECRET` is set;
    /// `None` disables the `/login` flow (API tokens + bootstrap still work).
    pub jwt: Option<Arc<crate::server::jwt::Jwt>>,
    /// The Yubico OTP validator client — the second factor for safety-critical
    /// operations. `Some` when `QUANT_YUBICO_CLIENT_ID` + `QUANT_YUBICO_SECRET_KEY`
    /// are set. `None` leaves 2FA undeployed: safety-critical routes are governed
    /// by permission alone (the break-glass admin can always reach them).
    pub yubico: Option<Arc<crate::server::yubico::Yubico>>,
    /// Webhook signal sinks by name. `POST /signals/:name` parses a body into a
    /// value and feeds it onto the channel the runner drains. Empty unless
    /// `serve` was given `--webhook-signal` configs — a server with no webhooks
    /// simply has no such names to accept.
    pub webhooks: HashMap<SignalName, WebhookSink>,
    /// The live-event bus. The feed runner pings it each time a live run is
    /// updated; `GET /events` streams those pings as SSE so the dashboard
    /// refetches without polling. A broadcast, so many dashboards can watch one
    /// session, and one with no subscribers simply drops the ping.
    pub events: tokio::sync::broadcast::Sender<String>,
    /// Prometheus render handle, `Some` only when `[observability].metrics` is
    /// enabled (the recorder is installed at `serve` startup). `GET /metrics`
    /// renders it; `None` means metrics are off and that route is a `404`.
    pub metrics: Option<metrics_exporter_prometheus::PrometheusHandle>,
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

/// The bearer credential from the `Authorization` header, or `""`.
fn bearer_of(headers: &HeaderMap) -> &str {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default()
}

/// Whether `presented` is the break-glass `QUANT_TOKEN`. An empty configured
/// token can never authorize anyone (a missing header is also empty, and would
/// otherwise compare equal). The compare avoids an early-exit on the first
/// differing byte.
fn bootstrap_ok(state: &Shared, presented: &str) -> bool {
    !state.token.is_empty()
        && presented.len() == state.token.len()
        && presented
            .bytes()
            .zip(state.token.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

/// An authenticated caller — who they are and what they may do. Resolved by
/// [`authenticate`] and attached to the request for the permission checks (a
/// later stage). The break-glass `QUANT_TOKEN` resolves to an all-permission
/// `bootstrap` identity.
#[derive(Debug, Clone)]
pub struct Identity {
    pub username: String,
    pub permissions: std::collections::BTreeSet<crate::store::auth::Permission>,
    pub yubikeys: Vec<String>,
    /// The YubiKey OTP presented on this request (the `X-Yubico-OTP` header), if
    /// any. The 2FA gate ([`enforce`]) consumes it for safety-critical ops; a
    /// non-2FA request leaves it `None`.
    pub otp: Option<String>,
    /// True only for the break-glass [`Identity::bootstrap`] admin, which bypasses
    /// the second factor — it is the physical `QUANT_TOKEN` and must always reach
    /// the kill switch even before any YubiKey is enrolled.
    pub is_bootstrap: bool,
}

impl Identity {
    /// The break-glass admin the `QUANT_TOKEN` maps to — every permission.
    fn bootstrap() -> Self {
        Identity {
            username: "bootstrap".into(),
            permissions: crate::store::auth::Permission::ALL
                .iter()
                .copied()
                .collect(),
            yubikeys: Vec::new(),
            otp: None,
            is_bootstrap: true,
        }
    }

    fn from_user(u: crate::store::auth::User) -> Self {
        Identity {
            username: u.username,
            permissions: u.permissions,
            yubikeys: u.yubikeys,
            otp: None,
            is_bootstrap: false,
        }
    }

    /// Whether this caller holds `perm`.
    pub fn can(&self, perm: crate::store::auth::Permission) -> bool {
        self.permissions.contains(&perm)
    }

    /// Enforce that this caller holds `perm`, else a `403`.
    fn require(&self, perm: crate::store::auth::Permission) -> std::result::Result<(), ApiError> {
        if self.can(perm) {
            Ok(())
        } else {
            Err(ApiError {
                status: StatusCode::FORBIDDEN,
                code: "AUTH.FORBIDDEN",
                message: format!(
                    "the '{}' permission is required for this operation",
                    perm.as_str()
                ),
            })
        }
    }
}

/// Authorize `identity` for `perm`: RBAC first, then — for a safety-critical
/// permission on a non-bootstrap caller when the server has 2FA configured — a
/// valid YubiKey OTP enrolled to that caller.
///
/// Layering: the bootstrap break-glass admin bypasses the second factor (it must
/// always reach the kill switch); a server with no validator configured governs
/// by permission alone (2FA is opt-in per deployment, so enabling multi-user does
/// not silently lock the safety-critical routes). When 2FA *is* configured, a
/// missing OTP is a `401` (present the second factor), a rejected or foreign OTP
/// is a `403`, and an unreachable validator is a `503` (fail closed — we never
/// wave a safety-critical op through on validator error).
async fn enforce(
    state: &Shared,
    identity: &Identity,
    perm: crate::store::auth::Permission,
) -> std::result::Result<(), ApiError> {
    identity.require(perm)?;
    if !perm.requires_2fa() || identity.is_bootstrap {
        return Ok(());
    }
    let Some(yubico) = &state.yubico else {
        // 2FA not deployed on this server — the permission check governs.
        return Ok(());
    };
    let otp = identity
        .otp
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError {
            status: StatusCode::UNAUTHORIZED,
            code: "AUTH.2FA_REQUIRED",
            message: format!(
                "the '{}' permission requires a YubiKey OTP (X-Yubico-OTP header)",
                perm.as_str()
            ),
        })?;
    let nonce = crate::server::yubico::nonce();
    match yubico.verify(otp, &nonce).await {
        Ok(crate::server::yubico::Verdict::Ok { public_id }) => {
            if identity.yubikeys.iter().any(|k| k == &public_id) {
                Ok(())
            } else {
                // A valid OTP from a key that is not this user's is not a second
                // factor for THIS account.
                Err(ApiError {
                    status: StatusCode::FORBIDDEN,
                    code: "AUTH.2FA_NOT_ENROLLED",
                    message: "that YubiKey is not enrolled to your account".into(),
                })
            }
        }
        Ok(crate::server::yubico::Verdict::Rejected { status }) => Err(ApiError {
            status: StatusCode::FORBIDDEN,
            code: "AUTH.2FA_INVALID",
            message: format!("the YubiKey OTP was rejected ({status})"),
        }),
        Err(e) => {
            tracing::warn!(user = %identity.username, "2FA validator error: {e}");
            Err(ApiError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: "AUTH.2FA_UNAVAILABLE",
                message: "the 2FA validator could not be reached".into(),
            })
        }
    }
}

/// Append an audit record (who did what) into the always-on auth store, if one is
/// configured. Best-effort — a failed audit warns but does not fail the request.
async fn audit(state: &Shared, identity: &Identity, action: &str, detail: Option<&str>) {
    if let Some(auth) = &state.auth {
        if let Err(e) = auth
            .audit(chrono::Utc::now(), Some(&identity.username), action, detail)
            .await
        {
            tracing::warn!(action, user = %identity.username, "audit append failed: {e}");
        }
    }
}

/// Resolve a bearer credential to an [`Identity`], trying, in order: the
/// break-glass `QUANT_TOKEN`; a JWT session token (verified, then its `sub`
/// resolved to a live user for FRESH permissions); an opaque API token (HMAC
/// lookup). `None` means no valid credential — a `401`.
async fn authenticate(state: &Shared, bearer: &str) -> Option<Identity> {
    if bearer.is_empty() {
        return None;
    }
    // 1. Break-glass admin — always works when QUANT_TOKEN is set, so multi-user
    //    can never lock the operator out of their own server.
    if bootstrap_ok(state, bearer) {
        return Some(Identity::bootstrap());
    }
    // 2. JWT session token: verify signature + expiry, then resolve the subject to
    //    a live user so permissions are current, not baked into the claim. The
    //    token's epoch must still match the user's — a token rotation / revoke
    //    bumps the stored epoch, so a stale (e.g. stolen) JWT is rejected before
    //    its TTL rather than lingering as a valid session.
    if let (Some(jwt), Some(auth)) = (&state.jwt, &state.auth) {
        if let Ok(claims) = jwt.verify(bearer) {
            if let Ok(Some(user)) = auth.get(&claims.sub).await {
                if claims.epoch >= user.epoch {
                    return Some(Identity::from_user(user));
                }
            }
        }
    }
    // 3. Opaque API token (CLI / scripts / CI / scraper).
    if let Some(auth) = &state.auth {
        if let Ok(Some(user)) = auth.get_by_token(bearer).await {
            return Some(Identity::from_user(user));
        }
    }
    None
}

#[derive(Deserialize)]
struct LoginRequest {
    username: String,
    /// The user's long-lived secret (their API token), exchanged for a JWT.
    secret: String,
}

/// `POST /login` — exchange a user's secret for a short-lived JWT session token.
///
/// Public (you have no session yet). Requires both the auth store and a JWT
/// secret to be configured; a bad username/secret is a flat `401` (no hint which
/// was wrong). The returned token goes in `Authorization: Bearer` on later calls.
async fn login(
    State(state): State<Shared>,
    Json(body): Json<LoginRequest>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let auth = state.auth.as_ref().ok_or_else(|| ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "AUTH.DISABLED",
        message: "multi-user auth is not configured (set QUANT_AUTH_PEPPER)".into(),
    })?;
    let jwt = state.jwt.as_ref().ok_or_else(|| ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "AUTH.NO_JWT",
        message: "JWT login is not configured (set QUANT_JWT_SECRET)".into(),
    })?;
    // The secret must resolve to a user, and that user must be the named one.
    match auth.get_by_token(&body.secret).await.map_err(internal)? {
        Some(user) if user.username == body.username => {
            // Stamp the user's CURRENT epoch so the token is invalidated by a
            // later rotation/revoke (which bumps the stored epoch past this).
            let token = jwt
                .issue(&user.username, user.epoch, chrono::Utc::now())
                .map_err(internal)?;
            Ok(Json(json!({ "token": token, "username": user.username })))
        }
        _ => Err(unauthorized()),
    }
}

// --- user & group administration (ManageUsers) -------------------------------
//
// The `quant user`/`quant group` CLI works offline against auth.db directly;
// these endpoints expose the same operations over a running server for a remote
// admin. Reads require the ManageUsers permission; mutations go through `enforce`
// so they additionally demand a YubiKey OTP when 2FA is configured (ManageUsers
// is safety-critical — it can mint an admin).

/// The multi-user auth store, or a `503` when serve started without one
/// (`QUANT_AUTH_PEPPER` unset — only the break-glass token authenticates).
fn auth_store(
    state: &Shared,
) -> std::result::Result<&Arc<crate::store::auth::AuthStore>, ApiError> {
    state.auth.as_ref().ok_or_else(|| ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "AUTH.DISABLED",
        message: "multi-user auth is not configured (set QUANT_AUTH_PEPPER)".into(),
    })
}

fn user_json(u: &crate::store::auth::User) -> serde_json::Value {
    json!({
        "username": u.username,
        "groups": u.groups,
        "permissions": u.permissions.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
        "yubikeys": u.yubikeys,
    })
}

fn user_not_found(username: &str) -> ApiError {
    ApiError {
        status: StatusCode::NOT_FOUND,
        code: "AUTH.USER_NOT_FOUND",
        message: format!("no such user: {username}"),
    }
}

/// Map a store-layer error from a create/membership op to a `400` — these fail on
/// client-fixable causes (a duplicate name, an unknown group/permission), and the
/// message carries the specific `AUTH.*` code.
fn auth_bad_request(e: Error) -> ApiError {
    ApiError {
        status: StatusCode::BAD_REQUEST,
        code: "AUTH.INVALID",
        message: e.to_string(),
    }
}

#[derive(serde::Deserialize)]
struct CreateUserBody {
    username: String,
    #[serde(default)]
    groups: Vec<String>,
    /// Optional token; a fresh one is generated and returned when omitted.
    token: Option<String>,
}

#[derive(serde::Deserialize)]
struct TokenBody {
    token: Option<String>,
}

#[derive(serde::Deserialize)]
struct GroupMembershipBody {
    group: String,
}

#[derive(serde::Deserialize)]
struct YubikeyBody {
    public_id: String,
}

#[derive(serde::Deserialize)]
struct CreateGroupBody {
    name: String,
}

#[derive(serde::Deserialize)]
struct PermissionBody {
    permission: String,
}

/// `GET /users` — the usernames known to the auth store.
async fn list_users(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::ManageUsers)?;
    let users = auth_store(&state)?.list_users().await.map_err(internal)?;
    Ok(Json(json!({ "users": users })))
}

/// `GET /users/:username` — a user's groups, effective permissions, and enrolled
/// YubiKey public IDs.
async fn get_user(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(username): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::ManageUsers)?;
    let user = auth_store(&state)?
        .get(&username)
        .await
        .map_err(internal)?
        .ok_or_else(|| user_not_found(&username))?;
    Ok(Json(user_json(&user)))
}

/// `POST /users` — create a user in the given groups. The bearer token is
/// generated and RETURNED ONCE when the body omits it (it is only stored hashed,
/// so this is the sole chance to capture it).
async fn create_user(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Json(body): Json<CreateUserBody>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    enforce(
        &state,
        &identity,
        crate::store::auth::Permission::ManageUsers,
    )
    .await?;
    let token = body
        .token
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let groups: Vec<&str> = body.groups.iter().map(String::as_str).collect();
    auth_store(&state)?
        .create_user(chrono::Utc::now(), &body.username, &token, &groups)
        .await
        .map_err(auth_bad_request)?;
    audit(&state, &identity, "user-create", Some(&body.username)).await;
    Ok(Json(json!({ "username": body.username, "token": token })))
}

/// `DELETE /users/:username` — remove a user (and their group memberships and
/// enrolled keys, by cascade).
async fn delete_user(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(username): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    enforce(
        &state,
        &identity,
        crate::store::auth::Permission::ManageUsers,
    )
    .await?;
    let deleted = auth_store(&state)?
        .delete_user(&username)
        .await
        .map_err(internal)?;
    audit(&state, &identity, "user-delete", Some(&username)).await;
    Ok(Json(json!({ "username": username, "deleted": deleted })))
}

/// `POST /users/:username/token` — rotate a user's bearer token, returning the
/// new one once. Any outstanding token for the user stops working.
async fn rotate_user_token(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(username): Path<String>,
    Json(body): Json<TokenBody>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    enforce(
        &state,
        &identity,
        crate::store::auth::Permission::ManageUsers,
    )
    .await?;
    let store = auth_store(&state)?;
    ensure_user(store, &username).await?;
    let token = body
        .token
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    store.set_token(&username, &token).await.map_err(internal)?;
    audit(&state, &identity, "user-token", Some(&username)).await;
    Ok(Json(json!({ "username": username, "token": token })))
}

/// `POST /users/:username/groups` — add the user to a group.
async fn add_user_group(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(username): Path<String>,
    Json(body): Json<GroupMembershipBody>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    enforce(
        &state,
        &identity,
        crate::store::auth::Permission::ManageUsers,
    )
    .await?;
    let store = auth_store(&state)?;
    ensure_user(store, &username).await?;
    store
        .add_to_group(&username, &body.group)
        .await
        .map_err(auth_bad_request)?;
    audit(
        &state,
        &identity,
        "user-group-add",
        Some(&format!("{username}:{}", body.group)),
    )
    .await;
    Ok(Json(user_json(&reload_user(store, &username).await?)))
}

/// `DELETE /users/:username/groups/:group` — remove the user from a group.
async fn remove_user_group(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path((username, group)): Path<(String, String)>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    enforce(
        &state,
        &identity,
        crate::store::auth::Permission::ManageUsers,
    )
    .await?;
    let store = auth_store(&state)?;
    ensure_user(store, &username).await?;
    store
        .remove_from_group(&username, &group)
        .await
        .map_err(internal)?;
    audit(
        &state,
        &identity,
        "user-group-remove",
        Some(&format!("{username}:{group}")),
    )
    .await;
    Ok(Json(user_json(&reload_user(store, &username).await?)))
}

/// `POST /users/:username/yubikeys` — enroll a YubiKey (its public ID) as a
/// second factor for this user.
async fn enroll_user_yubikey(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(username): Path<String>,
    Json(body): Json<YubikeyBody>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    enforce(
        &state,
        &identity,
        crate::store::auth::Permission::ManageUsers,
    )
    .await?;
    let store = auth_store(&state)?;
    ensure_user(store, &username).await?;
    store
        .enroll_yubikey(&username, &body.public_id)
        .await
        .map_err(auth_bad_request)?;
    audit(&state, &identity, "user-yubikey-enroll", Some(&username)).await;
    Ok(Json(user_json(&reload_user(store, &username).await?)))
}

/// `GET /groups` — the group names.
async fn list_groups(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::ManageUsers)?;
    let groups = auth_store(&state)?.list_groups().await.map_err(internal)?;
    Ok(Json(json!({ "groups": groups })))
}

/// `GET /groups/:group` — the permissions a group grants.
async fn get_group(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(group): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::ManageUsers)?;
    let perms = auth_store(&state)?
        .group_permissions(&group)
        .await
        .map_err(internal)?;
    Ok(Json(json!({
        "group": group,
        "permissions": perms.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
    })))
}

/// `POST /groups` — create an empty group.
async fn create_group(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Json(body): Json<CreateGroupBody>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    enforce(
        &state,
        &identity,
        crate::store::auth::Permission::ManageUsers,
    )
    .await?;
    auth_store(&state)?
        .create_group(&body.name)
        .await
        .map_err(auth_bad_request)?;
    audit(&state, &identity, "group-create", Some(&body.name)).await;
    Ok(Json(json!({ "group": body.name })))
}

/// `POST /groups/:group/permissions` — grant a permission to a group.
async fn grant_group_permission(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(group): Path<String>,
    Json(body): Json<PermissionBody>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    enforce(
        &state,
        &identity,
        crate::store::auth::Permission::ManageUsers,
    )
    .await?;
    let perm: crate::store::auth::Permission = body.permission.parse().map_err(auth_bad_request)?;
    auth_store(&state)?
        .grant(&group, perm)
        .await
        .map_err(internal)?;
    audit(
        &state,
        &identity,
        "group-grant",
        Some(&format!("{group}:{}", perm.as_str())),
    )
    .await;
    Ok(Json(json!({ "group": group, "granted": perm.as_str() })))
}

/// `DELETE /groups/:group/permissions/:permission` — revoke a permission.
async fn revoke_group_permission(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path((group, permission)): Path<(String, String)>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    enforce(
        &state,
        &identity,
        crate::store::auth::Permission::ManageUsers,
    )
    .await?;
    let perm: crate::store::auth::Permission = permission.parse().map_err(auth_bad_request)?;
    auth_store(&state)?
        .revoke(&group, perm)
        .await
        .map_err(internal)?;
    audit(
        &state,
        &identity,
        "group-revoke",
        Some(&format!("{group}:{}", perm.as_str())),
    )
    .await;
    Ok(Json(json!({ "group": group, "revoked": perm.as_str() })))
}

/// 404 unless `username` exists — a clean error for the per-user sub-resource ops
/// before they touch the store.
async fn ensure_user(
    store: &crate::store::auth::AuthStore,
    username: &str,
) -> std::result::Result<(), ApiError> {
    match store.get(username).await.map_err(internal)? {
        Some(_) => Ok(()),
        None => Err(user_not_found(username)),
    }
}

async fn reload_user(
    store: &crate::store::auth::AuthStore,
    username: &str,
) -> std::result::Result<crate::store::auth::User, ApiError> {
    store
        .get(username)
        .await
        .map_err(internal)?
        .ok_or_else(|| user_not_found(username))
}

pub fn router(state: Shared) -> Router {
    // Everything that mutates, or touches bots, the account, secrets, or
    // plugins, sits behind the bearer token — enforced ONCE by a layer, so a
    // route added here is authenticated by construction rather than by
    // remembering to call `check_auth` in its handler.
    let protected = Router::new()
        .route("/bots", get(list_bots))
        .route(
            "/bots/{name}/source",
            get(get_bot_source).put(put_bot_source),
        )
        .route("/bots/{name}/actions", get(get_bot_actions))
        .route("/bots/{name}/actions/{action}", post(run_bot_action))
        .route("/account", get(account))
        .route("/brokers", get(list_brokers))
        .route("/commands", post(run_command))
        .route("/commands/schema", get(command_schema))
        .route("/jobs", get(list_jobs).post(submit_job))
        .route("/jobs/schema", get(list_job_schemas))
        .route("/jobs/{id}", get(get_job))
        .route("/signals/{name}", post(receive_signal))
        .route("/secrets", get(list_secrets).post(set_secret))
        .route("/secrets/{name}", delete(remove_secret))
        .route("/secrets/{name}/test", post(test_secret))
        .route("/entity/types", get(list_entity_types))
        .route(
            "/entity/types/{name}",
            get(get_entity_type)
                .put(put_entity_type)
                .delete(delete_entity_type),
        )
        .route(
            "/entity/of/{type}",
            get(list_entities_of).post(create_entity_of),
        )
        .route(
            "/entity/record/{id}",
            get(get_entity_record)
                .put(put_entity_record)
                .delete(delete_entity_record),
        )
        .route(
            "/entity/record/{id}/related/{edge}",
            get(list_entity_related),
        )
        .route(
            "/entity/relate",
            post(create_entity_relation).delete(delete_entity_relation),
        )
        .route("/plugins", get(list_plugins))
        .route("/plugins/{name}", get(get_plugin))
        .route("/plugins/{name}/config", put(put_plugin_config))
        .route(
            "/plugins/{name}/override",
            get(get_plugin_override).put(put_plugin_override),
        )
        // User & group administration (ManageUsers; mutations 2FA-gated).
        .route("/users", get(list_users).post(create_user))
        .route("/users/{username}", get(get_user).delete(delete_user))
        .route("/users/{username}/token", post(rotate_user_token))
        .route("/users/{username}/groups", post(add_user_group))
        .route(
            "/users/{username}/groups/{group}",
            delete(remove_user_group),
        )
        .route("/users/{username}/yubikeys", post(enroll_user_yubikey))
        .route("/groups", get(list_groups).post(create_group))
        .route("/groups/{group}", get(get_group))
        .route("/groups/{group}/permissions", post(grant_group_permission))
        .route(
            "/groups/{group}/permissions/{permission}",
            delete(revoke_group_permission),
        )
        .route("/alerts", post(create_alert))
        .route("/alerts/{id}", delete(remove_alert))
        .route("/notify", post(console_notify))
        // Metrics reveal money-path activity (order/fill/reject counts), so the
        // scrape endpoint is authenticated like every other operational read —
        // a Prometheus scraper sends the bearer via its `authorization` config.
        .route("/metrics", get(get_metrics))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth));

    // Public reads: run artifacts, market data, the event stream, the API
    // reference, and health. No secret passes through any of these — the split
    // is intentional and, now, structural.
    let public = Router::new()
        .route("/runs", get(list_runs))
        .route("/runs/{id}", get(get_run))
        .route("/alerts", get(list_alerts))
        .route("/bars", get(get_bars))
        .route("/quote/{symbol}", get(get_quote))
        .route("/symbols", get(list_symbols))
        .route("/search", get(search_symbols))
        .route("/indicators", get(list_indicators))
        .route("/indicators/{kind}", get(compute_indicator))
        .route("/events", get(events_sse))
        .route("/docs", get(crate::server::docs::redoc_page))
        .route("/openapi.yaml", get(crate::server::docs::openapi_yaml))
        // Login is public — you have no session yet. It exchanges a user's secret
        // for a short-lived JWT.
        .route("/login", post(login))
        .route("/health", get(|| async { "ok" }));

    // Observability wraps EVERY route (protected and public): one place records
    // request latency, status class, and a per-request id, so a slow or failing
    // call is visible in the metrics and traceable in the central log file
    // without each handler instrumenting itself.
    protected
        .merge(public)
        .layer(middleware::from_fn(observe_request))
        .with_state(state)
}

/// Per-request observability: a correlation id, a latency histogram, a status
/// counter, and a log line whose level reflects the outcome.
///
/// The metric labels use the matched route PATTERN (`/runs/{id}`), never the
/// concrete path, so an unbounded id space cannot explode label cardinality.
async fn observe_request(request: Request, next: Next) -> Response {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    let method: &'static str = match *request.method() {
        axum::http::Method::GET => "GET",
        axum::http::Method::POST => "POST",
        axum::http::Method::PUT => "PUT",
        axum::http::Method::DELETE => "DELETE",
        axum::http::Method::PATCH => "PATCH",
        _ => "OTHER",
    };
    // The matched pattern when the router knows it; else the raw path. Both are
    // bounded — an unmatched request is a 404 on a handful of shapes.
    let route = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|m| m.as_str().to_string())
        .unwrap_or_else(|| request.uri().path().to_string());
    let req_id = SEQ.fetch_add(1, Ordering::Relaxed);

    // A SPAN, not just a field: every log line the handler (and anything it
    // awaits) emits inherits `req_id`/`route`, so troubleshooting one request in
    // the central log file means grepping one id instead of guessing which
    // interleaved lines belong together.
    let span = tracing::info_span!("api", req_id, method, route = %route);
    let started = std::time::Instant::now();
    let response = {
        use tracing::Instrument as _;
        next.run(request).instrument(span).await
    };
    let elapsed = started.elapsed();
    let status = response.status().as_u16();

    crate::observability::api_request(route.clone(), method, status, elapsed);

    // Level by outcome so `--log-level warn` still surfaces the failures: a 5xx
    // is ours, a 4xx is the caller's, everything else is routine detail.
    let ms = elapsed.as_millis() as u64;
    if status >= 500 {
        tracing::error!(req_id, method, route, status, ms, "API request failed");
    } else if status >= 400 {
        tracing::warn!(req_id, method, route, status, ms, "API request rejected");
    } else if elapsed >= crate::observability::SLOW_CALL {
        tracing::warn!(req_id, method, route, status, ms, "API.SLOW: slow request");
    } else {
        tracing::debug!(req_id, method, route, status, ms, "API request");
    }
    response
}

/// The bearer-token gate for the protected routes, applied as a `route_layer`.
///
/// Auth is now a property of the router subtree, not a line each handler must
/// remember: a new protected route cannot ship unauthenticated by omission.
async fn require_auth(
    State(state): State<Shared>,
    mut request: Request,
    next: Next,
) -> std::result::Result<Response, ApiError> {
    let bearer = bearer_of(request.headers()).to_string();
    // The optional second factor rides alongside the bearer on its own header, so
    // the same OTP is available to whichever safety-critical handler the request
    // targets without threading a body field through every route.
    let otp = request
        .headers()
        .get("x-yubico-otp")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    match authenticate(&state, &bearer).await {
        Some(mut identity) => {
            // Read is the floor for the entire authenticated surface: a valid
            // token is NOT enough on its own — every protected route reads or
            // mutates operational state, so a principal with zero permissions
            // (e.g. an admin-created user with no groups) is refused here rather
            // than silently reading account equity, secret names, or plugin
            // config. Routes that mutate additionally require their specific
            // permission (RunCommands / Kill / ManageSecrets / …) in-handler.
            identity.require(crate::store::auth::Permission::Read)?;
            identity.otp = otp;
            // Attach the caller so handlers can enforce per-route permissions and
            // the 2FA gate, and attribute audit records.
            request.extensions_mut().insert(identity);
            Ok(next.run(request).await)
        }
        None => Err(unauthorized()),
    }
}

/// `GET /events` — a Server-Sent Events stream of live-run pings.
///
/// Each event's data is `{"run": "<id>"}`, emitted when that run's artifact was
/// just rewritten. The dashboard refetches the run on each ping, so the page
/// tracks a live session without polling. Public, like the other dashboard
/// reads — a ping carries only a run id, never a secret.
///
/// A permissive `Access-Control-Allow-Origin: *` is attached because the desktop
/// A browser client consumes this with the native `EventSource` (the HTTP
/// plugin buffers responses and so cannot stream). CORS is safe here precisely
/// because the stream is public and secret-free — no authenticated route carries
/// this header.
async fn events_sse(State(state): State<Shared>) -> Response {
    use axum::response::sse::{Event, KeepAlive, Sse};
    use tokio::sync::broadcast::error::RecvError;

    let rx = state.events.subscribe();
    // Unfold the broadcast receiver into an SSE stream. A lagged receiver (a
    // dashboard that fell behind a burst) skips the dropped pings rather than
    // erroring — the next ping triggers a full refetch anyway, so nothing is
    // lost. Closed ends the stream.
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(msg) => {
                    return Some((
                        Ok::<_, std::convert::Infallible>(Event::default().data(msg)),
                        rx,
                    ))
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return None,
            }
        }
    });
    // A keep-alive comment stops an idle connection (a quiet session) from being
    // reaped by a proxy between pings.
    let sse = Sse::new(stream).keep_alive(KeepAlive::default());
    ([("access-control-allow-origin", "*")], sse).into_response()
}

/// `GET /runs` — every run's summary, newest first.
async fn list_runs(
    State(state): State<Shared>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let store = crate::server::runs::RunStore::new(&state.data_dir);
    let runs = store.list().map_err(internal)?;
    Ok(Json(json!({ "runs": runs })))
}

/// `GET /runs/:id` — the full artifact for one run.
async fn get_run(
    State(state): State<Shared>,
    Path(id): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let store = crate::server::runs::RunStore::new(&state.data_dir);
    match store.get(&id).map_err(internal)? {
        Some(artifact) => {
            let value =
                serde_json::to_value(artifact).map_err(|e| internal(Error::Other(e.into())))?;
            Ok(Json(value))
        }
        None => Err(not_found("RUN.NOT_FOUND", format!("no such run: {id}"))),
    }
}

/// `GET /alerts` — every stored price-alert definition, newest first.
///
/// Public, like `/runs`: an alert definition (a symbol, a level, a side) is not
/// a secret, and the dashboard reads it to render the Alerts panel. Creating and
/// deleting alerts is authenticated (see `POST`/`DELETE /alerts`).
///
/// NOTE: this endpoint owns the durable definitions only. Server-side firing —
/// evaluating live quotes against these and emitting a notification when one
/// crosses — wires in when the quote stream exists; until then the app evaluates
/// crossings client-side. See `crate::server::alerts`.
async fn list_alerts(
    State(state): State<Shared>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let store = crate::server::alerts::AlertStore::new(&state.data_dir);
    let alerts = store.list().map_err(internal)?;
    Ok(Json(json!({ "alerts": alerts })))
}

/// `POST /alerts { symbol, op, price, message? }` — create a price alert.
///
/// Authenticated: creating an alert mutates the persisted store. The id,
/// `active`, and `created_at` are minted server-side, never taken from the body.
/// A malformed `op` (not `above`/`below`) fails body deserialization as a `422`;
/// a non-positive/non-finite price or blank symbol is a `400` — a rule that
/// could never fire correctly is refused rather than stored.
/// Map a console alert severity (`low`/`mid`/`high`/`critical`) to the core
/// [`Severity`](crate::core::Severity) the notifier bus filters on.
fn console_severity(s: &str) -> crate::core::Severity {
    use crate::core::Severity;
    match s.to_ascii_lowercase().as_str() {
        "mid" => Severity::Warn,
        "high" => Severity::Error,
        "critical" => Severity::Critical,
        _ => Severity::Info,
    }
}

/// `POST /notify { severity, source, message }` — raise a console-originated
/// alert onto the server notifier (log/webhook per `[notifier]`). Deduping is
/// the client's job; this just forwards to the bus.
async fn console_notify(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Json(body): Json<serde_json::Value>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::RunCommands)?;
    let severity = body
        .get("severity")
        .and_then(|v| v.as_str())
        .unwrap_or("low");
    let source = body
        .get("source")
        .and_then(|v| v.as_str())
        .unwrap_or("console");
    let message = body.get("message").and_then(|v| v.as_str()).unwrap_or("");
    {
        let sup = state.supervisor.lock().unwrap_or_else(|p| p.into_inner());
        sup.notify_console(console_severity(severity), source, message);
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn create_alert(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Json(body): Json<crate::server::alerts::NewAlert>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    // Writing a persisted alert is a mutation — a read-only viewer must not.
    identity.require(crate::store::auth::Permission::RunCommands)?;
    body.validate().map_err(|reason| ApiError {
        status: StatusCode::BAD_REQUEST,
        code: "VALIDATION.BAD_ALERT",
        message: reason,
    })?;
    let store = crate::server::alerts::AlertStore::new(&state.data_dir);
    let alert = store.create(body).map_err(internal)?;
    let value = serde_json::to_value(alert).map_err(|e| internal(Error::Other(e.into())))?;
    Ok(Json(value))
}

/// `DELETE /alerts/:id` — remove a price alert.
///
/// Authenticated, and idempotent: deleting an unknown id is a `200` with
/// `removed: false`, not a 404 — the caller's intent (the alert is gone) holds
/// either way.
async fn remove_alert(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(id): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    // Deleting a persisted alert is a mutation — a read-only viewer must not.
    identity.require(crate::store::auth::Permission::RunCommands)?;
    let store = crate::server::alerts::AlertStore::new(&state.data_dir);
    let removed = store.delete(&id).map_err(internal)?;
    Ok(Json(json!({ "id": id, "removed": removed })))
}

/// Query for `GET /bars`.
#[derive(Deserialize)]
struct BarsQuery {
    symbol: String,
    #[serde(default = "default_tf")]
    tf: String,
    #[serde(default = "default_venue")]
    venue: String,
    from: Option<String>,
    to: Option<String>,
    /// Cap the response to the most recent N candles, clamped to
    /// `MAX_SERIES_POINTS`. Omitted defaults to that maximum — never the whole
    /// unbounded series — so a chart on a multi-year 1m symbol cannot exhaust
    /// server memory; ask for a narrower `from`/`to` window for older data.
    limit: Option<usize>,
}

/// The most points `/bars` and `/indicators` will ever return in one response,
/// and the default when a caller omits `limit`. These are PUBLIC, unauthenticated
/// routes, so an omitted limit must not let `GET /bars?symbol=…&tf=1m` against a
/// multi-year 1m series load and serialize millions of objects per request (a
/// memory-exhaustion DoS, and one the shipped chart hit normally by never sending
/// a limit). A caller wanting a specific slice passes `limit` (clamped to this) or
/// narrows with `from`/`to`; more than this in one call is not offered here.
const MAX_SERIES_POINTS: usize = 50_000;

/// The effective output cap: the caller's `limit` clamped to [`MAX_SERIES_POINTS`],
/// or that maximum when none is given. Never unbounded.
fn effective_limit(limit: Option<usize>) -> usize {
    limit.map_or(MAX_SERIES_POINTS, |n| n.min(MAX_SERIES_POINTS))
}

/// Keep at most the most recent `limit` items (the tail, since a chart wants the
/// latest data); `None` returns everything.
fn tail<T>(mut items: Vec<T>, limit: Option<usize>) -> Vec<T> {
    if let Some(n) = limit {
        if items.len() > n {
            items.drain(0..items.len() - n);
        }
    }
    items
}

fn default_tf() -> String {
    "1h".into()
}
fn default_venue() -> String {
    "coinbase".into()
}

/// `GET /bars?symbol=BTC-USD&tf=1h[&venue=&from=&to=]` — OHLC for charting.
///
/// Returns candles in the shape a charting library consumes: `time` as Unix
/// seconds (the bar's open), plus OHLCV. Bad query values are a `400` — a
/// malformed request, not a domain no.
async fn get_bars(
    State(state): State<Shared>,
    Query(q): Query<BarsQuery>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let symbol = crate::core::Symbol::new(&q.symbol).map_err(bad_request)?;
    let tf: crate::core::Timeframe = q.tf.parse().map_err(bad_request)?;
    let venue: crate::core::Venue = q.venue.parse().map_err(bad_request)?;

    let bars = load_bars_windowed(
        &state,
        &symbol,
        tf,
        venue,
        q.from.as_deref(),
        q.to.as_deref(),
    )
    .await?;

    // Cap to the most-recent N BEFORE materializing JSON, so a limitless request
    // over a huge series bounds both the work and the response (see
    // MAX_SERIES_POINTS). Trimming the bars themselves — not just the JSON —
    // keeps the allocation bounded too.
    let bars = tail(bars, Some(effective_limit(q.limit)));

    use rust_decimal::prelude::ToPrimitive;
    let candles: Vec<_> = bars
        .iter()
        .map(|b| {
            json!({
                "time": b.ts_open.timestamp(),
                "open": b.open.0.to_f64().unwrap_or(0.0),
                "high": b.high.0.to_f64().unwrap_or(0.0),
                "low": b.low.0.to_f64().unwrap_or(0.0),
                "close": b.close.0.to_f64().unwrap_or(0.0),
                "volume": b.volume.0.to_f64().unwrap_or(0.0),
            })
        })
        .collect();

    Ok(Json(json!({
        "symbol": symbol.as_str(),
        "timeframe": tf.as_str(),
        "venue": venue.as_str(),
        "bars": candles,
    })))
}

/// `GET /metrics` — the Prometheus text exposition of the money-path counters.
///
/// Authenticated (in the protected subtree). `Some` handle only when
/// `[observability].metrics` is enabled at `serve` startup; otherwise a `404`
/// so a scraper learns metrics are off rather than silently getting nothing.
async fn get_metrics(State(state): State<Shared>) -> Response {
    match &state.metrics {
        Some(handle) => (
            StatusCode::OK,
            // The Prometheus text exposition content type.
            [(
                axum::http::header::CONTENT_TYPE,
                "text/plain; version=0.0.4",
            )],
            handle.render(),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "metrics are disabled — set [observability].metrics = true",
        )
            .into_response(),
    }
}

/// `GET /quote/{symbol}` — the latest L1 quote cached for a symbol.
///
/// Public, like `/bars`: a top-of-book quote is market data, not a secret. Reads
/// the in-memory cache the feed populates. Decimals are serialized as strings
/// (exact, no float rounding), the same convention `/account` uses for money.
/// A symbol with no cached quote yet is a `404` with a small JSON error — the
/// feed simply has not seen a tick for it.
async fn get_quote(State(state): State<Shared>, Path(symbol): Path<String>) -> Response {
    let symbol = symbol.to_uppercase();
    let quote = state
        .latest_quotes
        .lock()
        .expect("quotes lock")
        .get(&symbol)
        .cloned();

    match quote {
        Some(q) => Json(json!({
            "symbol": q.symbol.as_str(),
            "ts": q.ts.to_rfc3339(),
            "bid": q.bid.0.to_string(),
            "ask": q.ask.0.to_string(),
            "bid_size": q.bid_size.0.to_string(),
            "ask_size": q.ask_size.0.to_string(),
            "mid": q.mid().0.to_string(),
            "spread": q.spread().0.to_string(),
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("no quote for {symbol} yet") })),
        )
            .into_response(),
    }
}

/// Read a symbol's bars for `venue`/`tf`, applying an optional `[from, to)` day
/// window. Shared by `/bars` and `/indicators/{kind}` so both read the identical
/// series — an indicator can never be computed over different bars than the chart
/// draws. A bad date is a client error; a read failure is internal.
async fn load_bars_windowed(
    state: &Shared,
    symbol: &crate::core::Symbol,
    tf: crate::core::Timeframe,
    venue: crate::core::Venue,
    from: Option<&str>,
    to: Option<&str>,
) -> std::result::Result<Vec<crate::core::Bar>, ApiError> {
    // Parse the window bounds first — a bad date is a client error, and doing it
    // before the (possibly cached) read means a malformed request never pays for
    // a catalogue read at all.
    let from = from.map(parse_day).transpose().map_err(bad_request)?;
    let to = to.map(parse_day).transpose().map_err(bad_request)?;

    let series = read_series_cached(state, symbol, tf, venue).await?;
    let bars = series
        .iter()
        .filter(|b| from.is_none_or(|f| b.ts_open >= f))
        .filter(|b| to.is_none_or(|t| b.ts_open < t))
        .cloned()
        .collect();
    Ok(bars)
}

/// Read a symbol's full (un-windowed) bar series for `venue`/`tf`, serving a
/// recent decode from [`BarsCache`] when one is fresh. A miss opens the catalogue
/// and caches the decoded series before returning it, so the sibling calls of a
/// single chart render — `/bars` plus its indicators — decode the Parquet once.
async fn read_series_cached(
    state: &Shared,
    symbol: &crate::core::Symbol,
    tf: crate::core::Timeframe,
    venue: crate::core::Venue,
) -> std::result::Result<Arc<Vec<crate::core::Bar>>, ApiError> {
    let key = format!("{}|{}|{}", venue.as_str(), symbol.as_str(), tf.as_str());
    if let Some(hit) = state
        .bars_cache
        .lock()
        .expect("bars cache lock")
        .get_fresh(&key, Instant::now())
    {
        return Ok(hit);
    }
    // Miss: read, decode, and cache. Two concurrent misses may both read — a
    // harmless duplicate, not a correctness problem — and the last write wins.
    let catalog = crate::data::Catalog::with_storage(&state.storage);
    let bars = Arc::new(catalog.read(venue, symbol, tf).await.map_err(internal)?);
    state.bars_cache.lock().expect("bars cache lock").insert(
        key,
        Arc::clone(&bars),
        Instant::now(),
    );
    Ok(bars)
}

/// Query for `GET /symbols`.
#[derive(Deserialize)]
struct SymbolsQuery {
    venue: Option<String>,
}

/// `GET /symbols[?venue=]` — the catalogued instruments.
///
/// Enumerated from the on-disk `Catalog` (`Catalog::series()`), collapsed to one
/// row per `(symbol, venue)` with the timeframes each has been backfilled at.
/// Public, like `/bars` — nothing here is a secret. A bad `venue` is a `400`.
async fn list_symbols(
    State(state): State<Shared>,
    Query(q): Query<SymbolsQuery>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let venue = match q.venue.as_deref() {
        Some(v) => Some(v.parse::<crate::core::Venue>().map_err(bad_request)?),
        None => None,
    };
    let catalog = crate::data::Catalog::with_storage(&state.storage);
    let symbols = crate::server::symbols::catalogue(&catalog, venue)
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "symbols": symbols })))
}

/// Query for `GET /search`.
#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    query: String,
    venue: Option<String>,
    limit: Option<usize>,
}

/// `GET /search?query=<q>[&venue=&limit=]` — type-ahead over catalogued symbols.
///
/// Case-insensitive substring match, best match first, capped at 50 (a client
/// may ask for fewer). An empty query returns the head of the catalogue so the
/// picker has something to show before the user types. Public, like `/symbols`.
async fn search_symbols(
    State(state): State<Shared>,
    Query(q): Query<SearchQuery>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let venue = match q.venue.as_deref() {
        Some(v) => Some(v.parse::<crate::core::Venue>().map_err(bad_request)?),
        None => None,
    };
    let limit = q.limit.unwrap_or(50).clamp(1, 50);
    let catalog = crate::data::Catalog::with_storage(&state.storage);
    let results = crate::server::symbols::search(&catalog, &q.query, venue, limit)
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "results": results })))
}

/// Query for `GET /indicators/{kind}`.
#[derive(Deserialize)]
struct IndicatorQuery {
    symbol: String,
    #[serde(default = "default_tf")]
    tf: String,
    #[serde(default = "default_venue")]
    venue: String,
    #[serde(default = "default_period")]
    period: usize,
    from: Option<String>,
    to: Option<String>,
    /// Cap the response to the most recent N points. The indicator still warms
    /// up over the whole series — only the returned tail is trimmed — so the
    /// values are identical to an unlimited request.
    limit: Option<usize>,
}

fn default_period() -> usize {
    20
}

/// `GET /indicators` — the indicator kinds the engine can compute.
///
/// Sourced from the SAME `udwf::registry()` the SQL window functions and the
/// script host build from, so the chart offers exactly what the backend supports
/// — nothing the engine can't reproduce. Public, like the other dashboard reads.
async fn list_indicators() -> Json<serde_json::Value> {
    let kinds: Vec<_> = crate::data::udwf::registry()
        .into_iter()
        .map(|(name, _)| json!({ "kind": name }))
        .collect();
    Json(json!({ "indicators": kinds }))
}

/// `GET /indicators/{kind}?symbol=&tf=&venue=&period=&from=&to=` — the indicator
/// series, computed by the SAME incremental implementation the engine and the SQL
/// window function use (`udwf::registry()`), over the SAME bars `/bars` returns.
/// The chart overlay therefore cannot drift from the engine — true parity, not a
/// JS re-implementation. Points begin only once the indicator has warmed up
/// (`update` returns `None` for the first `period - 1` bars).
async fn compute_indicator(
    State(state): State<Shared>,
    Path(kind): Path<String>,
    Query(q): Query<IndicatorQuery>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let symbol = crate::core::Symbol::new(&q.symbol).map_err(bad_request)?;
    let tf: crate::core::Timeframe = q.tf.parse().map_err(bad_request)?;
    let venue: crate::core::Venue = q.venue.parse().map_err(bad_request)?;
    // Bound the period BEFORE it reaches `VecDeque::with_capacity(period)`: this
    // route is a public read, so an unbounded `?period=4000000000` would ask for
    // a ~32 GB allocation whose failure is an uncatchable `abort()` — an
    // unauthenticated remote DoS. Same clamp as the backtest job and the UDWFs.
    if q.period > crate::data::indicators::MAX_INDICATOR_PERIOD {
        return Err(ApiError {
            status: StatusCode::BAD_REQUEST,
            code: "VALIDATION.INVALID_PERIOD",
            message: format!(
                "period must be <= {} (got {})",
                crate::data::indicators::MAX_INDICATOR_PERIOD,
                q.period
            ),
        });
    }
    let period = q.period.max(1);

    // Resolve the builder from the shared registry; an unknown kind is a 404.
    let builder = crate::data::udwf::registry()
        .into_iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, b)| b)
        .ok_or_else(|| {
            not_found(
                "VALIDATION.UNKNOWN_INDICATOR",
                format!("no indicator '{kind}' (see GET /indicators)"),
            )
        })?;

    let bars = load_bars_windowed(
        &state,
        &symbol,
        tf,
        venue,
        q.from.as_deref(),
        q.to.as_deref(),
    )
    .await?;

    use rust_decimal::prelude::ToPrimitive;
    let mut ind = builder(period);
    let points: Vec<_> = bars
        .iter()
        .filter_map(|b| {
            let v = ind.update(b.close.0.to_f64().unwrap_or(0.0))?;
            Some(json!({ "time": b.ts_open.timestamp(), "value": v }))
        })
        .collect();
    // Trim AFTER computing, so warmup uses the full history — but always cap the
    // returned series (default and maximum MAX_SERIES_POINTS) so this public
    // route cannot be made to serialize an unbounded response.
    let points = tail(points, Some(effective_limit(q.limit)));

    Ok(Json(json!({
        "kind": kind,
        "period": period,
        "symbol": symbol.as_str(),
        "timeframe": tf.as_str(),
        "venue": venue.as_str(),
        "points": points,
    })))
}

fn parse_day(s: &str) -> Result<chrono::DateTime<chrono::Utc>> {
    use chrono::TimeZone;
    let d = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|e| Error::Other(anyhow::anyhow!("bad date '{s}': {e}")))?;
    Ok(chrono::Utc.from_utc_datetime(&d.and_hms_opt(0, 0, 0).expect("midnight")))
}

fn internal(e: Error) -> ApiError {
    // Preserve the domain/IO code (a Catalog or RunStore failure carries one)
    // rather than flattening every 500 to "INTERNAL" — `bad_request` already
    // keeps it, and the two should behave alike.
    let code = e.code();
    // Always log the full detail server-side. The public read routes (/bars,
    // /runs, /symbols, …) call this, so the raw string must NOT reach an
    // unauthenticated client: an INTERNAL.* error wraps an io/anyhow message
    // that on an S3/GCS backend can carry bucket/key/path detail. Domain codes
    // (VENUE.*, DATA.*, …) are safe to echo — their message is a modelled
    // condition, not backend internals.
    tracing::error!(code, error = %e, "internal error serving request");
    let message = if code.starts_with("INTERNAL.") {
        "internal error — see server logs".to_string()
    } else {
        e.to_string()
    };
    ApiError {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        code,
        message,
    }
}

fn bad_request(e: Error) -> ApiError {
    ApiError {
        status: StatusCode::BAD_REQUEST,
        code: e.code(),
        message: e.to_string(),
    }
}

/// A `404` for a named resource that does not exist.
fn not_found(code: &'static str, message: String) -> ApiError {
    ApiError {
        status: StatusCode::NOT_FOUND,
        code,
        message,
    }
}

async fn list_bots(
    State(state): State<Shared>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let sup = state.supervisor.lock().unwrap_or_else(|p| p.into_inner());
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
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let sup = state.supervisor.lock().unwrap_or_else(|p| p.into_inner());
    let price = *state.last_price.lock().expect("price lock");
    Ok(Json(json!({
        "equity": sup.equity.to_string(),
        "kill_switch": sup.kill_switch,
        "allocated": sup.allocator.total_allocated().to_string(),
        // Gross exposure across every bot's real position — not a hardcoded symbol.
        "exposure": sup.gross_exposure(Price(price)).to_string(),
    })))
}

/// `GET /brokers` — the connectable brokers/accounts the system knows about.
///
/// Authenticated, like `/account` and `/plugins`: it reads plugin config and
/// reports whether each broker's credential *secrets resolve* (never a value).
/// The paper broker is always present and is the safe default; live venue
/// plugins (e.g. `coinbase`) appear with `connected`/`paper` reflecting their
/// config readiness and whether a bot on the running fleet already trades that
/// venue. Read-only — nothing here mutates or contacts a venue.
async fn list_brokers(
    State(state): State<Shared>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let store = crate::server::plugins::PluginStore::new(&state.config_dir);

    // The venues bots on the running fleet are actually trading — the "active
    // broker(s)" half of the answer, read from the shared supervisor.
    let active_venues: Vec<String> = {
        let sup = state.supervisor.lock().unwrap_or_else(|p| p.into_inner());
        let mut v: Vec<String> = sup
            .bots
            .iter()
            .map(|b| b.venue.as_str().to_string())
            .collect();
        v.sort();
        v.dedup();
        v
    };

    let secrets = state.secrets.lock().expect("secrets lock");
    let present = |name: &str| secrets.get(name).is_some();
    let views =
        crate::server::brokers::enumerate(&store, present, &active_venues).map_err(internal)?;
    let brokers: Vec<serde_json::Value> = views
        .iter()
        .map(crate::server::brokers::view_json)
        .collect();
    Ok(Json(json!({ "brokers": brokers })))
}

/// `POST /jobs { "type": "backfill", ... }` — submit a typed operation.
///
/// The whole body is handed to the job as its params; the job reads the fields
/// it needs. An unknown `type` is a client error (`400`), not a domain no —
/// there is no such operation to run.
async fn submit_job(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Json(body): Json<serde_json::Value>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::RunCommands)?;
    let kind = body.get("type").and_then(|v| v.as_str()).ok_or(ApiError {
        status: StatusCode::BAD_REQUEST,
        code: "JOB.BAD_PARAMS",
        message: "missing job \"type\"".into(),
    })?;

    let job = build_job(kind, state.data_dir.clone(), state.storage.clone()).ok_or(ApiError {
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
    Path(id): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    match state.jobs.get(&id) {
        Some(rec) => Ok(Json(rec.to_json())),
        None => Err(not_found("JOB.NOT_FOUND", format!("no such job: {id}"))),
    }
}

/// `GET /jobs` — every submitted job.
async fn list_jobs(
    State(state): State<Shared>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let jobs: Vec<_> = state.jobs.list().iter().map(|r| r.to_json()).collect();
    Ok(Json(json!({ "jobs": jobs })))
}

/// `GET /jobs/schema` — the parameter schema for every job type, so a client can
/// render a submission form for any of them from data alone rather than
/// hardcoding each job's fields. Each field carries the same shape as a plugin
/// descriptor's (`key`, `type`, `required`, `help`, `default`, enum `options`).
async fn list_job_schemas(State(state): State<Shared>) -> Json<serde_json::Value> {
    use crate::server::jobs::{build_job, JOB_KINDS};
    let jobs: Vec<_> = JOB_KINDS
        .iter()
        .filter_map(|kind| {
            build_job(kind, state.data_dir.clone(), state.storage.clone()).map(|job| {
                let fields: Vec<_> = job
                    .params()
                    .iter()
                    .map(crate::server::plugins::field_schema_json)
                    .collect();
                json!({ "type": kind, "fields": fields })
            })
        })
        .collect();
    Json(json!({ "jobs": jobs }))
}

/// `POST /signals/:name { "value": .., "ts_event"? }` — push to a webhook source.
///
/// **Authenticated**: a signal steers trading, so pushing one is a mutation, not
/// a public read like the dashboard's `/runs`. The named sink must have been
/// registered from a `--webhook-signal` config at startup — an unknown name is
/// `VALIDATION.UNKNOWN_SIGNAL`, a wrong-typed body is `DATA.BAD_SIGNAL`, both
/// client errors. `try_send` never blocks the handler: a full or closed channel
/// means the runner is not draining, reported as `503` rather than hanging.
/// (`serve` drops the receiving halves at startup when no bot names an
/// instrument, so "configured but undrained" fails on the FIRST push rather
/// than accepting a channel's worth of values into a void.) An accepted signal
/// is processed when the feed loop next drains it — on the next trade print —
/// not synchronously with this request.
async fn receive_signal(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(name): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    // Injecting a signal drives a bot's decision logic and thus its positions —
    // a money-path write, not a read. Gate it like the other run commands so a
    // read-only viewer cannot push signals into live bots.
    identity.require(crate::store::auth::Permission::RunCommands)?;
    let name = SignalName::new(&name).map_err(bad_request)?;
    // Injecting a signal steers a live bot's positions, so — like run_command and
    // put_bot_source — it must leave a who/when/what trail. Recorded by signal
    // name (never the value), before the send, so the attempt is attributable even
    // if the queue is full. Without this, position-steering via /signals is the
    // one money-path mutation absent from the audit log.
    audit(&state, &identity, "signal-inject", Some(name.as_str())).await;
    let sink = state.webhooks.get(&name).ok_or_else(|| {
        not_found(
            "VALIDATION.UNKNOWN_SIGNAL",
            format!("no webhook signal source named '{name}'"),
        )
    })?;

    let value = sink
        .source
        .parse_body(&body, chrono::Utc::now())
        .map_err(bad_request)?;

    use tokio::sync::mpsc::error::TrySendError;
    match sink.tx.try_send(value) {
        Ok(()) => Ok(Json(json!({ "signal": name.as_str(), "accepted": true }))),
        Err(TrySendError::Full(_)) => Err(ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "DATA.SINK_UNAVAILABLE",
            message: "signal queue full — the runner is not draining fast enough".into(),
        }),
        Err(TrySendError::Closed(_)) => Err(ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "DATA.SINK_UNAVAILABLE",
            message: "signal channel closed — the runner is not consuming signals".into(),
        }),
    }
}

/// `GET /commands/schema` — the actions, target selector, and options a client
/// needs to build an operator-command form; `POST /commands` applies one. The
/// fields share the shape of the plugin and job schemas.
async fn command_schema() -> Json<serde_json::Value> {
    Json(crate::server::commands::schema())
}

/// A stable fingerprint of what a command DOES — its action and selector. Used to
/// detect an idempotency key reused for a different command. `reason`, `dry_run`,
/// and the key itself are excluded: they don't change the effect.
///
/// The `bots`/`tags` selector lists are order-insensitive: `{a, b}` and `{b, a}`
/// pick the same set of bots, so a retry that merely reorders them is the SAME
/// command and must replay — not 409 as a "different command". Sorted copies make
/// the fingerprint canonical over list order while still distinguishing a
/// genuinely different target set, action, `all`, or `status`.
fn command_fingerprint(cmd: &Command) -> String {
    let mut bots = cmd.select.bots.clone();
    bots.sort();
    let mut tags = cmd.select.tags.clone();
    tags.sort();
    serde_json::to_string(&(
        &cmd.action,
        &bots,
        cmd.select.all,
        &tags,
        &cmd.select.status,
    ))
    .unwrap_or_default()
}

async fn run_command(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Json(cmd): Json<Command>,
) -> std::result::Result<Response, ApiError> {
    use crate::store::auth::Permission;
    // RBAC: the action decides the permission. flatten/kill/release are
    // safety-critical (2FA-flagged); pause/resume are ordinary run commands.
    //
    // RELEASE carries the SAME permission as kill, deliberately. Undoing an
    // emergency stop is at least as consequential as engaging one — it resumes
    // opening positions — so it must not be reachable by a strictly weaker
    // credential than the one that engaged it. It previously mapped to
    // `RunCommands`, which is not 2FA-flagged, so a token without `Kill` and
    // without an enrolled key could resume a halted fleet.
    let (perm, action_name) = match cmd.action {
        Action::Flatten => (Permission::Flatten, "flatten"),
        Action::Kill => (Permission::Kill, "kill"),
        Action::Release => (Permission::Kill, "release"),
        Action::Pause => (Permission::RunCommands, "pause"),
        Action::Resume => (Permission::RunCommands, "resume"),
    };
    // RBAC + 2FA: flatten/kill are safety-critical, so when the server has 2FA
    // configured they additionally require a valid enrolled YubiKey OTP.
    enforce(&state, &identity, perm).await?;
    // Audit who invoked it, before the mutation (and before the sync lock, since
    // the audit append is async). `dry_run` commands are recorded too.
    audit(&state, &identity, action_name, cmd.reason.as_deref()).await;

    // A timeout leaves you unsure whether a flatten applied. With a key the
    // retry is safe; without one, retrying risks a second market sell.
    //
    // Hold the supervisor lock — the command serializer — across the idempotency
    // check, the apply, AND the record. Otherwise the check and the record are
    // separate lock acquisitions bracketing the mutation, and two CONCURRENT
    // identical retries (the common case behind a timeout) both find the key
    // absent, both apply, and flatten sells twice. With the check+record under
    // this one lock, the second retry blocks here and then replays.
    let mut sup = state.supervisor.lock().unwrap_or_else(|p| p.into_inner());

    let fingerprint = command_fingerprint(&cmd);
    if let Some(key) = &cmd.idempotency_key {
        if let Some((prior_fp, prior)) = state.applied.lock().expect("lock").get(key) {
            // A key reused for a DIFFERENT command must NOT replay the original —
            // that would silently no-op the new command while returning success.
            // Reject it as a conflict so the caller fixes the key.
            if *prior_fp != fingerprint {
                return Ok((
                    StatusCode::CONFLICT,
                    Json(json!({
                        "code": "COMMAND.IDEMPOTENCY_KEY_REUSED",
                        "message": "this idempotency key was already used for a different command"
                    })),
                )
                    .into_response());
            }
            // Same command retried: replay the ORIGINAL status, not a blanket 200
            // — a mixed-outcome flatten was 207, and downgrading the retry to 200
            // reads as full success on a command that only partly (or fully) failed.
            let status = if prior.any_failed() {
                StatusCode::MULTI_STATUS
            } else {
                StatusCode::OK
            };
            return Ok((status, Json(prior.clone())).into_response());
        }
    }
    // `tags`/`status` are advertised in the schema but `resolve` doesn't honor
    // them yet. Refuse rather than silently ignore — a dropped narrowing filter
    // over-selects (e.g. flattens a paused bot).
    if cmd.select.uses_unsupported() {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "code": "COMMAND.UNSUPPORTED_SELECTOR",
                "message": "selector `tags`/`status` are not implemented yet — select by `bots` or `all`"
            })),
        )
            .into_response());
    }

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

    let fleet_size = names.len();
    let results: Vec<ItemResult> = match cmd.action {
        // GLOBAL actions — Kill/Release toggle the fleet kill switch and IGNORE the
        // selector. Both the dry-run preview and the real apply report the
        // fleet-wide effect, so a preview never understates the blast radius of the
        // two most destructive actions (the old preview mapped over the — often
        // empty — selector, so a no-selector kill previewed as "nothing affected"
        // and then halted every bot).
        Action::Kill | Action::Release => {
            let engage = matches!(cmd.action, Action::Kill);
            if !cmd.dry_run {
                sup.kill_switch = engage;
            }
            let verb = match (cmd.dry_run, engage) {
                (true, true) => "WOULD ENGAGE the kill switch",
                (true, false) => "WOULD RELEASE the kill switch",
                (false, true) => "kill switch ENGAGED",
                (false, false) => "kill switch RELEASED",
            };
            vec![ItemResult {
                bot: "<all bots>".into(),
                ok: true,
                status: Some(format!("{verb} — global, all {fleet_size} bot(s)")),
                code: None,
            }]
        }
        // PER-BOT actions: dry-run previews per selected bot; apply mutates.
        _ if cmd.dry_run => selected
            .iter()
            .map(|n| ItemResult {
                bot: n.clone(),
                ok: true,
                status: Some("WOULD_APPLY".into()),
                code: None,
            })
            .collect(),
        Action::Pause => apply_states(sup.pause(&selected), "PAUSED"),
        Action::Resume => apply_states(sup.resume(&selected), "RUNNING"),
        Action::Flatten => {
            let price = *state.last_price.lock().expect("price lock");
            let orders = sup.flatten(&selected, Price(price));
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
    };

    let result = CommandResult {
        command_id: format!("cmd_{}", uuid::Uuid::new_v4()),
        results,
        dry_run: cmd.dry_run,
    };

    // Recorded while STILL holding the supervisor lock (above), so a concurrent
    // retry — which blocks on that lock — sees the key. A dry run must NOT burn a
    // key a later real apply needs, so it records nothing.
    if !cmd.dry_run {
        if let Some(key) = cmd.idempotency_key.clone() {
            state
                .applied
                .lock()
                .expect("lock")
                .insert(key, (fingerprint.clone(), result.clone_shallow()));
        }
    }

    // 207 when ANY item failed — mixed OR fully failed. A blanket 200 hiding a
    // failed flatten (position believed closed) or an all-rejected pause/resume is
    // discovered later; the caller must inspect the per-item results either way.
    let status = if result.any_failed() {
        StatusCode::MULTI_STATUS
    } else {
        StatusCode::OK
    };
    Ok((status, Json(result)).into_response())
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
    Extension(identity): Extension<Identity>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    // Reading which secrets exist, and their fingerprints, is a manage-secrets
    // capability — not something every authenticated principal may enumerate.
    // Mirror the /users reads (which require ManageUsers): gate on the permission
    // but not 2FA, since a read taps nothing. set/remove additionally enforce()
    // the second factor because they mutate.
    identity.require(crate::store::auth::Permission::ManageSecrets)?;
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
    Extension(identity): Extension<Identity>,
    Json(body): Json<SetSecret>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    enforce(
        &state,
        &identity,
        crate::store::auth::Permission::ManageSecrets,
    )
    .await?;
    audit(&state, &identity, "secret-set", Some(&body.name)).await;
    // NOTE: this handler must never log its body. Rotation is audited by NAME
    // and fingerprint, never by value.
    //
    // Persist encrypted-at-rest first (so a crash cannot lose a just-set secret),
    // then reflect it into the in-memory store so it is live for the gate at once.
    // When no master key is configured the encrypted store is unavailable and the
    // secret is in-memory only (ephemeral) — a loud warning, not a silent
    // plaintext write.
    let persisted = match &state.config_store {
        Some(store) if store.secrets_enabled() => {
            store
                .set_secret(&body.name, &body.value)
                .await
                .map_err(internal)?;
            true
        }
        _ => {
            tracing::warn!(
                secret = %body.name,
                "QUANT_MASTER_KEY unset — secret held in memory only, not persisted at rest"
            );
            false
        }
    };
    let mut store = state.secrets.lock().expect("secrets lock");
    store.set(&body.name, &body.value);
    let fingerprint = store
        .get(&body.name)
        .map(|s| s.fingerprint())
        .unwrap_or_default();
    tracing::info!(secret = %body.name, %fingerprint, persisted, "secret rotated");
    Ok(Json(
        json!({ "name": body.name, "set": true, "persisted": persisted, "fingerprint": fingerprint }),
    ))
}

async fn remove_secret(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(name): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    enforce(
        &state,
        &identity,
        crate::store::auth::Permission::ManageSecrets,
    )
    .await?;
    audit(&state, &identity, "secret-remove", Some(&name)).await;
    // Remove from the durable store too, so a restart does not resurrect it.
    if let Some(store) = &state.config_store {
        if store.secrets_enabled() {
            store.remove_secret(&name).await.map_err(internal)?;
        }
    }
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
    Extension(identity): Extension<Identity>,
    Path(name): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    // Probing a secret reveals its fingerprint and whether it is set/plausible —
    // a manage-secrets capability, gated like list_secrets (permission, no 2FA).
    identity.require(crate::store::auth::Permission::ManageSecrets)?;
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

/// `GET /plugins` — every configurable plugin, its effective config, and which
/// secret names are bound. Never returns secret values.
async fn list_plugins(
    State(state): State<Shared>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let store = crate::server::plugins::PluginStore::new(&state.config_dir);
    let secrets = state.secrets.lock().expect("secrets lock");
    let present = |name: &str| secrets.get(name).is_some();

    let mut plugins = Vec::new();
    for desc in crate::server::plugins::registry() {
        let cfg = store.load(desc.name).map_err(internal)?;
        plugins.push(crate::server::plugins::descriptor_json(
            &desc, &cfg, present,
        ));
    }
    Ok(Json(json!({ "plugins": plugins })))
}

/// `GET /plugins/:name` — one plugin's effective config.
async fn get_plugin(
    State(state): State<Shared>,
    Path(name): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let desc =
        crate::server::plugins::resolve_descriptor(&name).ok_or_else(|| plugin_not_found(&name))?;
    let store = crate::server::plugins::PluginStore::new(&state.config_dir);
    // Config is keyed by the full instance key (`coinbase.backup`), schema by type.
    let cfg = store.load(&name).map_err(internal)?;
    let secrets = state.secrets.lock().expect("secrets lock");
    let present = |n: &str| secrets.get(n).is_some();
    Ok(Json(crate::server::plugins::descriptor_json(
        &desc, &cfg, present,
    )))
}

/// Body of `PUT /plugins/:name/config` — a partial override. Absent keys keep
/// their stored value; `config` sets non-secret fields, `secrets` binds secret
/// fields to `SecretStore` reference *names* — the caller must supply a name,
/// not the credential material (the store persists the string verbatim and
/// cannot tell the two apart; see `plugins.rs`).
#[derive(Deserialize)]
struct PluginConfigUpdate {
    enabled: Option<bool>,
    #[serde(default)]
    config: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
}

/// `PUT /plugins/:name/config` — validate and persist an override to `conf.d`.
async fn put_plugin_config(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(name): Path<String>,
    Json(body): Json<PluginConfigUpdate>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::ConfigGlobal)?;
    audit(&state, &identity, "plugin-config", Some(&name)).await;
    let desc =
        crate::server::plugins::resolve_descriptor(&name).ok_or_else(|| plugin_not_found(&name))?;

    // A bad field/type is a malformed request (400), consistent with a bad date.
    crate::server::plugins::validate(&desc, &body.config, &body.secrets).map_err(|e| ApiError {
        status: StatusCode::BAD_REQUEST,
        code: e.code,
        message: e.message,
    })?;

    let store = crate::server::plugins::PluginStore::new(&state.config_dir);
    // Keyed by the full instance key (`coinbase.backup`); schema from the type.
    let mut cfg = store.load(&name).map_err(internal)?;
    if let Some(enabled) = body.enabled {
        cfg.plugin.enabled = enabled;
    }
    for (k, v) in body.config {
        cfg.config.insert(k, v);
    }
    for (k, v) in body.secrets {
        cfg.secrets.insert(k, v);
    }
    store.save(&name, &cfg).map_err(internal)?;

    let secrets = state.secrets.lock().expect("secrets lock");
    let present = |n: &str| secrets.get(n).is_some();
    Ok(Json(crate::server::plugins::descriptor_json(
        &desc, &cfg, present,
    )))
}

/// The override store, or a `503` when `serve` started without one (the embedded
/// database failed to open — file defaults still work, overrides do not).
fn config_store(
    state: &Shared,
) -> std::result::Result<&Arc<crate::store::overrides::ConfigStore>, ApiError> {
    state.config_store.as_ref().ok_or_else(|| ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "CONFIG.STORE_UNAVAILABLE",
        message: "the plugin-config override store is not available".into(),
    })
}

/// The optional `?scope=global|user` selector on the override endpoints. Absent,
/// it defaults per the caller (see [`read_scope`] / [`write_scope`]).
#[derive(serde::Deserialize)]
struct ScopeQuery {
    scope: Option<String>,
}

/// The layer a READ should reflect. Reading is open to any authenticated caller
/// (config values carry no secret material), so this never denies — it only picks
/// a scope: an explicit selector, else the caller's own layer when they can write
/// it, else the shared global view.
fn read_scope(
    identity: &Identity,
    requested: Option<&str>,
) -> std::result::Result<Scope, ApiError> {
    use crate::store::auth::Permission;
    match requested {
        Some("global") => Ok(Scope::Global),
        Some("user") => Ok(Scope::User(identity.username.clone())),
        Some(other) => Err(bad_scope(other)),
        // Default mirrors write_scope so a form's GET and PUT agree: an admin
        // reads the global layer they edit; a plain user reads their own.
        None if identity.can(Permission::ConfigGlobal) => Ok(Scope::Global),
        None if identity.can(Permission::ConfigOwn) => Ok(Scope::User(identity.username.clone())),
        None => Ok(Scope::Global),
    }
}

/// The layer a WRITE targets, enforcing the matching permission: `global`
/// requires `ConfigGlobal`, `user` requires `ConfigOwn`. With no selector an
/// admin writes global; anyone else writes their own layer (or is denied).
fn write_scope(
    identity: &Identity,
    requested: Option<&str>,
) -> std::result::Result<Scope, ApiError> {
    use crate::store::auth::Permission;
    match requested {
        Some("global") => {
            identity.require(Permission::ConfigGlobal)?;
            Ok(Scope::Global)
        }
        Some("user") => {
            identity.require(Permission::ConfigOwn)?;
            Ok(Scope::User(identity.username.clone()))
        }
        Some(other) => Err(bad_scope(other)),
        None if identity.can(Permission::ConfigGlobal) => Ok(Scope::Global),
        None => {
            identity.require(Permission::ConfigOwn)?;
            Ok(Scope::User(identity.username.clone()))
        }
    }
}

fn bad_scope(got: &str) -> ApiError {
    ApiError {
        status: StatusCode::BAD_REQUEST,
        code: "CONFIG.BAD_SCOPE",
        message: format!("scope must be 'global' or 'user', got '{got}'"),
    }
}

/// `GET /plugins/:name/override` — the EFFECTIVE config for `quant plugin config`
/// to edit: file defaults ⊕ global override, plus the caller's own override when
/// their scope is `user` (the default for a user who can write their own layer).
/// serve owns the embedded database; the form reaches it here rather than opening
/// it directly.
async fn get_plugin_override(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(name): Path<String>,
    Query(q): Query<ScopeQuery>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    // `name` may be an instance key (`coinbase.backup`); the schema resolves from
    // its type, while config is keyed by the full instance key.
    valid_name_or_400(&name)?;
    let _desc =
        crate::server::plugins::resolve_descriptor(&name).ok_or_else(|| plugin_not_found(&name))?;
    // The user layer only applies when reading the user scope; the global view
    // is file ⊕ global.
    let user = match read_scope(&identity, q.scope.as_deref())? {
        Scope::Global => None,
        Scope::User(u) => Some(u),
    };
    let cfg = config_store(&state)?
        .load_effective(&name, user.as_deref())
        .await
        .map_err(internal)?;
    // The raw effective PluginConfig (enabled + config + secret refs). The form
    // already holds the schema locally, so it needs only the current values.
    let json = serde_json::to_value(&cfg)
        .map_err(|e| internal(Error::Other(anyhow::anyhow!("serialize config: {e}"))))?;
    Ok(Json(json))
}

/// `PUT /plugins/:name/override` — validate the body against the schema and store
/// it as the plugin's override in SurrealDB. The file default is never rewritten,
/// so it stays the recoverable baseline. The override is REPLACED by the body (a
/// full snapshot from the form), so omitting a field falls back to the file
/// default rather than pinning a stale override value.
async fn put_plugin_override(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(name): Path<String>,
    Query(q): Query<ScopeQuery>,
    Json(body): Json<PluginConfigUpdate>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    // The layer to write: an admin (ConfigGlobal) writes the deployment-wide
    // global override; anyone else (ConfigOwn) writes their own personal layer.
    // An explicit ?scope= selects and enforces the matching permission.
    let scope = write_scope(&identity, q.scope.as_deref())?;
    audit(
        &state,
        &identity,
        "plugin-override",
        Some(&format!("{name} ({scope})")),
    )
    .await;
    // Instance key → validate against the TYPE's schema, store under the full key.
    valid_name_or_400(&name)?;
    let desc =
        crate::server::plugins::resolve_descriptor(&name).ok_or_else(|| plugin_not_found(&name))?;
    crate::server::plugins::validate(&desc, &body.config, &body.secrets).map_err(|e| ApiError {
        status: StatusCode::BAD_REQUEST,
        code: e.code,
        message: e.message,
    })?;
    // Store an override LAYER: `enabled` stays optional (None = inherit), so a
    // user editing only a field never re-enables a plugin a lower layer disabled.
    let over = crate::store::overrides::Override {
        enabled: body.enabled,
        config: body.config,
        secrets: body.secrets,
    };
    config_store(&state)?
        .save_override(&scope, &name, &over)
        .await
        .map_err(internal)?;
    // Echo the saved layer back (enabled shown as its effective default).
    let cfg = crate::server::plugins::PluginConfig {
        plugin: crate::server::plugins::PluginSection {
            enabled: over.enabled.unwrap_or(true),
        },
        config: over.config,
        secrets: over.secrets,
    };
    let secrets = state.secrets.lock().expect("secrets lock");
    let present = |n: &str| secrets.get(n).is_some();
    Ok(Json(crate::server::plugins::descriptor_json(
        &desc, &cfg, present,
    )))
}

/// A `400` for a plugin/instance name outside the allowlist — caught before the
/// store so a bad name (e.g. one with a `:`) never produces a write-only override
/// the read path then rejects.
fn valid_name_or_400(name: &str) -> std::result::Result<(), ApiError> {
    if crate::server::plugins::valid_plugin_name(name) {
        Ok(())
    } else {
        Err(ApiError {
            status: StatusCode::BAD_REQUEST,
            code: "CONFIG.BAD_NAME",
            message: format!("invalid plugin/instance name '{name}'"),
        })
    }
}

// --- entity database (/entity/*) ---------------------------------------------
//
// The meta-schema store: types (schemas), records, and `feeds`-style
// relationships — the surface the auto-CRUD UI renders from, and the desired
// state the dataflow watcher reconciles. Reads need `Read`; writes are
// `ConfigGlobal` (editing records RESHAPES the running DAG) and audited.

/// The entity store, or a 503 when `serve` could not open it.
fn entity_store(
    state: &Shared,
) -> std::result::Result<Arc<crate::store::entity::EntityStore>, ApiError> {
    state.entity_store.clone().ok_or(ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "ENTITY.UNAVAILABLE",
        message: "the entity store is not available on this server".into(),
    })
}

/// Map an entity-store error onto the API: the store's own `ENTITY.*` codes
/// become 404 (not found) or 400 (validation); anything else is a 500.
fn entity_err(e: Error) -> ApiError {
    let msg = e.to_string();
    let code_of = |m: &str| {
        m.split_whitespace()
            .find(|w| w.starts_with("ENTITY."))
            .map(|w| w.trim_end_matches(':').to_string())
    };
    if msg.contains("ENTITY.NOT_FOUND") || msg.contains("ENTITY.UNKNOWN_TYPE") {
        ApiError {
            status: StatusCode::NOT_FOUND,
            code: "ENTITY.NOT_FOUND",
            message: msg,
        }
    } else if let Some(_code) = code_of(&msg) {
        ApiError {
            status: StatusCode::BAD_REQUEST,
            code: "ENTITY.INVALID",
            message: msg,
        }
    } else {
        internal(e)
    }
}

#[derive(serde::Deserialize)]
struct RelateBody {
    from: String,
    edge: String,
    to: String,
}

async fn list_entity_types(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::Read)?;
    let store = entity_store(&state)?;
    let types = store.list_types().await.map_err(entity_err)?;
    Ok(Json(serde_json::json!({ "types": types })))
}

async fn get_entity_type(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(name): Path<String>,
) -> std::result::Result<Json<crate::store::entity::TypeDef>, ApiError> {
    identity.require(crate::store::auth::Permission::Read)?;
    let store = entity_store(&state)?;
    store
        .get_type(&name)
        .await
        .map_err(entity_err)?
        .map(Json)
        .ok_or(ApiError {
            status: StatusCode::NOT_FOUND,
            code: "ENTITY.NOT_FOUND",
            message: format!("no such type '{name}'"),
        })
}

async fn put_entity_type(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(name): Path<String>,
    Json(mut def): Json<crate::store::entity::TypeDef>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::ConfigGlobal)?;
    audit(&state, &identity, "entity-type-put", Some(&name)).await;
    // The path names the type; a mismatched body name would write elsewhere.
    def.name = name;
    let store = entity_store(&state)?;
    store.define_type(&def).await.map_err(entity_err)?;
    Ok(Json(serde_json::json!({ "defined": def.name })))
}

async fn delete_entity_type(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(name): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::ConfigGlobal)?;
    audit(&state, &identity, "entity-type-delete", Some(&name)).await;
    let store = entity_store(&state)?;
    // Deleting a type with live records would strand them schema-less.
    let count = store.count_entities(&name).await.map_err(entity_err)?;
    if count > 0 {
        return Err(ApiError {
            status: StatusCode::CONFLICT,
            code: "ENTITY.IN_USE",
            message: format!("type '{name}' still has {count} record(s)"),
        });
    }
    store.delete_type(&name).await.map_err(entity_err)?;
    Ok(Json(serde_json::json!({ "deleted": name })))
}

async fn list_entities_of(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(type_name): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::Read)?;
    let store = entity_store(&state)?;
    let entities = store.list_entities(&type_name).await.map_err(entity_err)?;
    Ok(Json(serde_json::json!({ "entities": entities })))
}

async fn create_entity_of(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(type_name): Path<String>,
    Json(props): Json<std::collections::BTreeMap<String, serde_json::Value>>,
) -> std::result::Result<Json<crate::store::entity::Entity>, ApiError> {
    identity.require(crate::store::auth::Permission::ConfigGlobal)?;
    audit(&state, &identity, "entity-create", Some(&type_name)).await;
    let store = entity_store(&state)?;
    let ent = store
        .create_entity(&type_name, props)
        .await
        .map_err(entity_err)?;
    Ok(Json(ent))
}

async fn get_entity_record(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(id): Path<String>,
) -> std::result::Result<Json<crate::store::entity::Entity>, ApiError> {
    identity.require(crate::store::auth::Permission::Read)?;
    let store = entity_store(&state)?;
    store
        .get_entity(&id)
        .await
        .map_err(entity_err)?
        .map(Json)
        .ok_or(ApiError {
            status: StatusCode::NOT_FOUND,
            code: "ENTITY.NOT_FOUND",
            message: format!("no such record '{id}'"),
        })
}

async fn put_entity_record(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(id): Path<String>,
    Json(props): Json<std::collections::BTreeMap<String, serde_json::Value>>,
) -> std::result::Result<Json<crate::store::entity::Entity>, ApiError> {
    identity.require(crate::store::auth::Permission::ConfigGlobal)?;
    audit(&state, &identity, "entity-update", Some(&id)).await;
    let store = entity_store(&state)?;
    let ent = store.update_entity(&id, props).await.map_err(entity_err)?;
    Ok(Json(ent))
}

async fn delete_entity_record(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(id): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::ConfigGlobal)?;
    audit(&state, &identity, "entity-delete", Some(&id)).await;
    let store = entity_store(&state)?;
    store.delete_entity(&id).await.map_err(entity_err)?;
    Ok(Json(serde_json::json!({ "deleted": id })))
}

async fn list_entity_related(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path((id, edge)): Path<(String, String)>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::Read)?;
    let store = entity_store(&state)?;
    let related = store.list_related(&id, &edge).await.map_err(entity_err)?;
    Ok(Json(serde_json::json!({ "related": related })))
}

async fn create_entity_relation(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Json(body): Json<RelateBody>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::ConfigGlobal)?;
    audit(&state, &identity, "entity-relate", Some(&body.edge)).await;
    let store = entity_store(&state)?;
    store
        .relate(&body.from, &body.edge, &body.to)
        .await
        .map_err(entity_err)?;
    Ok(Json(serde_json::json!({ "related": true })))
}

async fn delete_entity_relation(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Json(body): Json<RelateBody>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::ConfigGlobal)?;
    audit(&state, &identity, "entity-unrelate", Some(&body.edge)).await;
    let store = entity_store(&state)?;
    store
        .unrelate(&body.from, &body.edge, &body.to)
        .await
        .map_err(entity_err)?;
    Ok(Json(serde_json::json!({ "related": false })))
}

fn plugin_not_found(name: &str) -> ApiError {
    ApiError {
        status: StatusCode::NOT_FOUND,
        code: "PLUGIN.NOT_FOUND",
        message: format!("no such plugin: {name}"),
    }
}

fn bot_not_found(name: &str) -> ApiError {
    ApiError {
        status: StatusCode::NOT_FOUND,
        code: "COMMAND.NO_MATCH",
        message: format!("no such bot: {name}"),
    }
}

/// `GET /bots/:name/source` — a scripted bot's editable source.
///
/// A compiled-in Rust bot has no source; that is a `200` with `source: null`,
/// not a 404 — the bot exists, it just is not editable.
async fn get_bot_source(
    State(state): State<Shared>,
    Path(name): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let sup = state.supervisor.lock().unwrap_or_else(|p| p.into_inner());
    let bot = sup.get(&name).ok_or_else(|| bot_not_found(&name))?;
    Ok(Json(json!({
        "name": name,
        "source": bot.source(),
        "scripted": bot.source().is_some(),
    })))
}

/// Body of `PUT /bots/:name/source`.
#[derive(serde::Deserialize)]
struct SourceUpdate {
    source: String,
}

/// `PUT /bots/:name/source { "source": "..." }` — hot-reload a scripted bot.
///
/// The new source is compiled and validated exactly as at deploy. A syntax
/// error, or a change to the deploy-time contract (instrument / signal
/// subscriptions), is a domain `no` — `200` with a `{reloaded:false, code,
/// message}` body — and the running script is left untouched. On success the
/// decision logic is swapped in place; the bot keeps its position and state, and
/// the response returns its (possibly changed) action list. A compiled-in Rust
/// bot is not scripted, so a `PUT` against it is refused the same way.
async fn put_bot_source(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path(name): Path<String>,
    Json(body): Json<SourceUpdate>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::RunCommands)?;
    audit(&state, &identity, "bot-source", Some(&name)).await;
    let mut sup = state.supervisor.lock().unwrap_or_else(|p| p.into_inner());
    if sup.get(&name).is_none() {
        return Err(bot_not_found(&name));
    }
    match sup.reload_bot(&name, &body.source) {
        Ok(()) => {
            let bot = sup
                .get(&name)
                .expect("bot present immediately after reload");
            Ok(Json(json!({
                "name": name,
                "reloaded": true,
                "actions": bot.actions(),
            })))
        }
        Err(e) => Ok(Json(json!({
            "name": name,
            "reloaded": false,
            "code": e.code(),
            "message": e.to_string(),
        }))),
    }
}

/// `GET /bots/:name/actions` — the custom actions a scripted bot exposes.
async fn get_bot_actions(
    State(state): State<Shared>,
    Path(name): Path<String>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let sup = state.supervisor.lock().unwrap_or_else(|p| p.into_inner());
    let bot = sup.get(&name).ok_or_else(|| bot_not_found(&name))?;
    Ok(Json(json!({ "name": name, "actions": bot.actions() })))
}

/// Optional body of `POST /bots/:name/actions/:action`: `{ "args": <any> }`.
/// Absent for a bare trigger; a one-arg action reads it as a map.
#[derive(serde::Deserialize, Default)]
struct ActionArgs {
    #[serde(default)]
    args: serde_json::Value,
}

/// `POST /bots/:name/actions/:action` — invoke a custom action, optionally with
/// a `{ "args": ... }` body handed to a one-arg `action_<name>(args)`.
///
/// The action runs in the script sandbox and returns a value; it cannot place
/// an order (sizing and risk are unbypassable). A failing or unknown action is
/// a domain `no` — `200` with a `{code, message}` body — not a transport error.
async fn run_bot_action(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    Path((name, action)): Path<(String, String)>,
    body: Option<Json<ActionArgs>>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    identity.require(crate::store::auth::Permission::RunCommands)?;
    // A custom action runs script code that can publish signals other bots read,
    // so it is a bot mutation, not a read — audit it (by bot/action, never the
    // args) like the other RunCommands operations. Before the sync supervisor
    // lock, since the audit append is async.
    audit(
        &state,
        &identity,
        "bot-action",
        Some(&format!("{name}/{action}")),
    )
    .await;
    let args = body.map(|b| b.0.args).unwrap_or(serde_json::Value::Null);
    let mut sup = state.supervisor.lock().unwrap_or_else(|p| p.into_inner());
    if sup.get(&name).is_none() {
        return Err(bot_not_found(&name));
    }
    match sup.run_action(&name, &action, &args) {
        Ok(result) => Ok(Json(
            json!({ "name": name, "action": action, "result": result }),
        )),
        Err(e) => Ok(Json(json!({
            "name": name,
            "action": action,
            "code": e.code(),
            "message": e.to_string(),
        }))),
    }
}

/// Bind and serve.
///
/// Refuses a non-loopback bind without TLS: secrets over plain HTTP are
/// plaintext on the wire, and this is the one mistake that cannot be undone
/// after the fact.
///
/// `tls_configured` is the seam for future in-process TLS; it is always `false`
/// today (no TLS termination is built), so the only accepted public exposure is
/// a loopback bind behind a TLS-terminating reverse proxy.
///
/// `session`, when set, publishes a local session file (endpoint + named-admin
/// token) once the real bound address is known, so a same-host client
/// auto-discovers this server. The file is removed on graceful shutdown so a dead
/// server leaves no live-looking token behind.
pub async fn serve(
    state: Shared,
    addr: SocketAddr,
    tls_configured: bool,
    session: Option<crate::paths::SessionPublish>,
) -> Result<()> {
    if !addr.ip().is_loopback() && !tls_configured {
        return Err(Error::Other(anyhow::anyhow!(
            "refusing to bind {addr} without TLS — this API manages credentials, and \
             plaintext HTTP would expose them on the wire. In-process TLS is not built \
             yet: bind 127.0.0.1 (the default) and put a TLS-terminating reverse proxy \
             in front to expose it publicly. See docs/operate/config.md."
        )));
    }

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| Error::Other(e.into()))?;
    // The real bound address — resolves a `:0` ephemeral port to its actual value
    // so the published URL is dialable.
    let local = listener.local_addr().map_err(|e| Error::Other(e.into()))?;
    tracing::info!(addr = %local, "control plane listening");

    // Publish the session AFTER binding (URL is now accurate). The scheme is
    // http: in-process TLS is not built, so exposure is loopback-only.
    if let Some(pub_) = &session {
        let s = crate::paths::Session {
            url: format!("http://{local}"),
            token: pub_.token.clone(),
        };
        if let Err(e) = s.write(&pub_.path) {
            tracing::warn!("could not publish session file {:?}: {e}", pub_.path);
        } else {
            println!(
                "  session · published to {} (clients auto-discover)",
                pub_.path.display()
            );
        }
    }

    // Graceful shutdown waits for in-flight requests — but `/events` is an
    // INFINITE SSE stream, so a single connected client (a console, a browser
    // tab) would make Ctrl-C hang forever. Bound the wait: give real requests a
    // moment to finish, then stop regardless and let the long-lived streams be
    // dropped. A server that cannot be stopped is worse than one that drops a
    // stream on the way out.
    let (sig_tx, mut sig_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = sig_tx.send(true);
    });
    let mut grace_rx = sig_rx.clone();
    let serving = axum::serve(listener, router(state)).with_graceful_shutdown(async move {
        let _ = sig_rx.changed().await;
        println!("\n  shutting down…");
    });
    let result = tokio::select! {
        r = serving => r.map_err(|e| Error::Other(e.into())),
        _ = async {
            let _ = grace_rx.changed().await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => {
            tracing::warn!(
                grace_s = SHUTDOWN_GRACE.as_secs(),
                "SHUTDOWN.FORCED: in-flight connections did not finish (a live SSE \
                 stream never does) — stopping anyway"
            );
            Ok(())
        }
    };

    // Tear down the published session so a stopped server does not advertise a
    // token that no longer authenticates anywhere.
    if let Some(pub_) = &session {
        crate::paths::Session::remove(&pub_.path);
    }
    result
}

/// How long a stopping server waits for in-flight requests before dropping
/// what is left. Long enough for a normal request to finish, short enough that
/// an operator's Ctrl-C is never mistaken for a hang.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Resolve when the OS asks the server to stop, so `with_graceful_shutdown` can
/// run the session-file cleanup on the way out. Catches Ctrl-C everywhere and,
/// on Unix, also SIGTERM (how systemd and `kill` stop a daemon) — otherwise a
/// service-managed server would leave a stale session token behind.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    {
        let mut term =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(s) => s,
                Err(_) => return ctrl_c.await,
            };
        tokio::select! {
            _ = ctrl_c => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        ctrl_c.await;
    }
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

    fn command_result(id: &str) -> CommandResult {
        CommandResult {
            command_id: id.into(),
            results: vec![],
            dry_run: false,
        }
    }

    #[test]
    fn applied_evicts_oldest_keys_over_the_cap() {
        let mut applied = Applied::default();
        for i in 0..Applied::CAP {
            applied.insert(
                format!("key_{i:06}"),
                (format!("fp_{i}"), command_result("c")),
            );
        }
        assert_eq!(applied.map.len(), Applied::CAP);
        assert!(
            applied.get("key_000000").is_some(),
            "still at cap, none dropped"
        );

        // One past the cap evicts the oldest key, keeps the newest, stays bounded.
        applied.insert("key_newest".into(), ("fp".into(), command_result("c")));
        assert_eq!(applied.map.len(), Applied::CAP);
        assert!(applied.get("key_000000").is_none(), "oldest key evicted");
        assert!(applied.get("key_newest").is_some(), "newest key retained");
        assert_eq!(
            applied.order.len(),
            applied.map.len(),
            "order stays in sync"
        );
    }

    #[test]
    fn bars_cache_serves_within_ttl_and_misses_after() {
        let t0 = Instant::now();
        let mut cache = BarsCache::default();
        cache.insert("v|s|1m".into(), Arc::new(vec![]), t0);
        assert!(cache.get_fresh("v|s|1m", t0).is_some(), "fresh immediately");
        assert!(
            cache
                .get_fresh("v|s|1m", t0 + BarsCache::TTL - Duration::from_millis(1))
                .is_some(),
            "fresh just inside the TTL"
        );
        assert!(
            cache.get_fresh("v|s|1m", t0 + BarsCache::TTL).is_none(),
            "stale at exactly the TTL (strict <)"
        );
        assert!(
            cache.get_fresh("absent", t0).is_none(),
            "unknown key misses"
        );
    }

    #[test]
    fn bars_cache_evicts_oldest_over_cap_and_refreshes_in_place() {
        let t0 = Instant::now();
        let mut cache = BarsCache::default();
        for i in 0..BarsCache::CAP {
            cache.insert(format!("k{i}"), Arc::new(vec![]), t0);
        }
        assert_eq!(cache.entries.len(), BarsCache::CAP);

        cache.insert("k_new".into(), Arc::new(vec![]), t0);
        assert_eq!(cache.entries.len(), BarsCache::CAP, "stays bounded");
        assert!(cache.get_fresh("k0", t0).is_none(), "oldest evicted");
        assert!(cache.get_fresh("k_new", t0).is_some(), "newest retained");

        // Refreshing an existing key must not duplicate its order entry.
        cache.insert(
            "k_new".into(),
            Arc::new(vec![]),
            t0 + Duration::from_secs(1),
        );
        assert_eq!(
            cache.order.len(),
            cache.entries.len(),
            "order stays in sync"
        );
    }

    #[test]
    fn applied_reinsert_updates_in_place_without_growing_order() {
        let mut applied = Applied::default();
        applied.insert("k".into(), ("fp1".into(), command_result("first")));
        applied.insert("k".into(), ("fp2".into(), command_result("second")));
        assert_eq!(applied.map.len(), 1);
        assert_eq!(
            applied.order.len(),
            1,
            "a re-insert does not duplicate the key"
        );
        assert_eq!(applied.get("k").unwrap().0, "fp2", "value updated in place");
    }

    fn state() -> Shared {
        state_with_token("test-token")
    }

    fn state_with_token(token: &str) -> Shared {
        build_state(token, None, None)
    }

    fn build_state(
        token: &str,
        yubico: Option<Arc<crate::server::yubico::Yubico>>,
        auth: Option<Arc<crate::store::auth::AuthStore>>,
    ) -> Shared {
        Arc::new(AppState {
            supervisor: Arc::new(Mutex::new(Supervisor::new(Decimal::from(100_000)))),
            secrets: Mutex::new(SecretStore::new()),
            token: token.into(),
            applied: Mutex::new(Default::default()),
            bars_cache: Mutex::new(BarsCache::default()),
            last_price: Arc::new(Mutex::new(Decimal::from(42_000))),
            latest_quotes: Arc::new(Mutex::new(std::collections::HashMap::new())),
            jobs: Jobs::new(),
            data_dir: std::env::temp_dir(),
            storage: crate::data::Storage::local(&std::env::temp_dir()).unwrap(),
            config_dir: std::env::temp_dir(),
            config_store: None,
            entity_store: None,
            auth,
            jwt: None,
            yubico,
            webhooks: HashMap::new(),
            events: tokio::sync::broadcast::channel(16).0,
            metrics: None,
        })
    }

    /// A state wired to a fresh entity store (SurrealKv in a tempdir), for the
    /// /entity/* tests. The tempdir guard keeps the DB alive for the test.
    async fn state_with_entity() -> (tempfile::TempDir, Shared) {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::entity::EntityStore::open(dir.path().join("db"))
            .await
            .unwrap();
        let mut app = build_state("test-token", None, None);
        Arc::get_mut(&mut app).unwrap().entity_store = Some(Arc::new(store));
        (dir, app)
    }

    /// A read-only caller — every permission check beyond Read must 403.
    fn reader() -> Identity {
        Identity {
            username: "reader".into(),
            permissions: [crate::store::auth::Permission::Read].into_iter().collect(),
            yubikeys: Vec::new(),
            otp: None,
            is_bootstrap: false,
        }
    }

    /// The /entity surface end to end: define a type, create a record, read it
    /// back, relate two records, list the relation — the API the auto-CRUD UI
    /// renders from.
    #[tokio::test]
    async fn the_entity_api_round_trips_types_records_and_relations() {
        use crate::store::entity::{
            Cardinality, EntityKind, PropDef, PropType, RelationDef, TypeDef,
        };
        let (_dir, s) = state_with_entity().await;
        let admin = Identity::bootstrap;

        // Define two types, one with a relation to the other.
        let person = TypeDef {
            name: "ignored-path-wins".into(),
            kind: EntityKind::Person,
            properties: vec![PropDef {
                key: "name".into(),
                label: "Name".into(),
                ptype: PropType::Text,
                required: true,
            }],
            relations: vec![],
        };
        let _ = put_entity_type(
            State(s.clone()),
            Extension(admin()),
            Path("trader".into()),
            Json(person),
        )
        .await
        .unwrap();
        let desk = TypeDef {
            name: "desk".into(),
            kind: EntityKind::Group,
            properties: vec![],
            relations: vec![RelationDef {
                edge: "employs".into(),
                target_type: "trader".into(),
                cardinality: Cardinality::Many,
            }],
        };
        let _ = put_entity_type(
            State(s.clone()),
            Extension(admin()),
            Path("desk".into()),
            Json(desk),
        )
        .await
        .unwrap();

        // The path named the first type — not the body.
        let got = get_entity_type(State(s.clone()), Extension(admin()), Path("trader".into()))
            .await
            .unwrap();
        assert_eq!(got.0.name, "trader");

        // Create + read a record.
        let ada = create_entity_of(
            State(s.clone()),
            Extension(admin()),
            Path("trader".into()),
            Json([("name".to_string(), serde_json::json!("Ada"))].into()),
        )
        .await
        .unwrap();
        let fetched =
            get_entity_record(State(s.clone()), Extension(admin()), Path(ada.0.id.clone()))
                .await
                .unwrap();
        assert_eq!(fetched.0.props["name"], serde_json::json!("Ada"));

        // Relate and list.
        let d = create_entity_of(
            State(s.clone()),
            Extension(admin()),
            Path("desk".into()),
            Json(Default::default()),
        )
        .await
        .unwrap();
        let _ = create_entity_relation(
            State(s.clone()),
            Extension(admin()),
            Json(RelateBody {
                from: d.0.id.clone(),
                edge: "employs".into(),
                to: ada.0.id.clone(),
            }),
        )
        .await
        .unwrap();
        let related = list_entity_related(
            State(s.clone()),
            Extension(admin()),
            Path((d.0.id.clone(), "employs".into())),
        )
        .await
        .unwrap();
        assert_eq!(related.0["related"].as_array().unwrap().len(), 1);

        // Deleting a type with records is a 409, not a silent strand.
        let err = delete_entity_type(State(s.clone()), Extension(admin()), Path("trader".into()))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::CONFLICT);
    }

    /// Writes need ConfigGlobal; a Read-only caller is refused with a 403 and
    /// nothing is written.
    #[tokio::test]
    async fn entity_writes_require_config_global() {
        use crate::store::entity::{EntityKind, TypeDef};
        let (_dir, s) = state_with_entity().await;
        let def = TypeDef {
            name: "x".into(),
            kind: EntityKind::Thing,
            properties: vec![],
            relations: vec![],
        };
        let err = put_entity_type(
            State(s.clone()),
            Extension(reader()),
            Path("x".into()),
            Json(def),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        // Reads still work for the reader.
        let list = list_entity_types(State(s.clone()), Extension(reader()))
            .await
            .unwrap();
        assert_eq!(
            list.0["types"].as_array().unwrap().len(),
            0,
            "nothing written"
        );
    }

    /// A server without the store answers 503, not a panic.
    #[tokio::test]
    async fn entity_routes_503_without_a_store() {
        let s = state();
        let err = list_entity_types(State(s), Extension(Identity::bootstrap()))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
    }

    /// A state wired to a fresh in-memory auth store, for the user/group admin
    /// endpoint tests. The store seeds the built-in groups but no users.
    async fn state_with_auth() -> (Arc<crate::store::auth::AuthStore>, Shared) {
        let auth = Arc::new(
            crate::store::auth::AuthStore::in_memory("test-pepper")
                .await
                .unwrap(),
        );
        let s = build_state("test-token", None, Some(auth.clone()));
        (auth, s)
    }

    #[tokio::test]
    async fn the_break_glass_token_authenticates_as_bootstrap_admin() {
        // With no auth store configured, QUANT_TOKEN resolves to an all-permission
        // bootstrap identity — the non-breaking, no-lockout path.
        let id = authenticate(&state(), "test-token").await.expect("valid");
        assert_eq!(id.username, "bootstrap");
        assert!(id.can(crate::store::auth::Permission::Kill));
        assert!(id.can(crate::store::auth::Permission::ManageUsers));
    }

    /// An idempotency key reused for a DIFFERENT command is a 409 conflict — it
    /// must not silently replay the original's result (which would no-op the new
    /// command while reading as success). The SAME command retried still replays.
    #[tokio::test]
    async fn a_reused_idempotency_key_for_a_different_command_conflicts() {
        use crate::server::commands::Selector;
        let s = state();
        let cmd = |action: Action| Command {
            action,
            select: Selector::default(),
            reason: None,
            idempotency_key: Some("K1".into()),
            dry_run: false,
        };

        // First Kill with key K1 records the fingerprint (Kill/Release need no
        // selector match, so they always record).
        let r1 = run_command(
            State(s.clone()),
            Extension(Identity::bootstrap()),
            Json(cmd(Action::Kill)),
        )
        .await
        .unwrap();
        assert!(r1.status().is_success());

        // Reuse K1 for Release (a different command) -> 409, and the kill switch
        // stays engaged (the new command did NOT apply).
        let r2 = run_command(
            State(s.clone()),
            Extension(Identity::bootstrap()),
            Json(cmd(Action::Release)),
        )
        .await
        .unwrap();
        assert_eq!(r2.status(), StatusCode::CONFLICT);
        assert!(
            s.supervisor.lock().unwrap().kill_switch,
            "release must not have applied"
        );

        // Reuse K1 for the SAME command (Kill) -> replays as success, no conflict.
        let r3 = run_command(
            State(s),
            Extension(Identity::bootstrap()),
            Json(cmd(Action::Kill)),
        )
        .await
        .unwrap();
        assert!(r3.status().is_success());
    }

    /// A dry-run Kill/Release must preview its GLOBAL blast radius — Kill toggles
    /// the fleet kill switch and ignores the selector, so a no-selector Kill
    /// preview must NOT read as an empty "nothing affected" list (which then
    /// halts every bot on a real apply). It reports one global result and does not
    /// engage the switch.
    #[tokio::test]
    async fn a_dry_run_kill_previews_the_global_blast_radius() {
        use crate::server::commands::Selector;
        use axum::body::to_bytes;
        let s = state();
        let cmd = Command {
            action: Action::Kill,
            select: Selector::default(), // no selector
            reason: None,
            idempotency_key: None,
            dry_run: true,
        };
        let resp = run_command(
            State(s.clone()),
            Extension(Identity::bootstrap()),
            Json(cmd),
        )
        .await
        .unwrap();
        assert!(resp.status().is_success());
        assert!(
            !s.supervisor.lock().unwrap().kill_switch,
            "a dry run must not engage the switch"
        );

        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let results = v["results"].as_array().expect("results array");
        assert_eq!(
            results.len(),
            1,
            "a global kill previews one fleet-wide result, not an empty list"
        );
        assert_eq!(results[0]["bot"], "<all bots>");
        let status = results[0]["status"].as_str().unwrap();
        assert!(
            status.contains("global") && status.contains("WOULD ENGAGE"),
            "the preview must name the global effect, got {status}"
        );
    }

    /// The same command whose selector lists are merely REORDERED is the same
    /// command — a reordered idempotent retry must replay, not 409. `{a,b}` and
    /// `{b,a}` select the same bots, so `command_fingerprint` is canonical over
    /// list order.
    #[test]
    fn a_reordered_selector_is_the_same_command_fingerprint() {
        use crate::server::commands::Selector;
        let cmd = |bots: &[&str], tags: &[&str]| Command {
            action: Action::Flatten,
            select: Selector {
                bots: bots.iter().map(|s| s.to_string()).collect(),
                all: false,
                tags: tags.iter().map(|s| s.to_string()).collect(),
                status: None,
            },
            reason: None,
            idempotency_key: Some("K1".into()),
            dry_run: false,
        };
        // Reordered bots/tags -> identical fingerprint (same command).
        assert_eq!(
            command_fingerprint(&cmd(&["a", "b"], &["x", "y"])),
            command_fingerprint(&cmd(&["b", "a"], &["y", "x"])),
        );
        // A genuinely different target set -> different fingerprint (real conflict).
        assert_ne!(
            command_fingerprint(&cmd(&["a", "b"], &[])),
            command_fingerprint(&cmd(&["a", "c"], &[])),
        );
    }

    #[tokio::test]
    async fn a_wrong_or_missing_token_is_refused() {
        let s = state();
        assert!(authenticate(&s, "wrong").await.is_none());
        assert!(authenticate(&s, "").await.is_none());
        assert_eq!(bearer_of(&HeaderMap::new()), "", "no header, no credential");
    }

    #[test]
    fn a_token_without_the_bearer_prefix_yields_no_credential() {
        let mut h = HeaderMap::new();
        h.insert("authorization", "test-token".parse().unwrap());
        assert_eq!(bearer_of(&h), "", "a non-Bearer header is not a credential");
    }

    /// An empty configured token must NEVER authorize — otherwise a request with
    /// no header (also empty) would compare equal and pass, silently opening the
    /// control plane. Guards against the empty-`QUANT_TOKEN` misconfiguration.
    #[tokio::test]
    async fn an_empty_token_authorizes_no_one() {
        let s = state_with_token("");
        assert!(authenticate(&s, "").await.is_none(), "empty bearer");
        assert!(authenticate(&s, "anything").await.is_none(), "any bearer");
    }

    /// With a real auth store + JWT configured, both an opaque API token and a JWT
    /// session token resolve to the same user with their fresh RBAC permissions.
    #[tokio::test]
    async fn jwt_and_api_token_both_resolve_to_the_user() {
        use crate::store::auth::{AuthStore, Permission};
        let auth = AuthStore::in_memory(b"pep".to_vec()).await.unwrap();
        auth.create_user(chrono::Utc::now(), "alice", "api-tok", &["operators"])
            .await
            .unwrap();
        let auth = Arc::new(auth);
        let jwt = Arc::new(crate::server::jwt::Jwt::new(b"jwt-secret", 3600));

        let base = state_with_token("test-token");
        let s: Shared = Arc::new(AppState {
            supervisor: base.supervisor.clone(),
            secrets: Mutex::new(SecretStore::new()),
            token: "test-token".into(),
            applied: Mutex::new(Default::default()),
            bars_cache: Mutex::new(BarsCache::default()),
            last_price: base.last_price.clone(),
            latest_quotes: base.latest_quotes.clone(),
            jobs: Jobs::new(),
            data_dir: std::env::temp_dir(),
            storage: crate::data::Storage::local(&std::env::temp_dir()).unwrap(),
            config_dir: std::env::temp_dir(),
            config_store: None,
            entity_store: None,
            auth: Some(auth),
            jwt: Some(jwt.clone()),
            yubico: None,
            webhooks: HashMap::new(),
            events: tokio::sync::broadcast::channel(16).0,
            metrics: None,
        });

        // The opaque API token resolves to alice with operator permissions.
        let by_api = authenticate(&s, "api-tok").await.expect("api token");
        assert_eq!(by_api.username, "alice");
        assert!(by_api.can(Permission::Flatten));
        assert!(!by_api.can(Permission::ManageUsers));

        // A JWT for alice resolves the same way (fresh permissions from the store).
        let token = jwt.issue("alice", 0, chrono::Utc::now()).unwrap();
        let by_jwt = authenticate(&s, &token).await.expect("jwt");
        assert_eq!(by_jwt.username, "alice");
        assert!(by_jwt.can(Permission::Flatten));

        // The break-glass token still wins as bootstrap admin.
        let boot = authenticate(&s, "test-token").await.unwrap();
        assert_eq!(boot.username, "bootstrap");
        assert!(boot.can(Permission::ManageUsers));

        // A bogus credential is refused.
        assert!(authenticate(&s, "nonsense").await.is_none());
    }

    /// A JWT is revoked before its TTL once the user's token is rotated: the
    /// stored epoch advances past the epoch stamped in the outstanding token.
    #[tokio::test]
    async fn rotating_a_token_revokes_outstanding_jwts() {
        use crate::store::auth::AuthStore;
        let auth = AuthStore::in_memory(b"pep".to_vec()).await.unwrap();
        auth.create_user(chrono::Utc::now(), "alice", "api-tok", &["operators"])
            .await
            .unwrap();
        let auth = Arc::new(auth);
        let jwt = Arc::new(crate::server::jwt::Jwt::new(b"jwt-secret", 3600));
        let base = state_with_token("test-token");
        let s: Shared = Arc::new(AppState {
            supervisor: base.supervisor.clone(),
            secrets: Mutex::new(SecretStore::new()),
            token: "test-token".into(),
            applied: Mutex::new(Default::default()),
            bars_cache: Mutex::new(BarsCache::default()),
            last_price: base.last_price.clone(),
            latest_quotes: base.latest_quotes.clone(),
            jobs: Jobs::new(),
            data_dir: std::env::temp_dir(),
            storage: crate::data::Storage::local(&std::env::temp_dir()).unwrap(),
            config_dir: std::env::temp_dir(),
            config_store: None,
            entity_store: None,
            auth: Some(auth.clone()),
            jwt: Some(jwt.clone()),
            yubico: None,
            webhooks: HashMap::new(),
            events: tokio::sync::broadcast::channel(16).0,
            metrics: None,
        });

        // A JWT issued at the user's current epoch (0) authenticates.
        let epoch0 = auth.get("alice").await.unwrap().unwrap().epoch;
        let token = jwt.issue("alice", epoch0, chrono::Utc::now()).unwrap();
        assert!(authenticate(&s, &token).await.is_some(), "fresh JWT works");

        // An admin rotates alice's token → her epoch advances.
        auth.set_token("alice", "new-tok").await.unwrap();
        assert_eq!(auth.get("alice").await.unwrap().unwrap().epoch, epoch0 + 1);

        // The OLD JWT is now rejected (stale epoch) even though it has not expired.
        assert!(
            authenticate(&s, &token).await.is_none(),
            "a rotation revokes the outstanding JWT before its TTL"
        );
        // A JWT stamped with the NEW epoch works again.
        let fresh = jwt.issue("alice", epoch0 + 1, chrono::Utc::now()).unwrap();
        assert!(authenticate(&s, &fresh).await.is_some());
    }

    /// Secrets over plain HTTP are plaintext on the wire. This is the one
    /// mistake that cannot be undone after the fact.
    #[tokio::test]
    async fn binding_publicly_without_tls_is_refused() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let err = serve(state(), addr, false, None)
            .await
            .expect_err("must refuse");
        assert!(err.to_string().contains("without TLS"));
    }

    #[tokio::test]
    async fn loopback_without_tls_is_allowed() {
        // Bind on an ephemeral port and immediately drop; we only need to know
        // the guard let it through.
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let fut = serve(state(), addr, false, None);
        let timed = tokio::time::timeout(std::time::Duration::from_millis(80), fut).await;
        assert!(timed.is_err(), "should still be serving, not rejected");
    }

    /// Once bound, serve publishes a session whose URL is the *actual* listener
    /// address (a `:0` ephemeral port resolved to its real value) and whose token
    /// is the one handed in — that is what a same-host client reads to connect.
    #[tokio::test]
    async fn serve_publishes_a_session_after_binding() {
        let dir = std::env::temp_dir().join(format!("quant-serve-session-{}", std::process::id()));
        let path = dir.join("session.json");
        let _ = std::fs::remove_file(&path);
        let publish = crate::paths::SessionPublish {
            path: path.clone(),
            token: "named-admin-tok".into(),
        };
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let handle = tokio::spawn(async move { serve(state(), addr, false, Some(publish)).await });

        let mut found = None;
        for _ in 0..100 {
            if let Some(s) = crate::paths::Session::read(&path) {
                found = Some(s);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let s = found.expect("serve must publish the session once bound");
        assert_eq!(s.token, "named-admin-tok");
        assert!(
            s.url.starts_with("http://127.0.0.1:") && !s.url.ends_with(":0"),
            "url resolves to the real bound port, not :0 — got {}",
            s.url
        );

        handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- jobs over HTTP ---------------------------------------------------

    async fn poll_job(s: &Shared, id: &str) -> serde_json::Value {
        for _ in 0..200 {
            let body = get_job(State(s.clone()), Path(id.to_string()))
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
        catalog.write(&bars).await.unwrap();

        let s = Arc::new(AppState {
            supervisor: Arc::new(Mutex::new(Supervisor::new(Decimal::from(100_000)))),
            secrets: Mutex::new(SecretStore::new()),
            token: "test-token".into(),
            applied: Mutex::new(Default::default()),
            bars_cache: Mutex::new(BarsCache::default()),
            last_price: Arc::new(Mutex::new(Decimal::from(42_000))),
            latest_quotes: Arc::new(Mutex::new(std::collections::HashMap::new())),
            jobs: Jobs::new(),
            data_dir: dir.path().to_path_buf(),
            storage: crate::data::Storage::local(dir.path()).unwrap(),
            config_dir: dir.path().to_path_buf(),
            config_store: None,
            entity_store: None,
            auth: None,
            jwt: None,
            yubico: None,
            webhooks: HashMap::new(),
            events: tokio::sync::broadcast::channel(16).0,
            metrics: None,
        });

        let submitted = submit_job(
            State(s.clone()),
            Extension(Identity::bootstrap()),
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
            Extension(Identity::bootstrap()),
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
        let err = get_job(State(s), Path("job_nope".into()))
            .await
            .expect_err("not found");
        assert_eq!(err.status, StatusCode::NOT_FOUND);
    }

    /// Every protected route sits behind one `route_layer` (see `router`), so
    /// auth is a structural property of the subtree — jobs, signals, secrets,
    /// plugins, bots, the account — not a call each handler must remember. The
    /// resolution itself is `authenticate`'s, exercised here on the credentials a
    /// caller might present.
    #[tokio::test]
    async fn protected_routes_are_behind_the_auth_layer() {
        let s = state();
        assert!(authenticate(&s, "wrong").await.is_none());
        assert!(authenticate(&s, "").await.is_none());
        assert!(authenticate(&s, "test-token").await.is_some());
    }

    /// RBAC: a viewer (Read only) is forbidden from the kill switch; the bootstrap
    /// admin holds every permission and may engage it.
    #[tokio::test]
    async fn rbac_forbids_a_viewer_from_the_kill_switch() {
        use crate::server::commands::Selector;
        use crate::store::auth::Permission;
        use std::collections::BTreeSet;
        let s = state();
        let kill = || Command {
            action: Action::Kill,
            select: Selector::default(),
            reason: None,
            idempotency_key: None,
            dry_run: false,
        };

        let viewer = Identity {
            username: "v".into(),
            permissions: BTreeSet::from([Permission::Read]),
            yubikeys: vec![],
            otp: None,
            is_bootstrap: false,
        };
        let err = run_command(State(s.clone()), Extension(viewer), Json(kill()))
            .await
            .expect_err("a viewer cannot kill");
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert_eq!(err.code, "AUTH.FORBIDDEN");
        assert!(
            !s.supervisor.lock().unwrap().kill_switch,
            "the forbidden kill must not have applied"
        );

        let ok = run_command(
            State(s.clone()),
            Extension(Identity::bootstrap()),
            Json(kill()),
        )
        .await
        .expect("admin may kill");
        assert!(ok.status().is_success());
        assert!(s.supervisor.lock().unwrap().kill_switch);
    }

    /// A read-only viewer cannot inject a signal into live bots (money-path write).
    #[tokio::test]
    async fn a_viewer_cannot_post_a_signal() {
        use crate::store::auth::Permission;
        use std::collections::BTreeSet;
        let (s, _drain) = state_with_webhook();
        let viewer = Identity {
            username: "v".into(),
            permissions: BTreeSet::from([Permission::Read]),
            yubikeys: vec![],
            otp: None,
            is_bootstrap: false,
        };
        let err = receive_signal(
            State(s),
            Extension(viewer),
            Path("tv_alert".into()),
            Json(json!({ "value": 0.5 })),
        )
        .await
        .expect_err("a viewer cannot post signals");
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert_eq!(err.code, "AUTH.FORBIDDEN");
    }

    // --- per-user config scope resolution ----------------------------------

    #[test]
    fn config_scope_resolution_by_role_and_selector() {
        use crate::store::auth::Permission;
        use std::collections::BTreeSet;
        let admin = Identity {
            username: "root".into(),
            permissions: BTreeSet::from([Permission::ConfigGlobal, Permission::ConfigOwn]),
            yubikeys: vec![],
            otp: None,
            is_bootstrap: false,
        };
        let user = Identity {
            username: "alice".into(),
            permissions: BTreeSet::from([Permission::ConfigOwn]),
            yubikeys: vec![],
            otp: None,
            is_bootstrap: false,
        };
        let viewer = Identity {
            username: "v".into(),
            permissions: BTreeSet::from([Permission::Read]),
            yubikeys: vec![],
            otp: None,
            is_bootstrap: false,
        };

        // Default write scope: admin → global, plain user → own, viewer → 403.
        assert_eq!(write_scope(&admin, None).unwrap(), Scope::Global);
        assert_eq!(
            write_scope(&user, None).unwrap(),
            Scope::User("alice".into())
        );
        assert_eq!(
            write_scope(&viewer, None).unwrap_err().code,
            "AUTH.FORBIDDEN"
        );

        // Default read scope MIRRORS write, so a form's GET and PUT agree.
        assert_eq!(read_scope(&admin, None).unwrap(), Scope::Global);
        assert_eq!(
            read_scope(&user, None).unwrap(),
            Scope::User("alice".into())
        );
        // A viewer may still READ the shared global view (never denied).
        assert_eq!(read_scope(&viewer, None).unwrap(), Scope::Global);

        // A plain user CANNOT write the global layer, but may read it.
        assert_eq!(
            write_scope(&user, Some("global")).unwrap_err().code,
            "AUTH.FORBIDDEN"
        );
        assert_eq!(read_scope(&user, Some("global")).unwrap(), Scope::Global);

        // An explicit user selector targets the caller's own layer.
        assert_eq!(
            write_scope(&admin, Some("user")).unwrap(),
            Scope::User("root".into())
        );

        // An unknown selector is a 400.
        assert_eq!(
            write_scope(&admin, Some("nonsense")).unwrap_err().status,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            read_scope(&user, Some("bogus")).unwrap_err().code,
            "CONFIG.BAD_SCOPE"
        );
    }

    // --- Stage 6: user & group admin over HTTP -----------------------------

    fn admin() -> Identity {
        Identity::bootstrap()
    }

    fn viewer_identity() -> Identity {
        use crate::store::auth::Permission;
        Identity {
            username: "v".into(),
            permissions: std::collections::BTreeSet::from([Permission::Read]),
            yubikeys: vec![],
            otp: None,
            is_bootstrap: false,
        }
    }

    #[tokio::test]
    async fn admin_can_create_list_inspect_and_delete_a_user() {
        let (_auth, s) = state_with_auth().await;

        // Create with no token → one is generated and returned.
        let created = create_user(
            State(s.clone()),
            Extension(admin()),
            Json(
                serde_json::from_value(json!({ "username": "alice", "groups": ["operators"] }))
                    .unwrap(),
            ),
        )
        .await
        .expect("create");
        assert_eq!(created.0["username"], "alice");
        assert!(
            created.0["token"].as_str().is_some_and(|t| !t.is_empty()),
            "a fresh token is returned once"
        );

        // List includes the new user.
        let list = list_users(State(s.clone()), Extension(admin()))
            .await
            .unwrap();
        let users: Vec<String> = serde_json::from_value(list.0["users"].clone()).unwrap();
        assert!(users.contains(&"alice".to_string()));

        // Detail shows the operators group's permissions.
        let got = get_user(State(s.clone()), Extension(admin()), Path("alice".into()))
            .await
            .unwrap();
        let groups: Vec<String> = serde_json::from_value(got.0["groups"].clone()).unwrap();
        assert!(groups.contains(&"operators".to_string()));

        // Delete removes them.
        let del = delete_user(State(s.clone()), Extension(admin()), Path("alice".into()))
            .await
            .unwrap();
        assert_eq!(del.0["deleted"], true);
        let err = get_user(State(s.clone()), Extension(admin()), Path("alice".into()))
            .await
            .expect_err("gone");
        assert_eq!(err.code, "AUTH.USER_NOT_FOUND");
    }

    #[tokio::test]
    async fn injecting_a_signal_is_audited() {
        // Regression: POST /signals/:name steers a live bot's positions but wrote
        // no audit record, unlike every other RunCommands mutation — so
        // position-steering was unattributable. Attribution happens before the
        // sink lookup (like run_command), so even an inject to an unconfigured
        // signal (which 404s) is recorded by name.
        let (auth, s) = state_with_auth().await;
        let err = receive_signal(
            State(s.clone()),
            Extension(admin()),
            Path("my_signal".into()),
            Json(json!({ "value": 1.0 })),
        )
        .await
        .expect_err("no webhook sink is configured");
        assert_eq!(err.status, StatusCode::NOT_FOUND);

        let recent = auth.recent_audit(10).await.unwrap();
        assert!(
            recent
                .iter()
                .any(|e| e.action == "signal-inject" && e.detail.as_deref() == Some("my_signal")),
            "the signal injection must leave a who/what audit trail: {recent:?}"
        );
    }

    #[tokio::test]
    async fn reading_secrets_requires_manage_secrets_not_just_authentication() {
        // Regression: list_secrets and test_secret used to be gated only by the
        // shared bearer-auth layer, so ANY authenticated principal could
        // enumerate secret names, read their fingerprints, and probe them —
        // while set/remove correctly required ManageSecrets. A read is a
        // manage-secrets capability too (mirrors the /users reads).
        let s = build_state("test-token", None, None);
        s.secrets
            .lock()
            .unwrap()
            .set("coinbase_key", "NOT-A-REAL-secret-value");

        // A viewer (Read only) is refused both the list and the probe.
        let err = list_secrets(State(s.clone()), Extension(viewer_identity()))
            .await
            .expect_err("a viewer may not enumerate secrets");
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert_eq!(err.code, "AUTH.FORBIDDEN");
        let err = test_secret(
            State(s.clone()),
            Extension(viewer_identity()),
            Path("coinbase_key".into()),
        )
        .await
        .expect_err("a viewer may not probe a secret");
        assert_eq!(err.status, StatusCode::FORBIDDEN);

        // A manage-secrets principal (bootstrap admin) still can.
        let list = list_secrets(State(s.clone()), Extension(admin()))
            .await
            .expect("admin lists secrets");
        assert!(
            list.0["secrets"].to_string().contains("coinbase_key"),
            "the set secret is listed for a manage-secrets principal"
        );
        let probe = test_secret(
            State(s.clone()),
            Extension(admin()),
            Path("coinbase_key".into()),
        )
        .await
        .expect("admin probes a secret");
        assert_eq!(probe.0["ok"], true, "an 8+ char value probes as plausible");
    }

    #[tokio::test]
    async fn a_non_admin_cannot_manage_users() {
        let (_auth, s) = state_with_auth().await;
        // A read is refused for a viewer (no ManageUsers).
        let err = list_users(State(s.clone()), Extension(viewer_identity()))
            .await
            .expect_err("forbidden");
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert_eq!(err.code, "AUTH.FORBIDDEN");
        // A mutation is refused too.
        let err = create_user(
            State(s.clone()),
            Extension(viewer_identity()),
            Json(serde_json::from_value(json!({ "username": "x" })).unwrap()),
        )
        .await
        .expect_err("forbidden");
        assert_eq!(err.status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn a_duplicate_user_is_a_400_not_a_500() {
        let (_auth, s) = state_with_auth().await;
        let body = || {
            Json(serde_json::from_value::<CreateUserBody>(json!({ "username": "dup" })).unwrap())
        };
        let _ = create_user(State(s.clone()), Extension(admin()), body())
            .await
            .unwrap();
        let err = create_user(State(s.clone()), Extension(admin()), body())
            .await
            .expect_err("duplicate");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_sub_resource_op_on_a_missing_user_is_404() {
        let (_auth, s) = state_with_auth().await;
        let err = enroll_user_yubikey(
            State(s.clone()),
            Extension(admin()),
            Path("ghost".into()),
            Json(serde_json::from_value(json!({ "public_id": "ccccccfhcbuk" })).unwrap()),
        )
        .await
        .expect_err("no such user");
        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert_eq!(err.code, "AUTH.USER_NOT_FOUND");
    }

    #[tokio::test]
    async fn groups_can_be_created_and_granted_permissions() {
        let (auth, s) = state_with_auth().await;
        let _ = create_group(
            State(s.clone()),
            Extension(admin()),
            Json(serde_json::from_value(json!({ "name": "traders" })).unwrap()),
        )
        .await
        .unwrap();
        let _ = grant_group_permission(
            State(s.clone()),
            Extension(admin()),
            Path("traders".into()),
            Json(serde_json::from_value(json!({ "permission": "run-commands" })).unwrap()),
        )
        .await
        .unwrap();
        // The store reflects the grant.
        let perms = auth.group_permissions("traders").await.unwrap();
        assert!(perms.contains(&crate::store::auth::Permission::RunCommands));

        // An unknown permission name is a 400, not a 500.
        let err = grant_group_permission(
            State(s.clone()),
            Extension(admin()),
            Path("traders".into()),
            Json(serde_json::from_value(json!({ "permission": "nonsense" })).unwrap()),
        )
        .await
        .expect_err("bad perm");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn user_admin_is_503_without_an_auth_store() {
        // No auth store configured → the endpoints report the feature is off.
        let s = state();
        let err = list_users(State(s), Extension(admin()))
            .await
            .expect_err("no store");
        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.code, "AUTH.DISABLED");
    }

    // --- Stage 5: the 2FA gate ---------------------------------------------

    // A 44-char modhex OTP; its public ID (first 12 chars) is the enrolled key.
    const TEST_OTP: &str = "ccccccfhcbukdefghijklnrtuvcbdefghijklnrtuvcb";
    const TEST_PUBLIC_ID: &str = "ccccccfhcbuk";
    const TEST_YUBICO_SECRET: &[u8] = b"stage5-shared-secret";

    /// A mock validator that behaves like a real one: it reads the request's
    /// `otp`+`nonce`, and returns a reply signed with the shared secret that
    /// echoes them back with a fixed `status`. Echoing the *request's* nonce is
    /// what lets `enforce` (which mints a fresh random nonce per call) round-trip.
    struct MockValidator {
        status: &'static str,
    }

    impl wiremock::Respond for MockValidator {
        fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
            use base64::Engine as _;
            use hmac::{Hmac, Mac};
            use sha1::Sha1;
            let q: std::collections::HashMap<_, _> =
                request.url.query_pairs().into_owned().collect();
            let otp = q.get("otp").cloned().unwrap_or_default();
            let nonce = q.get("nonce").cloned().unwrap_or_default();
            // Sign over the response fields (except h), sorted by key.
            let mut pairs = [
                ("nonce", nonce.as_str()),
                ("otp", otp.as_str()),
                ("status", self.status),
            ];
            pairs.sort_by(|a, b| a.0.cmp(b.0));
            let canon = pairs
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("&");
            let mut mac = Hmac::<Sha1>::new_from_slice(TEST_YUBICO_SECRET).unwrap();
            mac.update(canon.as_bytes());
            let h = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
            let body = format!(
                "otp={otp}\r\nnonce={nonce}\r\nstatus={}\r\nh={h}",
                self.status
            );
            wiremock::ResponseTemplate::new(200).set_body_string(body)
        }
    }

    /// Stand up a mock validator with a given verdict `status` and build a state
    /// whose 2FA is wired to it.
    async fn state_with_2fa(status: &'static str) -> (wiremock::MockServer, Shared) {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(MockValidator { status })
            .mount(&server)
            .await;

        let yubico = crate::server::yubico::Yubico::new(
            "1",
            TEST_YUBICO_SECRET.to_vec(),
            format!("{}/wsapi/2.0/verify", server.uri()),
        );
        let s = build_state("test-token", Some(Arc::new(yubico)), None);
        (server, s)
    }

    fn identity_with(
        perms: &[crate::store::auth::Permission],
        yubikeys: &[&str],
        otp: Option<&str>,
    ) -> Identity {
        Identity {
            username: "op".into(),
            permissions: perms.iter().copied().collect(),
            yubikeys: yubikeys.iter().map(|s| s.to_string()).collect(),
            otp: otp.map(str::to_string),
            is_bootstrap: false,
        }
    }

    #[tokio::test]
    async fn a_safety_critical_op_without_an_otp_demands_the_second_factor() {
        use crate::store::auth::Permission;
        let (_srv, s) = state_with_2fa("OK").await;
        let id = identity_with(&[Permission::ManageSecrets], &[TEST_PUBLIC_ID], None);
        let err = enforce(&s, &id, Permission::ManageSecrets)
            .await
            .expect_err("no OTP presented");
        assert_eq!(err.status, StatusCode::UNAUTHORIZED);
        assert_eq!(err.code, "AUTH.2FA_REQUIRED");
    }

    #[tokio::test]
    async fn a_valid_enrolled_otp_passes_the_second_factor() {
        use crate::store::auth::Permission;
        let (_srv, s) = state_with_2fa("OK").await;
        // The enrolled key's public ID matches the OTP's, and the validator (via
        // the mock echoing enforce's random nonce) says OK — so the gate opens.
        let id = identity_with(
            &[Permission::ManageSecrets],
            &[TEST_PUBLIC_ID],
            Some(TEST_OTP),
        );
        enforce(&s, &id, Permission::ManageSecrets)
            .await
            .expect("a valid enrolled OTP passes");
    }

    #[tokio::test]
    async fn a_valid_otp_from_an_unenrolled_key_is_forbidden() {
        use crate::store::auth::Permission;
        let (_srv, s) = state_with_2fa("OK").await;
        // The validator accepts the OTP, but the key's public ID is not enrolled
        // to THIS user, so it is not their second factor.
        let id = identity_with(
            &[Permission::ManageSecrets],
            &["someotherkeyid"],
            Some(TEST_OTP),
        );
        let err = enforce(&s, &id, Permission::ManageSecrets)
            .await
            .expect_err("foreign key");
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert_eq!(err.code, "AUTH.2FA_NOT_ENROLLED");
    }

    #[tokio::test]
    async fn a_validator_rejection_is_forbidden() {
        use crate::store::auth::Permission;
        let (_srv, s) = state_with_2fa("REPLAYED_OTP").await;
        let id = identity_with(
            &[Permission::ManageSecrets],
            &[TEST_PUBLIC_ID],
            Some(TEST_OTP),
        );
        let err = enforce(&s, &id, Permission::ManageSecrets)
            .await
            .expect_err("replayed OTP");
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert_eq!(err.code, "AUTH.2FA_INVALID");
    }

    #[tokio::test]
    async fn the_bootstrap_admin_bypasses_the_second_factor() {
        use crate::store::auth::Permission;
        let (_srv, s) = state_with_2fa("OK").await;
        // Bootstrap holds every permission and no enrolled key, yet passes a
        // safety-critical op even with 2FA configured — it is the break-glass.
        enforce(&s, &Identity::bootstrap(), Permission::ManageSecrets)
            .await
            .expect("break-glass bypasses 2FA");
    }

    #[tokio::test]
    async fn with_no_validator_configured_permission_alone_governs() {
        use crate::store::auth::Permission;
        // No yubico on this state: a permitted user passes a safety-critical op
        // without any OTP (2FA is opt-in per deployment; enabling multi-user
        // must not silently lock the safety-critical routes).
        let s = state();
        let id = identity_with(&[Permission::ManageSecrets], &[], None);
        enforce(&s, &id, Permission::ManageSecrets)
            .await
            .expect("2FA undeployed -> permission governs");
    }

    #[tokio::test]
    async fn a_non_safety_critical_permission_skips_2fa_entirely() {
        use crate::store::auth::Permission;
        let (_srv, s) = state_with_2fa("OK").await;
        // RunCommands is not a 2FA permission, so no OTP is required even with a
        // validator configured.
        let id = identity_with(&[Permission::RunCommands], &[], None);
        enforce(&s, &id, Permission::RunCommands)
            .await
            .expect("non-2FA permission needs no second factor");
    }

    // -- webhook signal ingress -------------------------------------------

    /// A state with one webhook sink registered, plus the source that drains it
    /// so a test can confirm a POSTed value actually lands on the channel.
    fn state_with_webhook() -> (
        Shared,
        crate::plugins::ingress::signal_source::ChannelSignalSource,
    ) {
        use crate::core::signal::SignalSpec;
        use crate::plugins::ingress::signal_source::{
            ChannelSignalSource, WebhookSignalSource, WebhookSink,
        };

        let spec = SignalSpec::float("tv_alert", chrono::Duration::minutes(15)).unwrap();
        let (drain, tx) = ChannelSignalSource::new("tv_alert", vec![spec.clone()], 8);
        let sink = WebhookSink {
            source: WebhookSignalSource { spec },
            tx,
        };
        let mut webhooks = HashMap::new();
        webhooks.insert(SignalName::new("tv_alert").unwrap(), sink);

        let s = Arc::new(AppState {
            supervisor: Arc::new(Mutex::new(Supervisor::new(Decimal::from(100_000)))),
            secrets: Mutex::new(SecretStore::new()),
            token: "test-token".into(),
            applied: Mutex::new(Default::default()),
            bars_cache: Mutex::new(BarsCache::default()),
            last_price: Arc::new(Mutex::new(Decimal::from(42_000))),
            latest_quotes: Arc::new(Mutex::new(std::collections::HashMap::new())),
            jobs: Jobs::new(),
            data_dir: std::env::temp_dir(),
            storage: crate::data::Storage::local(&std::env::temp_dir()).unwrap(),
            config_dir: std::env::temp_dir(),
            config_store: None,
            entity_store: None,
            auth: None,
            jwt: None,
            yubico: None,
            webhooks,
            events: tokio::sync::broadcast::channel(16).0,
            metrics: None,
        });
        (s, drain)
    }

    #[tokio::test]
    async fn a_posted_value_is_accepted_and_reaches_the_channel() {
        use crate::core::signal::SignalDatum;
        use crate::plugins::ingress::signal_source::SignalSource;

        let (s, mut drain) = state_with_webhook();
        let resp = receive_signal(
            State(s),
            Extension(Identity::bootstrap()),
            Path("tv_alert".into()),
            Json(json!({ "value": 0.75 })),
        )
        .await
        .expect("accepted")
        .0;
        assert_eq!(resp["accepted"], true);

        // The value is now drainable by the source the runner polls.
        let drained = drain.poll(chrono::Utc::now()).unwrap();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].value, SignalDatum::Float(0.75));
    }

    #[tokio::test]
    async fn an_unknown_signal_name_is_404() {
        let (s, _drain) = state_with_webhook();
        let err = receive_signal(
            State(s),
            Extension(Identity::bootstrap()),
            Path("nonexistent".into()),
            Json(json!({ "value": 1.0 })),
        )
        .await
        .expect_err("unknown signal");
        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert_eq!(err.code, "VALIDATION.UNKNOWN_SIGNAL");
    }

    #[tokio::test]
    async fn a_wrong_typed_body_is_a_client_error() {
        let (s, _drain) = state_with_webhook();
        let err = receive_signal(
            State(s),
            Extension(Identity::bootstrap()),
            Path("tv_alert".into()),
            Json(json!({ "value": "not_a_number" })),
        )
        .await
        .expect_err("bad value");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.code, "DATA.BAD_SIGNAL");
    }

    // -- dashboard surface -------------------------------------------------

    fn state_in(dir: &std::path::Path) -> Shared {
        Arc::new(AppState {
            supervisor: Arc::new(Mutex::new(Supervisor::new(Decimal::from(100_000)))),
            secrets: Mutex::new(SecretStore::new()),
            token: "test-token".into(),
            applied: Mutex::new(Default::default()),
            bars_cache: Mutex::new(BarsCache::default()),
            last_price: Arc::new(Mutex::new(Decimal::from(42_000))),
            latest_quotes: Arc::new(Mutex::new(std::collections::HashMap::new())),
            jobs: Jobs::new(),
            data_dir: dir.to_path_buf(),
            storage: crate::data::Storage::local(dir).unwrap(),
            config_dir: dir.to_path_buf(),
            config_store: None,
            entity_store: None,
            auth: None,
            jwt: None,
            yubico: None,
            webhooks: HashMap::new(),
            events: tokio::sync::broadcast::channel(16).0,
            metrics: None,
        })
    }

    /// The event stream delivers a ping to a subscriber, and it is public.
    #[tokio::test]
    async fn events_stream_delivers_a_ping() {
        use futures_util::StreamExt;

        let dir = tempfile::tempdir().unwrap();
        let s = state_in(dir.path());

        // Subscribing does not require a token — the SSE handler returns a stream.
        let sse = events_sse(State(s.clone())).await;
        let mut body = sse.into_response().into_body().into_data_stream();

        // A ping published on the bus reaches the stream as an SSE `data:` line.
        s.events
            .send(r#"{"run":"live_x","kind":"live"}"#.into())
            .unwrap();
        let chunk = tokio::time::timeout(std::time::Duration::from_secs(2), body.next())
            .await
            .expect("a chunk arrived")
            .expect("stream yielded")
            .expect("chunk ok");
        let text = String::from_utf8_lossy(&chunk);
        assert!(
            text.contains("live_x"),
            "SSE frame carries the run id: {text}"
        );
    }

    /// Dashboard reads need no token — they are public by design.
    #[tokio::test]
    async fn runs_and_bars_are_public() {
        let dir = tempfile::tempdir().unwrap();
        let s = state_in(dir.path());
        // No Authorization header, yet these succeed.
        assert!(list_runs(State(s.clone())).await.is_ok());
        let bars = get_bars(
            State(s),
            Query(BarsQuery {
                symbol: "BTC-USD".into(),
                tf: "1h".into(),
                venue: "coinbase".into(),
                from: None,
                to: None,
                limit: None,
            }),
        )
        .await;
        assert!(
            bars.is_ok(),
            "bars on an empty catalogue is an empty list, not an error"
        );
    }

    /// `GET /quote/{symbol}` serves the cached L1 quote (public, decimals as
    /// strings) and 404s a symbol the feed has not quoted yet.
    #[tokio::test]
    async fn quote_serves_the_cached_quote_and_404s_unknown() {
        use axum::body::to_bytes;

        let s = state();
        let quote = crate::core::Quote {
            ts: chrono::TimeZone::timestamp_opt(&chrono::Utc, 1_704_067_200, 0).unwrap(),
            symbol: crate::core::Symbol::new("BTC-USD").unwrap(),
            bid: Price(Decimal::from(100)),
            bid_size: crate::core::Quantity(Decimal::from(2)),
            ask: Price(Decimal::from(110)),
            ask_size: crate::core::Quantity(Decimal::from(3)),
        };
        s.latest_quotes
            .lock()
            .expect("quotes lock")
            .insert("BTC-USD".into(), quote);

        // A lowercase request is uppercased before the lookup — same quote.
        let resp = get_quote(State(s.clone()), Path("btc-usd".into())).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["symbol"], "BTC-USD");
        assert_eq!(body["ts"], "2024-01-01T00:00:00+00:00");
        assert_eq!(body["bid"], "100");
        assert_eq!(body["ask"], "110");
        assert_eq!(body["bid_size"], "2");
        assert_eq!(body["ask_size"], "3");
        assert_eq!(body["mid"], "105");
        assert_eq!(body["spread"], "10");

        // A symbol with no cached quote is a 404 with a small JSON error.
        let miss = get_quote(State(s), Path("ETH-USD".into())).await;
        assert_eq!(miss.status(), StatusCode::NOT_FOUND);
        let bytes = to_bytes(miss.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "no quote for ETH-USD yet");
    }

    #[tokio::test]
    async fn metrics_route_is_404_when_disabled() {
        // `state()` builds AppState with `metrics: None` (metrics off), so the
        // scrape endpoint reports 404 rather than an empty body — a scraper
        // learns metrics are disabled.
        let resp = get_metrics(State(state())).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn tail_keeps_the_most_recent() {
        assert_eq!(tail(vec![1, 2, 3, 4, 5], Some(2)), vec![4, 5]);
        assert_eq!(tail(vec![1, 2, 3], None), vec![1, 2, 3]);
        assert_eq!(tail(vec![1, 2], Some(5)), vec![1, 2], "fewer than the cap");
        assert_eq!(tail(Vec::<i32>::new(), Some(3)), Vec::<i32>::new());
    }

    #[test]
    fn effective_limit_is_never_unbounded() {
        // Omitted -> the max (never the whole series); a smaller request is
        // honored; an over-cap request is clamped down to the max.
        assert_eq!(effective_limit(None), MAX_SERIES_POINTS);
        assert_eq!(effective_limit(Some(100)), 100);
        assert_eq!(
            effective_limit(Some(MAX_SERIES_POINTS + 1)),
            MAX_SERIES_POINTS
        );
        assert_eq!(effective_limit(Some(0)), 0);
    }

    /// The API reference is public — the spec and viewer need no token, since a
    /// schema is not a secret.
    #[tokio::test]
    async fn docs_and_openapi_are_public() {
        let page = crate::server::docs::redoc_page().await.into_response();
        assert_eq!(page.status(), StatusCode::OK);
        let spec = crate::server::docs::openapi_yaml().await.into_response();
        assert_eq!(spec.status(), StatusCode::OK);
    }

    /// `GET /jobs/schema` offers a renderable form for every job type — one
    /// schema per kind, each field carrying type/required/help.
    #[tokio::test]
    async fn job_schemas_cover_every_type() {
        let schemas = list_job_schemas(State(state())).await.0;
        let jobs = schemas["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 7, "one schema per job kind");

        let compare = jobs.iter().find(|j| j["type"] == "compare").unwrap();
        let keys: Vec<_> = compare["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["key"].as_str().unwrap())
            .collect();
        assert!(keys.contains(&"a") && keys.contains(&"b") && keys.contains(&"tolerance_bps"));

        let f0 = &compare["fields"][0];
        assert!(f0["type"].is_string() && f0["required"].is_boolean() && f0["help"].is_string());
    }

    #[tokio::test]
    async fn a_written_run_is_listed_and_fetchable() {
        use crate::server::runs::{RunArtifact, RunKind, RunStore, RunSummary};

        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        store
            .write(&RunArtifact {
                summary: RunSummary {
                    id: "bt_1".into(),
                    kind: RunKind::Backtest,
                    symbol: "BTC-USD".into(),
                    timeframe: "1h".into(),
                    created: chrono::DateTime::from_timestamp(1_000, 0).unwrap(),
                    ending_equity: 11_000.0,
                    total_return: 0.1,
                },
                metrics: json!({ "sharpe": 1.0 }),
                equity: vec![],
                fills: vec![],
                decisions: vec![],
                rejections: vec![],
            })
            .unwrap();

        let s = state_in(dir.path());
        let listed = list_runs(State(s.clone())).await.unwrap().0;
        assert_eq!(listed["runs"][0]["id"], "bt_1");

        let one = get_run(State(s.clone()), Path("bt_1".into()))
            .await
            .unwrap()
            .0;
        assert_eq!(one["kind"], "backtest");
        assert_eq!(one["metrics"]["sharpe"], 1.0);

        let missing = get_run(State(s), Path("nope".into()))
            .await
            .expect_err("404");
        assert_eq!(missing.status, StatusCode::NOT_FOUND);
        assert_eq!(missing.code, "RUN.NOT_FOUND");
    }

    #[tokio::test]
    async fn bars_reflect_the_catalogue_and_reject_a_bad_symbol() {
        use crate::core::{Bar, Price, Quantity, Symbol, Timeframe, Venue};

        let dir = tempfile::tempdir().unwrap();
        let catalog = crate::data::Catalog::new(dir.path());
        let bars: Vec<_> = (0..3)
            .map(|i| {
                let p = Price(Decimal::from(100));
                Bar::new(
                    Venue::Coinbase,
                    Symbol::new("BTC-USD").unwrap(),
                    Timeframe::H1,
                    chrono::DateTime::from_timestamp(1_704_117_600 + i * 3600, 0).unwrap(),
                    p,
                    p,
                    p,
                    p,
                    Quantity(Decimal::ONE),
                )
            })
            .collect();
        catalog.write(&bars).await.unwrap();

        let s = state_in(dir.path());
        let body = get_bars(
            State(s.clone()),
            Query(BarsQuery {
                symbol: "BTC-USD".into(),
                tf: "1h".into(),
                venue: "coinbase".into(),
                from: None,
                to: None,
                limit: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(body["bars"].as_array().unwrap().len(), 3);
        assert_eq!(body["bars"][0]["time"], 1_704_117_600);

        // A malformed symbol is a client error, not a domain no.
        let err = get_bars(
            State(s),
            Query(BarsQuery {
                symbol: "NOTPAIR".into(),
                tf: "1h".into(),
                venue: "coinbase".into(),
                from: None,
                to: None,
                limit: None,
            }),
        )
        .await
        .expect_err("bad symbol");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    // --- plugins ---------------------------------------------------------

    fn state_cfg(config_dir: &std::path::Path) -> Shared {
        Arc::new(AppState {
            supervisor: Arc::new(Mutex::new(Supervisor::new(Decimal::from(100_000)))),
            secrets: Mutex::new(SecretStore::new()),
            token: "test-token".into(),
            applied: Mutex::new(Default::default()),
            bars_cache: Mutex::new(BarsCache::default()),
            last_price: Arc::new(Mutex::new(Decimal::from(42_000))),
            latest_quotes: Arc::new(Mutex::new(std::collections::HashMap::new())),
            jobs: Jobs::new(),
            data_dir: std::env::temp_dir(),
            storage: crate::data::Storage::local(&std::env::temp_dir()).unwrap(),
            config_dir: config_dir.to_path_buf(),
            config_store: None,
            entity_store: None,
            auth: None,
            jwt: None,
            yubico: None,
            webhooks: HashMap::new(),
            events: tokio::sync::broadcast::channel(16).0,
            metrics: None,
        })
    }

    #[tokio::test]
    async fn an_unknown_plugin_is_404() {
        let err = get_plugin(State(state()), Path("nope".into()))
            .await
            .expect_err("not found");
        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert_eq!(err.code, "PLUGIN.NOT_FOUND");
    }

    #[tokio::test]
    async fn an_unknown_field_is_a_client_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = put_plugin_config(
            State(state_cfg(dir.path())),
            Extension(Identity::bootstrap()),
            Path("coinbase".into()),
            Json(PluginConfigUpdate {
                enabled: None,
                config: [("nope".to_string(), json!(1))].into_iter().collect(),
                secrets: Default::default(),
            }),
        )
        .await
        .expect_err("unknown field");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.code, "PLUGIN.UNKNOWN_FIELD");
    }

    #[tokio::test]
    async fn an_override_persists_and_never_leaks_secret_values() {
        let dir = tempfile::tempdir().unwrap();
        let s = state_cfg(dir.path());
        s.secrets
            .lock()
            .unwrap()
            .set("coinbase.live.key", "supersecretvalue");

        let _ = put_plugin_config(
            State(s.clone()),
            Extension(Identity::bootstrap()),
            Path("coinbase".into()),
            Json(PluginConfigUpdate {
                enabled: Some(false),
                config: [("base_url".to_string(), json!("https://example.test"))]
                    .into_iter()
                    .collect(),
                secrets: [("api_key".to_string(), "coinbase.live.key".to_string())]
                    .into_iter()
                    .collect(),
            }),
        )
        .await
        .unwrap();

        let got = get_plugin(State(s), Path("coinbase".into()))
            .await
            .unwrap()
            .0;
        assert_eq!(got["enabled"], false);
        let fields = got["fields"].as_array().unwrap();
        let base = fields.iter().find(|f| f["key"] == "base_url").unwrap();
        assert_eq!(base["value"], "https://example.test");
        let api_key = fields.iter().find(|f| f["key"] == "api_key").unwrap();
        assert_eq!(api_key["secretRef"], "coinbase.live.key");
        assert_eq!(api_key["secretSet"], true);
        // The secret's value must appear nowhere in the response.
        assert!(!got.to_string().contains("supersecretvalue"));
    }

    // --- bot source / actions -------------------------------------------

    #[tokio::test]
    async fn source_and_actions_of_an_unknown_bot_are_404() {
        let a = get_bot_source(State(state()), Path("nope".into()))
            .await
            .expect_err("no bot");
        assert_eq!(a.status, StatusCode::NOT_FOUND);
        let b = get_bot_actions(State(state()), Path("nope".into()))
            .await
            .expect_err("no bot");
        assert_eq!(b.status, StatusCode::NOT_FOUND);
    }

    // --- bot source hot-reload (PUT) ------------------------------------

    /// A minimal valid scripted bot: one indicator, an `on_bar`, and a custom
    /// action so a reload's action-list change is observable.
    fn scripted_source(action: &str) -> String {
        format!(
            "fn config() {{ #{{ instrument: \"BTC-USD\", timeframe: \"1h\", \
                 indicators: #{{ fast: sma(2) }} }} }}\n\
             fn on_bar(ctx) {{ 0.0 }}\n\
             fn action_{action}() {{ 1 }}\n"
        )
    }

    /// A state with one scripted bot named `btc` deployed on BTC-USD.
    fn state_with_scripted_bot() -> Shared {
        let s = state();
        {
            let mut sup = s.supervisor.lock().expect("lock");
            let bot =
                crate::script::RhaiBot::compile("btc", &scripted_source("ping")).expect("compile");
            let instrument = crate::core::Symbol::new("BTC-USD").expect("symbol");
            sup.add(
                crate::server::supervisor::BotHandle::new("btc", instrument, Box::new(bot)),
                Decimal::try_from(0.1).unwrap(),
            )
            .expect("add");
        }
        s
    }

    #[tokio::test]
    async fn put_source_on_unknown_bot_is_404() {
        let err = put_bot_source(
            State(state()),
            Extension(Identity::bootstrap()),
            Path("nope".into()),
            Json(SourceUpdate {
                source: scripted_source("ping"),
            }),
        )
        .await
        .expect_err("no bot");
        assert_eq!(err.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_valid_reload_swaps_the_source_and_actions() {
        let s = state_with_scripted_bot();
        // Reload with a script that renames the action ping -> pong.
        let res = put_bot_source(
            State(s.clone()),
            Extension(Identity::bootstrap()),
            Path("btc".into()),
            Json(SourceUpdate {
                source: scripted_source("pong"),
            }),
        )
        .await
        .expect("ok")
        .0;
        assert_eq!(res["reloaded"], serde_json::json!(true));
        assert_eq!(res["actions"], serde_json::json!(["pong"]));

        // The bot's live source now reflects the edit.
        let sup = s.supervisor.lock().expect("lock");
        assert!(sup
            .get("btc")
            .unwrap()
            .source()
            .unwrap()
            .contains("action_pong"));
    }

    #[tokio::test]
    async fn a_broken_reload_is_refused_and_leaves_the_bot_intact() {
        let s = state_with_scripted_bot();
        let res = put_bot_source(
            State(s.clone()),
            Extension(Identity::bootstrap()),
            Path("btc".into()),
            Json(SourceUpdate {
                source: "fn on_bar(ctx) { syntax ! error".into(),
            }),
        )
        .await
        .expect("domain no is 200")
        .0;
        assert_eq!(res["reloaded"], serde_json::json!(false));
        assert!(res["message"]
            .as_str()
            .unwrap()
            .contains("VALIDATION.SCRIPT_COMPILE_ERROR"));

        // The original action is still present — the running script was untouched.
        let sup = s.supervisor.lock().expect("lock");
        assert_eq!(sup.get("btc").unwrap().actions(), vec!["ping".to_string()]);
    }

    #[tokio::test]
    async fn a_reload_that_changes_the_instrument_is_refused() {
        let s = state_with_scripted_bot();
        let changed = scripted_source("ping").replace("BTC-USD", "ETH-USD");
        let res = put_bot_source(
            State(s.clone()),
            Extension(Identity::bootstrap()),
            Path("btc".into()),
            Json(SourceUpdate { source: changed }),
        )
        .await
        .expect("domain no is 200")
        .0;
        assert_eq!(res["reloaded"], serde_json::json!(false));
        assert!(res["message"]
            .as_str()
            .unwrap()
            .contains("SCRIPT.RELOAD_CONTRACT_CHANGED"));
    }

    #[tokio::test]
    async fn a_reload_that_changes_the_signal_contract_is_refused() {
        let s = state_with_scripted_bot();
        // The deployed bot publishes nothing; a reload that adds a `publish`
        // declaration changes the contract the SignalRegistry was built from.
        let with_publish = "fn config() { #{ instrument: \"BTC-USD\", timeframe: \"1h\", \
             indicators: #{ fast: sma(2) }, \
             publish: #{ regime: #{ kind: \"text\", staleness: \"2h\" } } } }\n\
             fn on_bar(ctx) { ctx.publish(\"regime\", \"risk_off\"); 0.0 }\n"
            .to_string();
        let res = put_bot_source(
            State(s.clone()),
            Extension(Identity::bootstrap()),
            Path("btc".into()),
            Json(SourceUpdate {
                source: with_publish,
            }),
        )
        .await
        .expect("domain no is 200")
        .0;
        assert_eq!(res["reloaded"], serde_json::json!(false));
        assert!(res["message"]
            .as_str()
            .unwrap()
            .contains("SCRIPT.RELOAD_CONTRACT_CHANGED"));
    }

    // --- indicators (engine parity) -------------------------------------

    #[tokio::test]
    async fn list_indicators_reports_the_engine_registry() {
        let body = list_indicators().await.0;
        let kinds: Vec<&str> = body["indicators"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["kind"].as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"sma") && kinds.contains(&"ema"));
    }

    #[tokio::test]
    async fn an_unknown_indicator_kind_is_404() {
        let err = compute_indicator(
            State(state()),
            Path("bollinger".into()),
            Query(IndicatorQuery {
                symbol: "BTC-USD".into(),
                tf: "1h".into(),
                venue: "coinbase".into(),
                period: 20,
                from: None,
                to: None,
                limit: None,
            }),
        )
        .await
        .expect_err("unknown kind");
        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert_eq!(err.code, "VALIDATION.UNKNOWN_INDICATOR");
    }

    /// A period past the cap is a clean 400, not a giant `VecDeque::with_capacity`
    /// allocation-abort. This route is a public read, so the bound must be checked
    /// before the period reaches any indicator constructor.
    #[tokio::test]
    async fn an_out_of_range_indicator_period_is_400_not_an_allocation_abort() {
        let err = compute_indicator(
            State(state()),
            Path("sma".into()),
            Query(IndicatorQuery {
                symbol: "BTC-USD".into(),
                tf: "1h".into(),
                venue: "coinbase".into(),
                period: crate::data::indicators::MAX_INDICATOR_PERIOD + 1,
                from: None,
                to: None,
                limit: None,
            }),
        )
        .await
        .expect_err("period past the cap");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.code, "VALIDATION.INVALID_PERIOD");
    }

    #[tokio::test]
    async fn a_computed_sma_matches_the_engine_indicator_over_the_same_bars() {
        // Seed a catalogue with rising closes, then compute sma(3) two ways: via
        // the endpoint, and directly via the same registry builder. They must
        // agree bar-for-bar — that agreement is the parity guarantee.
        let dir = tempfile::tempdir().unwrap();
        let catalog = crate::data::Catalog::new(dir.path());
        let start = 1_704_067_200i64; // 2024-01-01T00:00Z
        let closes = [100i64, 102, 104, 106, 108, 110];
        let bars: Vec<_> = closes
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                crate::core::Bar::new(
                    crate::core::Venue::Coinbase,
                    crate::core::Symbol::new("BTC-USD").unwrap(),
                    crate::core::Timeframe::H1,
                    chrono::TimeZone::timestamp_opt(&chrono::Utc, start + i as i64 * 3600, 0)
                        .unwrap(),
                    Price(Decimal::from(c)),
                    Price(Decimal::from(c + 5)),
                    Price(Decimal::from(c - 5)),
                    Price(Decimal::from(c)),
                    crate::core::Quantity(Decimal::from(1)),
                )
            })
            .collect();
        catalog.write(&bars).await.unwrap();

        let body = compute_indicator(
            State(state_in(dir.path())),
            Path("sma".into()),
            Query(IndicatorQuery {
                symbol: "BTC-USD".into(),
                tf: "1h".into(),
                venue: "coinbase".into(),
                period: 3,
                from: None,
                to: None,
                limit: None,
            }),
        )
        .await
        .expect("ok")
        .0;

        // Same registry builder the endpoint uses, run directly.
        let build = crate::data::udwf::registry()
            .into_iter()
            .find(|(n, _)| *n == "sma")
            .unwrap()
            .1;
        let mut ind = build(3);
        let expected: Vec<f64> = closes
            .iter()
            .filter_map(|&c| ind.update(c as f64))
            .collect();

        let got: Vec<f64> = body["points"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["value"].as_f64().unwrap())
            .collect();
        assert_eq!(got, expected);
        assert_eq!(body["period"], serde_json::json!(3));
        // sma(3) over 6 bars warms up after 2, so 4 points.
        assert_eq!(got.len(), 4);
    }

    // --- live event stream ----------------------------------------------

    #[tokio::test]
    async fn the_event_stream_is_cors_open_so_the_desktop_app_can_subscribe() {
        // The desktop app reads this with native EventSource (cross-origin), so
        // the response must carry a permissive CORS header. Public + secret-free,
        // so this is safe here and nowhere else.
        let resp = events_sse(State(state())).await;
        let origin = resp.headers().get("access-control-allow-origin");
        assert_eq!(origin.map(|v| v.to_str().unwrap()), Some("*"));
    }
}
