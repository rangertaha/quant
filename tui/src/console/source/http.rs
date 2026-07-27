//! The `http` driver: poll a JSON endpoint on the widget's interval.
//!
//! The most general source there is, and the one that makes the console useful
//! without `quant serve` running: anything that answers a GET with JSON becomes
//! a table. The shaping rule is [`shape`](super::shape)'s, shared with the
//! streaming drivers so the same payload draws the same columns whether it
//! arrives by poll or by stream.
//!
//! Configuration is a URL in `dsn`. A bearer token may be named — never
//! written — in `token`; see [`Config::resolve`].

use std::time::Duration;

use super::{Batch, Cancel, Config, DataSource, Sink, SourceError, SourceInfo};
use crate::console::grid::Column;
use crate::console::table::Table;

/// How long a single request may take before it is treated as a failure. Must
/// be bounded: a server that accepts the connection and never answers would
/// otherwise wedge the driver forever, showing `running` with no rows and no
/// error — the exact picture the supervisor exists to prevent.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

pub struct HttpSource {
    cfg: Config,
}

impl HttpSource {
    pub fn new(cfg: &Config) -> HttpSource {
        HttpSource { cfg: cfg.clone() }
    }
}

#[async_trait::async_trait]
impl DataSource for HttpSource {
    fn describe(&self) -> SourceInfo {
        SourceInfo {
            name: self.cfg.name.clone(),
            // The shape is not knowable until a payload arrives; the first poll
            // sends the real columns.
            columns: Vec::new(),
        }
    }

    async fn run(&mut self, sink: Sink, mut cancel: Cancel) -> Result<(), SourceError> {
        let url = Config::resolve(&self.cfg.dsn)?;
        if url.trim().is_empty() {
            return Err(SourceError::config("no URL configured (set `dsn`)"));
        }
        let token = Config::resolve(&self.cfg.token)?;
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(SourceError::transient)?;

        // Columns are sent once, from the first payload that has any. Resending
        // them every poll would reset the operator's column widths and hidden
        // set on every tick.
        let mut declared: Option<Vec<Column>> = None;

        loop {
            if cancel.is_cancelled() {
                return Ok(());
            }
            let value = fetch(&client, &url, &token).await?;
            let Table { columns, rows } = Table::from_json(&value);
            if declared.as_ref() != Some(&columns) {
                sink.columns(columns.clone());
                declared = Some(columns);
            }
            // A poll result IS the table — replace, so a row deleted upstream
            // does not live on screen forever.
            sink.send(Batch::Replace(rows));

            if !cancel.sleep(self.cfg.every).await {
                return Ok(());
            }
        }
    }
}

/// One request. A non-2xx is transient — a 503 during a deploy should be
/// retried, and a 401 is worth retrying once the operator fixes the token
/// rather than requiring a restart to notice.
pub(crate) async fn fetch(
    client: &reqwest::Client,
    url: &str,
    token: &str,
) -> Result<serde_json::Value, SourceError> {
    let mut req = client.get(url);
    if !token.is_empty() {
        req = req.bearer_auth(token);
    }
    let resp = req.send().await.map_err(SourceError::transient)?;
    let status = resp.status();
    if !status.is_success() {
        // The body often carries the actual reason; a bare "503" sends the
        // operator to the server's logs for something already in hand.
        let body = resp.text().await.unwrap_or_default();
        let detail = body.trim();
        let detail: String = detail.chars().take(200).collect();
        return Err(SourceError::Transient(if detail.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("HTTP {status}: {detail}")
        }));
    }
    let body = resp.text().await.map_err(SourceError::transient)?;
    serde_json::from_str(&body).map_err(|e| {
        // Distinguish "the server is broken" from "this is not a JSON
        // endpoint": an HTML error page parsed as JSON gives a useless
        // "expected value at line 1".
        let head: String = body.trim_start().chars().take(60).collect();
        SourceError::Transient(format!("response is not JSON ({e}): {head}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::source::{State, Supervisor};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    /// A one-shot HTTP server that answers every request with the same thing.
    /// Enough to drive the driver without pulling a server framework into a
    /// crate that deliberately has none.
    fn serve(response: &'static str, times: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            for _ in 0..times {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                // Read the request line and headers so the client is not
                // writing into a closed socket.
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

    fn ok_body(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    async fn drain_until(
        sup: &mut Supervisor,
        name: &str,
        f: impl Fn(&super::super::Service) -> bool,
    ) {
        for _ in 0..400 {
            sup.drain();
            if sup.get(name).is_some_and(&f) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "never held; state {:?}",
            sup.get(name).map(|s| s.state().clone())
        );
    }

    #[tokio::test]
    async fn a_json_endpoint_becomes_a_table() {
        let body = ok_body(r#"{"bots":[{"name":"band1","state":"RUNNING"}]}"#);
        let url = serve(Box::leak(body.into_boxed_str()), 4);
        let mut sup = Supervisor::new();
        let mut cfg = Config::new("feed", "http");
        cfg.dsn = url;
        cfg.every = Duration::from_millis(50);
        sup.start(cfg);

        drain_until(&mut sup, "feed", |s| !s.rows().is_empty()).await;
        let svc = sup.get("feed").expect("svc");
        assert_eq!(*svc.state(), State::Running);
        assert_eq!(svc.rows()[0].key, "band1");
        assert_eq!(
            svc.columns()
                .iter()
                .map(|c| c.title.as_str())
                .collect::<Vec<_>>(),
            ["name", "state"]
        );
    }

    #[tokio::test]
    async fn an_empty_dsn_is_a_config_error_not_an_endless_retry() {
        let mut sup = Supervisor::new();
        sup.start(Config::new("nowhere", "http"));
        drain_until(&mut sup, "nowhere", |s| {
            matches!(s.state(), State::Failed { .. })
        })
        .await;
        assert!(sup
            .get("nowhere")
            .expect("svc")
            .state()
            .error()
            .is_some_and(|e| e.contains("dsn")));
    }

    #[tokio::test]
    async fn an_unset_token_variable_names_itself_rather_than_sending_an_empty_one() {
        let mut cfg = Config::new("secured", "http");
        cfg.dsn = "http://127.0.0.1:1/".into();
        cfg.token = "$QUANTUI_TEST_MISSING_TOKEN".into();
        let mut sup = Supervisor::new();
        sup.start(cfg);
        drain_until(&mut sup, "secured", |s| {
            matches!(s.state(), State::Failed { .. })
        })
        .await;
        let err = sup
            .get("secured")
            .expect("svc")
            .state()
            .error()
            .unwrap_or_default()
            .to_string();
        assert!(
            err.contains("QUANTUI_TEST_MISSING_TOKEN"),
            "an empty string must never be quietly used as a credential: {err}"
        );
    }

    #[tokio::test]
    async fn a_server_error_carries_the_body_into_the_status() {
        let body =
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 17\r\n\r\ndatabase is down\n";
        let url = serve(body, 8);
        let mut cfg = Config::new("down", "http");
        cfg.dsn = url;
        let mut sup = Supervisor::new();
        sup.start(cfg);
        drain_until(&mut sup, "down", |s| {
            matches!(s.state(), State::Retrying { .. } | State::Failed { .. })
        })
        .await;
        let err = sup
            .get("down")
            .expect("svc")
            .state()
            .error()
            .unwrap_or_default()
            .to_string();
        assert!(err.contains("503"), "{err}");
        assert!(
            err.contains("database is down"),
            "the reason the server gave is in hand, not in its logs: {err}"
        );
    }

    #[tokio::test]
    async fn an_html_error_page_says_so_instead_of_a_json_parser_riddle() {
        let body = "HTTP/1.1 200 OK\r\nContent-Length: 22\r\n\r\n<html>Bad Gateway</html>";
        let url = serve(body, 8);
        let mut cfg = Config::new("proxy", "http");
        cfg.dsn = url;
        let mut sup = Supervisor::new();
        sup.start(cfg);
        drain_until(&mut sup, "proxy", |s| s.state().error().is_some()).await;
        let err = sup
            .get("proxy")
            .expect("svc")
            .state()
            .error()
            .unwrap_or_default()
            .to_string();
        assert!(err.contains("not JSON"), "{err}");
        assert!(
            err.contains("<html>"),
            "the operator sees what came back: {err}"
        );
    }
}
