//! The HTTP API.
//!
//! ## Conventions
//!
//! These are what keep the surface small; each one removed a route or a concept:
//!
//! - **One payload per resource.** A plugin's schema and config come back from
//!   one `GET`. No `/config` sub-resource, no `/schema`, no `OPTIONS`.
//! - **Path for identity, query for selection.** `{name}` and `{id}` name a
//!   thing; `?type=` filters within a collection — so filters and pagination
//!   have somewhere to live rather than growing new path segments.
//! - **HTTP status carries outcomes.** No `status` field in a body telling you
//!   whether your own request worked.
//! - **Explicit rejection.** A `PUT` carrying a derived field is an error, not a
//!   silently-ignored field. Partial success reported as success is worse than
//!   failure, because failure gets fixed.
//! - **Secrets are write-only.** They go in; a `GET` reports which are *set*,
//!   never their values — not in a body, not in an error, not in a log.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::server::token::{Denied, Token, DENY_DELAY};

/// Everything a handler can reach.
#[derive(Clone)]
pub struct Api {
    pub token: Arc<Token>,
    pub entities: Option<Arc<crate::store::entity::EntityStore>>,
}

/// A refusal, rendered as JSON.
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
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

pub fn bad_request(code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError {
        status: StatusCode::BAD_REQUEST,
        code,
        message: message.into(),
    }
}

fn not_found(message: impl Into<String>) -> ApiError {
    ApiError {
        status: StatusCode::NOT_FOUND,
        code: "NOT_FOUND",
        message: message.into(),
    }
}

/// A store that was not opened at startup answers 503 rather than panicking —
/// the rest of the API stays usable.
fn unavailable(what: &str) -> ApiError {
    ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "STORE_UNAVAILABLE",
        message: format!("{what} is not available"),
    }
}

fn store_error(e: impl std::fmt::Display) -> ApiError {
    ApiError {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        code: "STORE_ERROR",
        message: e.to_string(),
    }
}

impl Api {
    fn entities(&self) -> Result<&crate::store::entity::EntityStore, ApiError> {
        self.entities
            .as_deref()
            .ok_or_else(|| unavailable("the entity store"))
    }
}

// -- auth ---------------------------------------------------------------------

/// Check the bearer token, delaying a refusal.
///
/// The delay costs a legitimate client nothing — they are not refused — and it
/// bounds how fast an attacker can iterate.
async fn require_token(api: &Api, headers: &HeaderMap) -> Result<(), ApiError> {
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    match api.token.check(presented) {
        Ok(()) => Ok(()),
        Err(denied) => {
            tokio::time::sleep(DENY_DELAY).await;
            Err(ApiError {
                status: StatusCode::UNAUTHORIZED,
                code: "AUTH.DENIED",
                message: Denied::message(denied).to_string(),
            })
        }
    }
}

// -- the router ---------------------------------------------------------------

pub fn router(api: Api) -> Router {
    Router::new()
        // Entity — types are schema, records are data.
        .route("/entity/types", get(list_types))
        .route(
            "/entity/types/{name}",
            get(get_type).put(put_type).delete(delete_type),
        )
        .route("/entity/records", get(list_records).post(create_record))
        .route(
            "/entity/records/{id}",
            get(get_record).put(put_record).delete(delete_record),
        )
        .route("/entity/records/{id}/related/{edge}", get(list_related))
        .route("/entity/relate", axum::routing::post(relate).delete(unrelate))
        // Ops. Unauthenticated on purpose: a health check that needs a
        // credential is one a supervisor cannot use.
        .route("/health", get(health))
        .with_state(api)
}

// -- ops ----------------------------------------------------------------------

/// Liveness, and eventually kernel state.
///
/// Deliberately NOT a constant `"ok"`. A health check that cannot fail tells you
/// the HTTP task is alive and nothing else — the process could have a halted
/// graph and three detached nodes and still answer `ok`. The kernel already
/// reports per-node health; wiring it here is what makes this endpoint worth
/// calling.
async fn health(State(api): State<Api>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "stores": { "entities": api.entities.is_some() },
    }))
}

// -- entity: types ------------------------------------------------------------

async fn list_types(
    State(api): State<Api>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_token(&api, &headers).await?;
    let types = api.entities()?.list_types().await.map_err(store_error)?;
    Ok(Json(json!({ "types": types })))
}

async fn get_type(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_token(&api, &headers).await?;
    match api.entities()?.get_type(&name).await.map_err(store_error)? {
        Some(t) => Ok(Json(json!(t))),
        None => Err(not_found(format!("no type '{name}'"))),
    }
}

async fn put_type(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(mut def): Json<crate::store::entity::TypeDef>,
) -> Result<StatusCode, ApiError> {
    require_token(&api, &headers).await?;
    // The path names the resource. A body disagreeing with it is a mistake
    // worth reporting rather than silently resolving in either direction.
    if !def.name.is_empty() && def.name != name {
        return Err(bad_request(
            "VALIDATION.NAME_MISMATCH",
            format!("body names '{}' but the path names '{name}'", def.name),
        ));
    }
    def.name = name;
    api.entities()?
        .define_type(&def)
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_type(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_token(&api, &headers).await?;
    api.entities()?.delete_type(&name).await.map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

// -- entity: records ----------------------------------------------------------

/// Selection within the records collection. `type` is required — an unfiltered
/// "every record of every type" read is the unbounded-read shape that bit
/// `/runs` and `/bars`.
#[derive(Debug, Deserialize)]
pub struct RecordQuery {
    pub r#type: String,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// How many records a request may take when it does not say.
const DEFAULT_LIMIT: usize = 200;
/// And the most it may ask for.
const MAX_LIMIT: usize = 1_000;

async fn list_records(
    State(api): State<Api>,
    headers: HeaderMap,
    Query(q): Query<RecordQuery>,
) -> Result<Json<Value>, ApiError> {
    require_token(&api, &headers).await?;
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT);
    let mut records = api
        .entities()?
        .list_entities(&q.r#type)
        .await
        .map_err(store_error)?;
    let total = records.len();
    records.truncate(limit);
    // Report the truncation. A silently short page is indistinguishable from a
    // small collection, and the client cannot know to ask again.
    Ok(Json(json!({
        "records": records,
        "total": total,
        "truncated": total > limit,
    })))
}

async fn create_record(
    State(api): State<Api>,
    headers: HeaderMap,
    Json(body): Json<crate::store::entity::Entity>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_token(&api, &headers).await?;
    if body.type_name.trim().is_empty() {
        return Err(bad_request("VALIDATION.NO_TYPE", "`type_name` is required"));
    }
    // `id` is assigned by the store. Accepting one would let a client choose
    // where a record lands; ignoring it silently would look like it worked.
    if !body.id.is_empty() {
        return Err(bad_request(
            "VALIDATION.DERIVED_FIELD",
            "`id` is assigned by the store, not settable",
        ));
    }
    let created = api
        .entities()?
        .create_entity(&body.type_name, body.props)
        .await
        .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(json!(created))))
}

async fn get_record(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_token(&api, &headers).await?;
    match api.entities()?.get_entity(&id).await.map_err(store_error)? {
        Some(e) => Ok(Json(json!(e))),
        None => Err(not_found(format!("no record '{id}'"))),
    }
}

async fn put_record(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<crate::store::entity::Entity>,
) -> Result<Json<Value>, ApiError> {
    require_token(&api, &headers).await?;
    if !body.id.is_empty() && body.id != id {
        return Err(bad_request(
            "VALIDATION.ID_MISMATCH",
            format!("body names '{}' but the path names '{id}'", body.id),
        ));
    }
    let updated = api
        .entities()?
        .update_entity(&id, body.props)
        .await
        .map_err(store_error)?;
    Ok(Json(json!(updated)))
}

async fn delete_record(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_token(&api, &headers).await?;
    api.entities()?.delete_entity(&id).await.map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_related(
    State(api): State<Api>,
    headers: HeaderMap,
    Path((id, edge)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require_token(&api, &headers).await?;
    let related = api
        .entities()?
        .list_related(&id, &edge)
        .await
        .map_err(store_error)?;
    Ok(Json(json!({ "related": related })))
}

/// One end of an edge, named explicitly rather than positionally — `from`/`to`
/// in a body is much harder to get backwards than two path segments.
#[derive(Debug, Serialize, Deserialize)]
pub struct Relation {
    pub from: String,
    pub edge: String,
    pub to: String,
}

async fn relate(
    State(api): State<Api>,
    headers: HeaderMap,
    Json(r): Json<Relation>,
) -> Result<StatusCode, ApiError> {
    require_token(&api, &headers).await?;
    api.entities()?
        .relate(&r.from, &r.edge, &r.to)
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn unrelate(
    State(api): State<Api>,
    headers: HeaderMap,
    Json(r): Json<Relation>,
) -> Result<StatusCode, ApiError> {
    require_token(&api, &headers).await?;
    api.entities()?
        .unrelate(&r.from, &r.edge, &r.to)
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}
