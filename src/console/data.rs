//! The console's data layer: a minimal authenticated HTTP client. The tiling
//! console fetches routes into its [`super::widget::Snapshot`]; widget-based
//! writes (create/update/relate) arrive with the interactive-widget parity
//! step. `/metrics` returns Prometheus text, wrapped as a JSON string so
//! widgets can parse it uniformly.

use serde_json::Value;

use crate::tui_plugin::oops;
use quant::core::Result;

/// Reject a URL path segment that could escape the endpoint it is spliced into.
/// Entity `type`/`id` values reach `format!("/entity/…/{seg}")`; a `/`, `\`,
/// `..`, or control char would let URL normalization redirect the request to
/// another endpoint (a defence-in-depth backstop to the script-boundary check —
/// the entity-API client must never leave `/entity/…`).
fn safe_segment(seg: &str) -> Result<()> {
    // A `..` inside a segment (e.g. a SurrealDB range id `time:1..2`) is not a
    // dot-segment and stays on the entity API — only a whole-segment `.`/`..`
    // or a path separator can escape it.
    if seg.is_empty()
        || seg == "."
        || seg == ".."
        || seg.contains(['/', '\\'])
        || seg.chars().any(|c| c.is_control())
    {
        return Err(oops(format!("refusing unsafe entity reference: {seg:?}")));
    }
    Ok(())
}

/// A minimal authenticated client, resolved the standard way (`--url` →
/// `QUANT_SERVER` → local session → default; bearer from `QUANT_TOKEN` or the
/// session). Cheap to clone (reqwest's inner client is an `Arc`) so fetch
/// tasks can each hold one.
#[derive(Clone)]
pub(crate) struct Client {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
}

impl Client {
    pub(crate) fn resolve(url_flag: Option<&str>) -> Self {
        let ep = quant::paths::resolve_client(url_flag);
        Client {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .expect("reqwest client builds with valid settings"),
            base: ep.base,
            token: ep.token,
        }
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut r = self.http.request(method, format!("{}{path}", self.base));
        if let Some(t) = &self.token {
            r = r.bearer_auth(t);
        }
        r
    }

    /// Send, mapping a non-2xx onto the body's `message` (the API's own words).
    async fn send(&self, r: reqwest::RequestBuilder) -> Result<Value> {
        let resp = r
            .send()
            .await
            .map_err(|e| oops(format!("server unreachable: {e}")))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            Ok(body)
        } else {
            let msg = body
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("request failed");
            Err(oops(format!("{status}: {msg}")))
        }
    }

    async fn get(&self, path: &str) -> Result<Value> {
        self.send(self.req(reqwest::Method::GET, path)).await
    }

    /// GET a non-JSON body (the Prometheus text exposition on `/metrics`).
    async fn get_text(&self, path: &str) -> Result<String> {
        let resp = self
            .req(reqwest::Method::GET, path)
            .send()
            .await
            .map_err(|e| oops(format!("server unreachable: {e}")))?;
        if resp.status().is_success() {
            resp.text().await.map_err(oops)
        } else {
            Err(oops(format!("{}", resp.status())))
        }
    }

    /// Fetch a route for the tiling snapshot: JSON normally, but the Prometheus
    /// text on `/metrics` is wrapped as a JSON string so widgets can parse it.
    pub(crate) async fn fetch_route(&self, route: &str) -> Result<Value> {
        if route.ends_with("/metrics") {
            self.get_text(route).await.map(Value::String)
        } else {
            self.get(route).await
        }
    }

    /// Delete an entity record (the console's first write path).
    pub(crate) async fn delete_record(&self, id: &str) -> Result<()> {
        safe_segment(id)?;
        self.send(self.req(reqwest::Method::DELETE, &format!("/entity/record/{id}")))
            .await
            .map(|_| ())
    }

    /// Create a record of `type_name` from a props object.
    pub(crate) async fn create_record(&self, type_name: &str, props: &Value) -> Result<Value> {
        safe_segment(type_name)?;
        self.send(
            self.req(reqwest::Method::POST, &format!("/entity/of/{type_name}"))
                .json(props),
        )
        .await
    }

    /// Update a record's props.
    pub(crate) async fn update_record(&self, id: &str, props: &Value) -> Result<Value> {
        safe_segment(id)?;
        self.send(
            self.req(reqwest::Method::PUT, &format!("/entity/record/{id}"))
                .json(props),
        )
        .await
    }

    /// Raise a console alert on the server notifier (best-effort). Severity is
    /// `low`/`mid`/`high`/`critical`.
    pub(crate) async fn notify(&self, severity: &str, source: &str, message: &str) -> Result<()> {
        self.send(
            self.req(reqwest::Method::POST, "/notify")
                .json(&serde_json::json!({
                    "severity": severity,
                    "source": source,
                    "message": message,
                })),
        )
        .await
        .map(|_| ())
    }

    /// Save a plugin's override config (enabled + config; secrets unchanged).
    pub(crate) async fn put_plugin_override(&self, name: &str, body: &Value) -> Result<Value> {
        self.send(
            self.req(reqwest::Method::PUT, &format!("/plugins/{name}/override"))
                .json(body),
        )
        .await
    }

    /// The records related to `id` on `edge`.
    pub(crate) async fn related(&self, id: &str, edge: &str) -> Result<Value> {
        self.get(&format!("/entity/record/{id}/related/{edge}"))
            .await
    }

    /// Link or unlink two entities on an edge (POST to add, DELETE to remove).
    pub(crate) async fn relate(&self, from: &str, edge: &str, to: &str, add: bool) -> Result<()> {
        let method = if add {
            reqwest::Method::POST
        } else {
            reqwest::Method::DELETE
        };
        self.send(
            self.req(method, "/entity/relate")
                .json(&serde_json::json!({ "from": from, "edge": edge, "to": to })),
        )
        .await
        .map(|_| ())
    }
}
