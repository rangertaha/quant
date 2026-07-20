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

        let resp = self
            .http
            .post(&self.url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| Error::VenueUnavailable(format!("webhook POST failed: {e}")))?;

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
}
