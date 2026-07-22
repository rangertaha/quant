//! `quant docs` — the API reference, served locally.
//!
//! One canonical OpenAPI spec (`docs/interfaces/api/openapi.yaml`) is embedded in the
//! binary and rendered by three surfaces that must never drift: this standalone
//! `quant docs` server, the `/docs` + `/openapi.yaml` routes on `quant serve`,
//! and the GitHub Pages site — all read the SAME bytes.
//!
//! The viewer is [Redoc], loaded from a CDN; the raw spec at `/openapi.yaml`
//! works offline and against any OpenAPI tooling, so the CDN is a convenience
//! for the browsable page, never a dependency of the contract.
//!
//! [Redoc]: https://github.com/Redocly/redoc

use axum::response::Html;
use axum::routing::get;
use axum::Router;

use crate::core::Result;

/// The canonical OpenAPI 3.1 spec, embedded at compile time. The single source
/// of truth for the REST contract — served here, on `quant serve`, and on Pages.
pub const OPENAPI_YAML: &str = include_str!("../../docs/interfaces/api/openapi.yaml");

/// A self-contained Redoc page pointing at `/openapi.yaml` (an absolute path, so
/// it renders whether mounted at `/` here or at `/docs` on the control plane).
pub const REDOC_HTML: &str = r#"<!doctype html>
<html>
<head>
  <meta charset="utf-8"/>
  <title>quant API reference</title>
  <meta name="viewport" content="width=device-width, initial-scale=1"/>
  <style>body { margin: 0; padding: 0; }</style>
</head>
<body>
  <redoc spec-url="/openapi.yaml"></redoc>
  <script src="https://cdn.jsdelivr.net/npm/redoc@2/bundles/redoc.standalone.js"></script>
</body>
</html>
"#;

/// The spec as a response with the right content type.
pub async fn openapi_yaml() -> impl axum::response::IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "application/yaml")],
        OPENAPI_YAML,
    )
}

/// The browsable reference page.
pub async fn redoc_page() -> Html<&'static str> {
    Html(REDOC_HTML)
}

/// Router for the standalone `quant docs` server: the viewer at `/`, the spec at
/// `/openapi.yaml`.
pub fn router() -> Router {
    Router::new()
        .route("/", get(redoc_page))
        .route("/openapi.yaml", get(openapi_yaml))
}

/// Serve the reference on `bind` until interrupted.
pub async fn serve(bind: &str) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let addr = listener.local_addr()?;
    println!("  quant API reference → http://{addr}");
    println!("  raw spec           → http://{addr}/openapi.yaml");
    axum::serve(listener, router())
        .await
        .map_err(|e| crate::core::Error::Other(e.into()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The embedded spec is a real OpenAPI document, not an empty include.
    #[test]
    fn the_spec_is_embedded_and_well_formed() {
        assert!(
            OPENAPI_YAML.starts_with("openapi: 3."),
            "has an OpenAPI version"
        );
        assert!(OPENAPI_YAML.contains("title: quant control-plane API"));
        // A spot-check that key paths are documented.
        for path in ["/health", "/runs", "/jobs", "/commands", "/secrets"] {
            assert!(
                OPENAPI_YAML.contains(&format!("{path}:")),
                "spec documents {path}"
            );
        }
    }

    /// The Redoc page points at the spec by an absolute path, so it works both
    /// here (mounted at `/`) and at `/docs` on the control plane.
    #[test]
    fn the_viewer_points_at_the_spec() {
        assert!(REDOC_HTML.contains(r#"spec-url="/openapi.yaml""#));
    }
}
