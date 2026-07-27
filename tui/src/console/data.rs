//! The console's data layer: a minimal authenticated HTTP client. The tiling
//! console fetches routes into its [`super::widget::Snapshot`]; widget-based
//! writes (create/update/relate) arrive with the interactive-widget parity
//! step. `/metrics` returns Prometheus text, wrapped as a JSON string so
//! widgets can parse it uniformly.

use serde_json::Value;

use super::oops;
use crate::client::Result;

/// Everything a path segment may carry LITERALLY: unreserved characters plus
/// `:`, which is legal in a segment and is how SurrealDB ids are spelled
/// (`entity:a1`). Anything else is percent-encoded.
///
/// An ALLOWLIST on purpose. The previous guard was a blocklist — `/`, `\`,
/// `..`, control chars — and it missed `?` and `#`, which do not need to escape
/// the path to do damage: they END it. `DELETE /entity/record/sym#PERP` is a
/// request to delete `sym`, a different record, and the server answers 200. A
/// blocklist is a list somebody has to remember to extend, and this is what it
/// costs when they do not.
const SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b':');

/// Make `seg` safe to splice into a URL path, or refuse it.
///
/// Encoding rather than checking: a value that cannot be carried is a value the
/// caller must not be able to send by accident. Only the two things encoding
/// cannot fix are still refused — an empty segment, which addresses the
/// collection rather than a member, and a whole-segment `.`/`..`, which is a
/// dot-segment resolved before any server sees it.
///
/// This assumes the server percent-DECODES its path parameters, which axum does
/// for `Path` extractors. If one did not, an id with an exotic character would
/// now 404 instead of quietly hitting a different record — the safer of the two
/// failures, and the reason this is an encode and not a reject.
fn path_segment(seg: &str) -> Result<String> {
    // A `..` INSIDE a segment (a range id like `time:1..2`) is not a dot-segment
    // and is carried; only a whole-segment one escapes.
    if seg.is_empty() || seg == "." || seg == ".." {
        return Err(oops(format!("refusing unsafe entity reference: {seg:?}")));
    }
    Ok(percent_encoding::utf8_percent_encode(seg, SEGMENT).to_string())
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
    /// Where this client is pointed, for a human — the host and port, without
    /// the scheme and without the token that may be riding alongside it.
    ///
    /// Never the full base with credentials attached: this is shown on the
    /// status bar, and a status bar is the one part of the screen an operator
    /// screenshots and pastes into an issue.
    /// A client pointed at `base` with no credential — for tests that only need
    /// to ask where it points.
    #[cfg(test)]
    pub(crate) fn for_test(base: &str) -> Client {
        Client {
            http: crate::client::net::http_client(crate::client::net::Profile::Control),
            base: base.to_string(),
            token: None,
        }
    }

    pub(crate) fn host(&self) -> &str {
        let s = self.base.as_str();
        let s = s.strip_prefix("https://").unwrap_or(s);
        let s = s.strip_prefix("http://").unwrap_or(s);
        s.split('/').next().unwrap_or(s).trim_end_matches('/')
    }

    pub(crate) fn resolve(url_flag: Option<&str>) -> Self {
        let ep = crate::client::paths::resolve_client(url_flag);
        Client {
            http: crate::client::net::http_client(crate::client::net::Profile::Control),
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
        // Built rather than sent, so the failure message can name the route the
        // operator is actually looking at.
        let req = r.build().map_err(|e| oops(format!("bad request: {e}")))?;
        let path = req.url().path().to_string();
        let resp = self
            .http
            .execute(req)
            .await
            .map_err(|e| oops(format!("server unreachable: {e}")))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| oops(format!("reading the response: {e}")))?;
        if !status.is_success() {
            let msg = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| {
                    v.get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "request failed".to_string());
            return Err(oops(format!("{status}: {msg}")));
        }
        // A 204/empty body is a successful write with nothing to say.
        if body.trim().is_empty() {
            return Ok(Value::Null);
        }
        // A success whose body is not JSON is a FAILURE, not an empty payload.
        // `resp.json().unwrap_or(Value::Null)` applied to both branches, so a
        // proxy, a captive portal or a stray web server answering 200 with HTML
        // was reported as a successful fetch: the console printed "reconnected"
        // and every widget rendered `Null` as an empty table — a positions
        // board indistinguishable from "you hold nothing", and a kill-switch
        // panel indistinguishable from "not engaged".
        serde_json::from_str(&body).map_err(|e| {
            let head: String = body.trim_start().chars().take(60).collect();
            oops(format!("{path} did not answer with JSON ({e}): {head}"))
        })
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
        let id = path_segment(id)?;
        self.send(self.req(reqwest::Method::DELETE, &format!("/entity/record/{id}")))
            .await
            .map(|_| ())
    }

    /// Create a record of `type_name` from a props object.
    pub(crate) async fn create_record(&self, type_name: &str, props: &Value) -> Result<Value> {
        let type_name = path_segment(type_name)?;
        self.send(
            self.req(reqwest::Method::POST, &format!("/entity/of/{type_name}"))
                .json(props),
        )
        .await
    }

    /// Update a record's props.
    pub(crate) async fn update_record(&self, id: &str, props: &Value) -> Result<Value> {
        let id = path_segment(id)?;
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
        let name = path_segment(name)?;
        self.send(
            self.req(reqwest::Method::PUT, &format!("/plugins/{name}/override"))
                .json(body),
        )
        .await
    }

    /// The records related to `id` on `edge`.
    pub(crate) async fn related(&self, id: &str, edge: &str) -> Result<Value> {
        // Both halves: an id or an edge carrying `?`, `#` or a separator would
        // otherwise retarget the request.
        let id = path_segment(id)?;
        let edge = path_segment(edge)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    /// A `?` or `#` in an id ENDS the path — so it must never be carried
    /// literally into one.
    ///
    /// Regression, and the worst kind: `DELETE /entity/record/sym#PERP` is a
    /// request to delete `sym`. The server answers 200, the console reports the
    /// delete as done, the row the operator selected is untouched and a
    /// different record is gone. The old guard blocked `/`, `\\`, `..` and
    /// control characters — a blocklist, and these two do not need to escape
    /// the path to do damage.
    #[test]
    fn a_segment_that_would_end_the_path_is_encoded_not_carried() {
        // Every character that could end or redirect the path is gone from the
        // output. `%` is not in this list because encoding INTRODUCES it — it is
        // checked separately below.
        for raw in ["sym#PERP", "trader?x=1", "a/b", "a\\b", "a b", "a&b"] {
            let out = path_segment(raw).unwrap_or_else(|e| panic!("{raw:?}: {e}"));
            for bad in ['?', '#', '/', '\\', ' ', '&'] {
                assert!(
                    !out.contains(bad),
                    "{raw:?} kept {bad:?} literally: {out:?}"
                );
            }
            assert!(out.contains('%'), "{raw:?} was encoded at all: {out:?}");
        }
        // A literal `%` is encoded too, so an id that already looks encoded is
        // not double-decoded by the server into something else.
        assert_eq!(path_segment("a%2Fb").as_deref().ok(), Some("a%252Fb"));
    }

    /// The ordinary case is untouched, so a SurrealDB id stays readable in a
    /// URL and in a log.
    #[test]
    fn an_ordinary_id_is_carried_verbatim() {
        for raw in ["entity:a1", "trader", "BTC-USD", "a.b_c~d", "time:1..2"] {
            assert_eq!(
                path_segment(raw).as_deref().ok(),
                Some(raw),
                "{raw:?} should need no encoding"
            );
        }
    }

    /// The two things encoding cannot fix are still refused.
    #[test]
    fn an_empty_or_dot_segment_is_refused() {
        for raw in ["", ".", ".."] {
            assert!(path_segment(raw).is_err(), "{raw:?} must be refused");
        }
    }

    /// A one-shot server that answers every request with the same raw response.
    fn serve(response: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let mut r = BufReader::new(sock.try_clone().expect("clone"));
                let mut line = String::new();
                while r.read_line(&mut line).unwrap_or(0) > 0 {
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    line.clear();
                }
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            }
        });
        format!("http://{addr}")
    }

    fn client(base: String) -> Client {
        Client {
            http: crate::client::net::http_client(crate::client::net::Profile::Control),
            base,
            token: None,
        }
    }

    /// A 200 that is not JSON is an ERROR, not an empty payload.
    ///
    /// Regression: the body was parsed with `unwrap_or(Value::Null)` on both
    /// branches, so a proxy or a stray web server answering 200 with HTML was
    /// folded into the snapshot as a successful fetch. The console announced
    /// "reconnected" and drew every widget empty — a positions board that could
    /// not be told from "you hold nothing".
    #[tokio::test]
    async fn a_success_that_is_not_json_is_an_error() {
        let body = "<html><body>Captive portal: sign in</body></html>";
        let resp: &'static str = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        );
        let c = client(serve(resp));
        let err = c.fetch_route("/account").await.expect_err("refused");
        let msg = err.to_string();
        assert!(msg.contains("/account"), "names the route: {msg}");
        assert!(msg.contains("did not answer with JSON"), "{msg}");
    }

    /// An empty 2xx body is still a success — a write with nothing to say.
    #[tokio::test]
    async fn an_empty_success_body_is_not_an_error() {
        let c = client(serve("HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n"));
        assert_eq!(
            c.fetch_route("/whatever").await.expect("accepted"),
            Value::Null
        );
    }

    /// A non-2xx still reports the API's own words.
    #[tokio::test]
    async fn an_error_body_keeps_the_servers_message() {
        let body = r#"{"message":"token expired"}"#;
        let resp: &'static str = Box::leak(
            format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        );
        let c = client(serve(resp));
        let msg = c.fetch_route("/account").await.expect_err("refused").to_string();
        assert!(msg.contains("401"), "{msg}");
        assert!(msg.contains("token expired"), "{msg}");
    }
}
