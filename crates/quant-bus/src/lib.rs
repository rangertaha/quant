//! # quant-bus
//!
//! The messaging transport for **agent communication**. The agent runs as a
//! request-reply service on a subject; clients (the CLI, a web app, other agents)
//! send requests and get replies — decoupled and location-independent.
//!
//! The backend is **NATS** (`async-nats`), which is exactly the substrate
//! RobustMQ's `mq9` agent protocol runs on ("use any NATS client library
//! directly"). So this works today against a plain `nats-server` and is the
//! on-ramp to RobustMQ/`mq9` (agent registry, semantic discovery, mailboxes)
//! as that matures — same client, richer broker.
//!
//! Everything is behind the [`MessageTransport`] trait, so the broker/protocol is
//! swappable without touching callers.
//!
//! ## What this crate teaches (Rust)
//! - Request-reply messaging over NATS.
//! - A generic async handler (`Fn(Vec<u8>) -> impl Future`) for a service loop.

use anyhow::Result;
use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::StreamExt;

/// Minimal request-reply transport. One method keeps it object-safe and trivially
/// swappable (NATS today; RobustMQ/mq9 or others later).
#[async_trait]
pub trait MessageTransport: Send + Sync {
    /// Send `payload` to `subject` and await exactly one reply.
    async fn request(&self, subject: &str, payload: Vec<u8>) -> Result<Vec<u8>>;
}

/// A NATS-backed transport.
pub struct NatsTransport {
    client: async_nats::Client,
}

impl NatsTransport {
    /// Connect to a NATS-compatible broker (e.g. `nats://127.0.0.1:4222`).
    pub async fn connect(url: &str) -> Result<Self> {
        Ok(NatsTransport {
            client: async_nats::connect(url).await?,
        })
    }

    /// Publish a fire-and-forget message to `subject` (pub/sub fan-out).
    pub async fn publish(&self, subject: &str, payload: Vec<u8>) -> Result<()> {
        self.client
            .publish(subject.to_string(), payload.into())
            .await?;
        self.client.flush().await?;
        Ok(())
    }

    /// Subscribe to `subject`, yielding each message's payload as a stream — for a
    /// monitoring UI (or any consumer) to watch events over NATS.
    pub async fn subscribe(&self, subject: &str) -> Result<BoxStream<'static, Vec<u8>>> {
        let subscription = self.client.subscribe(subject.to_string()).await?;
        Ok(Box::pin(subscription.map(|msg| msg.payload.to_vec())))
    }

    /// Run a request-reply **service** on `subject` until the subscription ends:
    /// for each request, call `handler` and publish its result to the reply box.
    pub async fn serve<F, Fut>(&self, subject: &str, handler: F) -> Result<()>
    where
        F: Fn(Vec<u8>) -> Fut + Send + Sync,
        Fut: std::future::Future<Output = Vec<u8>> + Send,
    {
        let mut subscription = self.client.subscribe(subject.to_string()).await?;
        tracing::info!(subject, "agent service listening over NATS");
        while let Some(message) = subscription.next().await {
            // Only requests (which carry a reply subject) get a response.
            if let Some(reply) = message.reply {
                let response = handler(message.payload.to_vec()).await;
                let _ = self.client.publish(reply, response.into()).await;
                let _ = self.client.flush().await;
            }
        }
        Ok(())
    }
}

#[async_trait]
impl MessageTransport for NatsTransport {
    async fn request(&self, subject: &str, payload: Vec<u8>) -> Result<Vec<u8>> {
        let reply = self
            .client
            .request(subject.to_string(), payload.into())
            .await?;
        Ok(reply.payload.to_vec())
    }
}
