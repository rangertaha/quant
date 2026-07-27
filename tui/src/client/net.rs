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
//!
//! Add policy (proxies, user-agent, retry, connection limits) HERE and every
//! caller inherits it.
//!
//! This is the console's copy, trimmed to what a terminal client needs: the
//! websocket half of the engine's `net` module is gone, because the console
//! speaks only HTTP to the control plane.

use std::time::Duration;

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
