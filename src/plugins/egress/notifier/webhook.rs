//! A generic webhook notifier: POST the notification as JSON to a URL.
//!
//! One HTTP notifier rather than a Telegram one and a Discord one and a Slack
//! one: they differ only in URL and payload shape, and a JSON POST to a
//! user-supplied endpoint covers all three through an incoming-webhook or a
//! tiny relay. Keeping it generic means no venue-shaped notifier code and no
//! per-service credential handling in this crate.

use async_trait::async_trait;
use serde::Serialize;

use crate::core::{Error, Result, Severity};
use crate::plugins::egress::notifier::{Notification, Notifier};

/// POSTs each qualifying notification to a configured URL.
pub struct WebhookNotifier {
    name: String,
    url: String,
    threshold: Severity,
    http: reqwest::Client,
}

/// The JSON body sent to the endpoint. A stable, self-describing shape — the
/// severity travels as a string so the receiver routes without knowing our
/// enum, and the code travels so the receiver can apply its own policy.
#[derive(Serialize)]
struct Payload<'a> {
    code: &'a str,
    severity: &'a str,
    title: &'a str,
    body: &'a str,
    ts: String,
}

impl WebhookNotifier {
    /// `threshold` is the lowest severity worth a POST. A phone-style webhook
    /// passes `Severity::Critical`; a firehose channel passes `Severity::Info`.
    pub fn new(name: impl Into<String>, url: impl Into<String>, threshold: Severity) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("quant/", env!("CARGO_PKG_VERSION")))
            // A short timeout: a slow endpoint must not tie up the drain worker
            // for long, and a dropped alert beats a wedged queue.
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("reqwest client builds with valid settings");
        WebhookNotifier {
            name: name.into(),
            url: url.into(),
            threshold,
            http,
        }
    }
}

#[async_trait]
impl Notifier for WebhookNotifier {
    fn name(&self) -> &str {
        &self.name
    }

    fn threshold(&self) -> Severity {
        self.threshold
    }

    async fn send(&self, n: &Notification) -> Result<()> {
        let payload = Payload {
            code: &n.code,
            severity: n.severity.as_str(),
            title: &n.title,
            body: &n.body,
            ts: n.ts.to_rfc3339(),
        };

        let resp = crate::observability::timed_call("webhook", "notify", async {
            self.http.post(&self.url).json(&payload).send().await
        })
        .await
        // `without_url()` strips the URL from the error before it is formatted
        // into the message the bus logs: a webhook URL (Slack/Discord/Telegram)
        // carries its secret in the path, and reqwest's error Display appends
        // the full URL — so a plain `{e}` would leak that secret to the logs on
        // any timeout/connect failure.
        .map_err(|e| {
            Error::VenueUnavailable(format!("webhook POST failed: {}", e.without_url()))
        })?;

        // A non-2xx from the endpoint is a real delivery failure, surfaced as
        // an error so the bus logs it — but, being returned rather than
        // panicked, it still cannot stop the other notifiers or the loop.
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            return Err(Error::VenueRejected { status, body });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_704_117_600, 0).unwrap()
    }

    #[test]
    fn the_payload_carries_severity_as_a_string() {
        // The receiver routes on this without importing our enum.
        let n = Notification::new("RISK.DAILY_LOSS_HALT", "HALT", "down 5%", now());
        let payload = Payload {
            code: &n.code,
            severity: n.severity.as_str(),
            title: &n.title,
            body: &n.body,
            ts: n.ts.to_rfc3339(),
        };
        let json = serde_json::to_value(&payload).unwrap();
        assert_eq!(json["severity"], "critical");
        assert_eq!(json["code"], "RISK.DAILY_LOSS_HALT");
    }

    #[test]
    fn a_webhook_honours_its_threshold() {
        let hook = WebhookNotifier::new("phone", "http://localhost:0/hook", Severity::Critical);
        let warn = Notification::new("VENUE.UNAVAILABLE", "blip", "", now());
        let crit = Notification::new("RISK.DAILY_LOSS_HALT", "halt", "", now());

        assert!(!hook.wants(&warn), "a warning is below a phone's threshold");
        assert!(hook.wants(&crit));
    }

    /// A webhook URL carries its secret in the path (Slack/Discord/Telegram). A
    /// transport failure must not spill it into the error the bus logs.
    #[tokio::test]
    async fn a_transport_failure_does_not_leak_the_secret_webhook_url() {
        // A fake token stand-in — never a real credential.
        let secret = "NOT-A-REAL-token-abc123";
        let hook = WebhookNotifier::new(
            "phone",
            format!("http://127.0.0.1:1/{secret}"), // port 1 → connection refused
            Severity::Info,
        );
        let n = Notification::new("X", "t", "b", now());
        let err = hook.send(&n).await.expect_err("connect to port 1 fails");
        assert!(
            !err.to_string().contains(secret),
            "the secret URL must not appear in the logged error: {err}"
        );
    }

    // -- the delivered POST, against a mock endpoint (wiremock) ----------------
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// A qualifying notification is POSTed as JSON to the configured URL, and the
    /// endpoint's 2xx makes `send` succeed. The mock also pins the wire contract:
    /// the body carries `code`, `severity` (as a string), `title`, and `body`.
    #[tokio::test]
    async fn a_notification_is_posted_as_json_and_a_2xx_succeeds() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/hook"))
            .and(header("content-type", "application/json"))
            .and(body_partial_json(serde_json::json!({
                "code": "RISK.DAILY_LOSS_HALT",
                "severity": "critical",
                "title": "HALT",
                "body": "down 5%",
            })))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let hook = WebhookNotifier::new("phone", format!("{}/hook", server.uri()), Severity::Info);
        let n = Notification::new("RISK.DAILY_LOSS_HALT", "HALT", "down 5%", now());
        hook.send(&n)
            .await
            .expect("a 2xx endpoint must accept the POST");
        // `.expect(1)` verifies the single POST fired when the server drops.
    }

    /// A non-2xx from the endpoint is a real delivery failure: `send` returns
    /// `VenueRejected` carrying the status and body, so the bus logs it — while
    /// still returning (not panicking) so it cannot stall the drain loop.
    #[tokio::test]
    async fn a_non_2xx_from_the_endpoint_is_a_rejection_with_status_and_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/hook"))
            .respond_with(ResponseTemplate::new(503).set_body_string("channel down"))
            .mount(&server)
            .await;

        let hook = WebhookNotifier::new("phone", format!("{}/hook", server.uri()), Severity::Info);
        let n = Notification::new("VENUE.UNAVAILABLE", "blip", "retrying", now());
        match hook.send(&n).await.unwrap_err() {
            Error::VenueRejected { status, body } => {
                assert_eq!(status, 503);
                assert!(body.contains("channel down"), "body carried: {body}");
            }
            other => panic!("expected VenueRejected, got {other:?}"),
        }
    }

    /// An unreachable endpoint is a transport failure, surfaced as
    /// `VenueUnavailable` rather than a rejection — the connection never landed.
    #[tokio::test]
    async fn an_unreachable_endpoint_is_venue_unavailable() {
        // Port 1 on loopback has nothing listening: the POST cannot connect.
        let hook = WebhookNotifier::new("phone", "http://127.0.0.1:1/hook", Severity::Info);
        let n = Notification::new("VENUE.UNAVAILABLE", "blip", "", now());
        match hook.send(&n).await.unwrap_err() {
            Error::VenueUnavailable(msg) => assert!(msg.contains("webhook POST failed")),
            other => panic!("expected VenueUnavailable, got {other:?}"),
        }
    }

    /// `name` and `threshold` round-trip the constructor arguments — the bus
    /// routes on `threshold`, and logs and `quant status` key off `name`.
    #[test]
    fn name_and_threshold_are_exposed() {
        let hook = WebhookNotifier::new("phone", "http://localhost/hook", Severity::Error);
        assert_eq!(hook.name(), "phone");
        assert_eq!(hook.threshold(), Severity::Error);
    }
}
