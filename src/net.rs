//! Shared network building blocks.
//!
//! **Every outbound connection in the system is constructed here.** Before this
//! module each call site built its own `reqwest::Client` — seventeen of them,
//! with five different timeout values — and three had no timeout at all,
//! including the 2FA validator that gates the kill switch. A policy that every
//! call site must remember is a policy that call sites forget.
//!
//! So the guarantees are structural rather than conventional:
//!
//! - [`http_client`] ALWAYS sets a request timeout and a connect timeout. There
//!   is no way to obtain a client here without one.
//! - [`ws_connect`] ALWAYS bounds the handshake, and records it, so a
//!   black-holed host fails fast instead of hanging a feed.
//! - Both report latency/outcome through [`crate::observability`], so new
//!   callers are instrumented by construction rather than by remembering to be.
//!
//! Add policy (proxies, user-agent, retry, connection limits) HERE and every
//! caller inherits it.

use std::time::Duration;

use crate::core::{Error, Result};

/// What a connection is *for*. The purpose picks the timeouts, so a call site
/// declares its intent instead of inventing a number — and the numbers stay
/// comparable across the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Interactive UI polling: a human is waiting and re-polls anyway. Shortest
    /// bound, so a stalled server never freezes a screen.
    Ui,
    /// Control-plane calls (CLI, console, auth/2FA validation). Must fail
    /// promptly: these sit between an operator and an action.
    Control,
    /// Outbound notifications and order/egress APIs.
    Egress,
    /// Venue REST (quotes, candles). Venues are occasionally slow under load.
    Venue,
    /// Bulk reads (large backfills, analytics queries) where a longer wait is
    /// legitimate work rather than a stall.
    Bulk,
}

impl Profile {
    /// The total request budget for this profile.
    pub fn timeout(self) -> Duration {
        match self {
            Profile::Ui => Duration::from_secs(5),
            Profile::Control => Duration::from_secs(10),
            Profile::Egress => Duration::from_secs(15),
            Profile::Venue => Duration::from_secs(20),
            Profile::Bulk => Duration::from_secs(30),
        }
    }

    /// The TCP/TLS handshake budget. Always well under the request budget: a
    /// host that will not *connect* should be given up on quickly, whatever the
    /// overall allowance.
    pub fn connect_timeout(self) -> Duration {
        Duration::from_secs(5).min(self.timeout())
    }

    /// A short, stable label for metrics/logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Ui => "ui",
            Profile::Control => "control",
            Profile::Egress => "egress",
            Profile::Venue => "venue",
            Profile::Bulk => "bulk",
        }
    }
}

/// Build an HTTP client for `profile`.
///
/// Infallible by design: a failure to build a client is a programming error in
/// the settings, not a runtime condition a caller can handle — and returning a
/// `Result` here would tempt call sites back into `unwrap_or_default()`, which
/// is precisely how a client without a timeout gets created.
pub fn http_client(profile: Profile) -> reqwest::Client {
    reqwest::Client::builder()
        // Several exchanges reject requests without a descriptive User-Agent,
        // and an operator reading a venue's logs should be able to tell which
        // client called. Set once here so no adapter can forget it.
        .user_agent(concat!("quant/", env!("CARGO_PKG_VERSION")))
        .timeout(profile.timeout())
        .connect_timeout(profile.connect_timeout())
        .build()
        // A default client honours no timeout, so falling back to one silently
        // would reintroduce the very bug this module exists to prevent. The
        // settings above are constants: this cannot fail in practice.
        .expect("http client builds with constant settings")
}

/// The handshake budget for a websocket feed. Separate from a read-idle bound,
/// which catches a socket that goes silent AFTER connecting; this one catches a
/// host that never completes the handshake at all. (The venue adapters that
/// carried the read-idle constant went with `plugins`; the distinction still
/// applies to any feed built on this client.)
pub const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Connect a websocket, bounded and instrumented.
///
/// `target` is a low-cardinality label (the venue/feed name) for the metrics.
/// Replaces the bare `connect_async` that every adapter used to call: those had
/// no timeout, so a black-holed host left the feed waiting on the OS default —
/// minutes, or forever.
pub async fn ws_connect<R>(
    request: R,
    target: &'static str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
>
where
    R: tokio_tungstenite::tungstenite::client::IntoClientRequest + Unpin,
{
    ws_connect_within(request, target, WS_CONNECT_TIMEOUT).await
}

/// [`ws_connect`] with an explicit bound. Production callers use `ws_connect`
/// (one bound, system-wide); this exists so the timeout path itself can be
/// tested in milliseconds instead of being taken on trust.
pub async fn ws_connect_within<R>(
    request: R,
    target: &'static str,
    within: Duration,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
>
where
    R: tokio_tungstenite::tungstenite::client::IntoClientRequest + Unpin,
{
    let started = std::time::Instant::now();
    let attempt = tokio::time::timeout(within, tokio_tungstenite::connect_async(request));
    let outcome = match attempt.await {
        Ok(Ok((ws, _resp))) => {
            crate::observability::net_call(target, "ws_connect", "ok", started.elapsed());
            return Ok(ws);
        }
        // A rejected handshake is classified HERE so every feed agrees: an auth
        // failure is NOT retryable, and must not be dressed up as
        // `VenueUnavailable` — the reconnect loop would then retry forever
        // against credentials that will never work. (This classification used to
        // live in one adapter; folding it into the block gives every feed the
        // same, correct behaviour.)
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp)))
            if resp.status() == 401 || resp.status() == 403 =>
        {
            Err(Error::Other(anyhow::anyhow!(
                "VENUE.AUTH_FAILED: {target} rejected the handshake ({})",
                resp.status()
            )))
        }
        Ok(Err(e)) => Err(Error::VenueUnavailable(format!("websocket connect: {e}"))),
        Err(_elapsed) => Err(Error::VenueUnavailable(format!(
            // Milliseconds, not seconds: a sub-second bound would otherwise
            // report "timed out after 0s".
            "websocket connect timed out after {}ms",
            within.as_millis()
        ))),
    };
    let label = if matches!(&outcome, Err(Error::VenueUnavailable(m)) if m.contains("timed out")) {
        "timeout"
    } else {
        "error"
    };
    crate::observability::net_call(target, "ws_connect", label, started.elapsed());
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every profile yields a client with BOTH bounds set, and the connect
    /// budget never exceeds the total budget — the invariant that makes it
    /// impossible to construct an unbounded client through this module.
    #[test]
    fn every_profile_is_bounded_and_ordered() {
        for p in [
            Profile::Ui,
            Profile::Control,
            Profile::Egress,
            Profile::Venue,
            Profile::Bulk,
        ] {
            assert!(p.timeout() > Duration::ZERO, "{p:?} has a request bound");
            assert!(
                p.connect_timeout() <= p.timeout(),
                "{p:?}: connect budget must not exceed the request budget"
            );
            // Constructing must not panic for any profile.
            let _ = http_client(p);
        }
        // The ordering is the documented intent: interactive < control < bulk.
        assert!(Profile::Ui.timeout() < Profile::Control.timeout());
        assert!(Profile::Control.timeout() < Profile::Venue.timeout());
        assert!(Profile::Venue.timeout() < Profile::Bulk.timeout());
    }

    /// A refused connection is reported as a named venue error.
    #[tokio::test]
    async fn ws_connect_reports_a_refused_connection() {
        let r = ws_connect("ws://127.0.0.1:1/", "test").await;
        match r {
            Err(Error::VenueUnavailable(m)) => assert!(m.contains("websocket connect"), "{m}"),
            other => panic!("expected a venue error, got {other:?}"),
        }
    }

    /// THE case the bound exists for: a host that ACCEPTS the TCP connection and
    /// then never completes the handshake. Without a bound this waits on the OS
    /// default — minutes, or forever — and the feed never starts or reconnects.
    #[tokio::test]
    async fn ws_connect_times_out_on_a_black_hole_host() {
        // A listener that accepts and then says nothing, ever.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _accepter = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                held.push(sock); // keep it open, never respond
            }
        });

        let started = std::time::Instant::now();
        let r = ws_connect_within(
            format!("ws://{addr}/").as_str(),
            "blackhole",
            Duration::from_millis(150),
        )
        .await;
        let elapsed = started.elapsed();

        match r {
            Err(Error::VenueUnavailable(m)) => {
                assert!(m.contains("timed out"), "named as a timeout: {m}")
            }
            other => panic!("a silent host must time out, got {other:?}"),
        }
        assert!(
            elapsed < Duration::from_secs(5),
            "failed on OUR bound, not the OS default: {elapsed:?}"
        );
    }
}
