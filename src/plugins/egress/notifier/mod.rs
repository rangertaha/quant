//! Notifiers, and the bus that feeds them without ever blocking the loop.
//!
//! A notifier turns a status code into an alert on some channel — a log line, a
//! webhook, a phone. Two rules from docs/guide/extending.md shape everything here:
//!
//! 1. **Route by severity, never by string.** A notifier declares a threshold;
//!    the bus decides what reaches it from the code's `Severity`, computed once
//!    in `core::status`. No notifier greps a message.
//! 2. **A notifier must never block or fail the event loop.** Sending happens
//!    off the hot path through a bounded queue that *drops with a warning* when
//!    full. A wedged webhook slows nothing; a trading engine does not wait on
//!    Telegram.
//!
//! **Wired into `serve`.** When `[notifier].enabled`, `serve` builds a
//! `NotificationBus` (a [`LogNotifier`] always, plus a [`WebhookNotifier`] when
//! `QUANT_NOTIFIER_WEBHOOK` holds a POST URL), spawns its worker, and attaches
//! it to the supervisor via `Supervisor::set_notifier`. Gate rejections are
//! pushed onto the bus rate-limited per code by a time cooldown (a stuck halt
//! re-pages at most once per window instead of every bar — a time cooldown, so
//! no order-flow interleaving can defeat it), and the account halts that arise
//! off the gate path (`RISK.UNVALUABLE_MARK`) via `Supervisor::alert`, which
//! shares the same throttle. The bus routes by severity:
//! every gate reject is Error or Critical, so at the default `critical` threshold
//! only the halts (`DAILY_LOSS_HALT`, `KILL_SWITCH`, `UNVALUABLE_MARK`) page while
//! routine Error rejects (rate limit, concentration) stay quiet unless the
//! threshold is lowered to `error`. Off by default (`None` sink = no-op).
//! Instantiating a notifier from `PluginKind::Notifier` config (rather than the
//! env var) remains a follow-up.

pub mod webhook;

pub use webhook::WebhookNotifier;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::core::{severity_of, Result, Severity};

/// One thing worth telling a human (or a channel) about.
///
/// Built from a status code, which is what carries the severity — the title and
/// body are for the human, the `code` is for the routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub code: String,
    pub severity: Severity,
    pub title: String,
    pub body: String,
    pub ts: DateTime<Utc>,
}

impl Notification {
    /// Build a notification, deriving severity from the code so a caller cannot
    /// accidentally mislabel a `RISK.DAILY_LOSS_HALT` as `Info`.
    pub fn new(
        code: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
        ts: DateTime<Utc>,
    ) -> Self {
        let code = code.into();
        let severity = severity_of(&code);
        Notification {
            code,
            severity,
            title: title.into(),
            body: body.into(),
            ts,
        }
    }
}

/// A channel an alert can be sent on.
///
/// `send` is fallible and async — a webhook can time out. The bus is what makes
/// that failure harmless: it logs and moves on, so one dead channel never
/// silences the others or stalls the loop.
#[async_trait]
pub trait Notifier: Send + Sync {
    /// A stable name, for logs and `quant status`.
    fn name(&self) -> &str;

    /// The lowest severity this channel wants. A phone notifier sets `Critical`
    /// so a retryable venue blip never wakes anyone; a log notifier sets `Info`
    /// and records everything.
    fn threshold(&self) -> Severity;

    async fn send(&self, n: &Notification) -> Result<()>;

    /// Whether `n` should reach this notifier. Not overridable by design — the
    /// threshold is the only knob, so routing cannot drift into string matching.
    fn wants(&self, n: &Notification) -> bool {
        n.severity >= self.threshold()
    }
}

/// A notifier that writes to the tracing log at the matching level.
///
/// Always present, threshold `Info`: whatever else is configured, every
/// notification lands in the log, which is the one channel that cannot itself
/// page out or time out.
pub struct LogNotifier {
    threshold: Severity,
}

impl Default for LogNotifier {
    fn default() -> Self {
        LogNotifier {
            threshold: Severity::Info,
        }
    }
}

impl LogNotifier {
    pub fn new(threshold: Severity) -> Self {
        LogNotifier { threshold }
    }
}

#[async_trait]
impl Notifier for LogNotifier {
    fn name(&self) -> &str {
        "log"
    }

    fn threshold(&self) -> Severity {
        self.threshold
    }

    async fn send(&self, n: &Notification) -> Result<()> {
        // The log LEVEL follows the severity, so existing log filters and
        // dashboards route alerts without knowing about this type.
        match n.severity {
            Severity::Info => tracing::info!(code = %n.code, "{}: {}", n.title, n.body),
            Severity::Warn => tracing::warn!(code = %n.code, "{}: {}", n.title, n.body),
            Severity::Error | Severity::Critical => {
                tracing::error!(code = %n.code, severity = %n.severity, "{}: {}", n.title, n.body)
            }
        }
        Ok(())
    }
}

/// Fan a notification out to every notifier that wants it, **concurrently**.
///
/// Concurrency matters within a batch: a wedged channel (a webhook burning its
/// full HTTP timeout) must not delay its siblings — serial dispatch made every
/// other notifier wait behind the slowest one. A failing notifier is logged and
/// skipped, never propagated: an alert about a failure must not itself fail the
/// thing that raised it. Returns how many channels accepted it, for the
/// bounded-bus warning and for tests.
pub async fn dispatch(notifiers: &[Box<dyn Notifier>], n: &Notification) -> usize {
    let sends = notifiers
        .iter()
        .filter(|notifier| notifier.wants(n))
        .map(|notifier| async move {
            match notifier.send(n).await {
                Ok(()) => 1usize,
                Err(e) => {
                    tracing::warn!(
                        notifier = notifier.name(),
                        code = %n.code,
                        "a notifier failed to send; continuing: {e}"
                    );
                    0
                }
            }
        });
    futures_util::future::join_all(sends)
        .await
        .into_iter()
        .sum()
}

/// The non-blocking entry point the event loop uses.
///
/// `notify` never awaits and never fails — it `try_send`s onto a bounded queue
/// and, if the queue is full, **drops the notification with a warning**. That
/// is the deliberate trade docs/guide/extending.md names: a burst of alerts must not
/// apply backpressure to trading. A background task drains the queue and calls
/// [`dispatch`].
pub struct NotificationBus {
    tx: tokio::sync::mpsc::Sender<Notification>,
}

impl NotificationBus {
    /// Create the bus and the worker future that drains it. The caller spawns
    /// the worker; keeping it un-spawned here means no runtime is required to
    /// *construct* a bus, so it stays testable and its ownership is explicit.
    pub fn new(
        notifiers: Vec<Box<dyn Notifier>>,
        capacity: usize,
    ) -> (Self, impl std::future::Future<Output = ()>) {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Notification>(capacity.max(1));
        let worker = async move {
            while let Some(n) = rx.recv().await {
                dispatch(&notifiers, &n).await;
            }
        };
        (NotificationBus { tx }, worker)
    }

    /// Enqueue an alert. Returns `false` if the queue was full and the
    /// notification was dropped — the caller has already been warned via the
    /// log, and there is nothing useful it can do, so this is advisory.
    pub fn notify(&self, n: Notification) -> bool {
        match self.tx.try_send(n) {
            Ok(()) => true,
            Err(tokio::sync::mpsc::error::TrySendError::Full(dropped)) => {
                // A dropped page loses only the notification, never a trading
                // action (the halt already happened in the gate). But dropping a
                // CRITICAL page — the one that must reach an operator — is logged
                // at ERROR so it is not buried among routine warns; a burst of
                // lower-severity alerts filling this shared FIFO is what causes it.
                if dropped.severity >= Severity::Critical {
                    tracing::error!(
                        code = %dropped.code,
                        "CRITICAL alert dropped: notification queue full"
                    );
                } else {
                    tracing::warn!(
                        code = %dropped.code,
                        "notification queue full; dropping alert rather than blocking the loop"
                    );
                }
                false
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(dropped)) => {
                tracing::warn!(code = %dropped.code, "notification worker gone; alert dropped");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_704_117_600, 0).unwrap()
    }

    /// Captures what it was sent, for assertions.
    struct Recording {
        name: String,
        threshold: Severity,
        seen: Arc<Mutex<Vec<Notification>>>,
    }

    #[async_trait]
    impl Notifier for Recording {
        fn name(&self) -> &str {
            &self.name
        }
        fn threshold(&self) -> Severity {
            self.threshold
        }
        async fn send(&self, n: &Notification) -> Result<()> {
            self.seen.lock().unwrap().push(n.clone());
            Ok(())
        }
    }

    /// Always fails, to prove one dead channel does not stop the others.
    struct Broken;

    #[async_trait]
    impl Notifier for Broken {
        fn name(&self) -> &str {
            "broken"
        }
        fn threshold(&self) -> Severity {
            Severity::Info
        }
        async fn send(&self, _n: &Notification) -> Result<()> {
            Err(crate::core::Error::Other(anyhow::anyhow!("always down")))
        }
    }

    fn recorder(
        name: &str,
        threshold: Severity,
    ) -> (Box<dyn Notifier>, Arc<Mutex<Vec<Notification>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let n = Box::new(Recording {
            name: name.into(),
            threshold,
            seen: seen.clone(),
        }) as Box<dyn Notifier>;
        (n, seen)
    }

    #[test]
    fn severity_is_derived_from_the_code_not_the_caller() {
        let n = Notification::new("RISK.DAILY_LOSS_HALT", "halt", "down 5%", now());
        assert_eq!(n.severity, Severity::Critical);
    }

    /// The whole routing policy: a phone notifier at Critical ignores a warning.
    #[tokio::test]
    async fn a_notifier_only_receives_at_or_above_its_threshold() {
        let (phone, phone_seen) = recorder("phone", Severity::Critical);
        let (logbook, log_seen) = recorder("log", Severity::Info);
        let notifiers = vec![phone, logbook];

        let warn = Notification::new("VENUE.UNAVAILABLE", "blip", "retrying", now());
        let delivered = dispatch(&notifiers, &warn).await;

        assert_eq!(delivered, 1, "only the log wanted a warning");
        assert!(phone_seen.lock().unwrap().is_empty(), "phone stays silent");
        assert_eq!(log_seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_critical_alert_reaches_every_channel() {
        let (phone, phone_seen) = recorder("phone", Severity::Critical);
        let (logbook, log_seen) = recorder("log", Severity::Info);
        let notifiers = vec![phone, logbook];

        let crit = Notification::new("RISK.DAILY_LOSS_HALT", "HALT", "down 5%", now());
        assert_eq!(dispatch(&notifiers, &crit).await, 2);
        assert_eq!(phone_seen.lock().unwrap().len(), 1);
        assert_eq!(log_seen.lock().unwrap().len(), 1);
    }

    /// An alert about a failure must not itself fail the raiser.
    #[tokio::test]
    async fn one_broken_notifier_does_not_stop_the_others() {
        let (good, good_seen) = recorder("good", Severity::Info);
        let notifiers = vec![Box::new(Broken) as Box<dyn Notifier>, good];

        let n = Notification::new("VENUE.AUTH_FAILED", "auth", "bad key", now());
        let delivered = dispatch(&notifiers, &n).await;

        assert_eq!(
            delivered, 1,
            "the broken one is skipped, the good one delivers"
        );
        assert_eq!(good_seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_bus_drains_to_its_notifiers() {
        let (rec, seen) = recorder("rec", Severity::Info);
        let (bus, worker) = NotificationBus::new(vec![rec], 8);
        let handle = tokio::spawn(worker);

        assert!(bus.notify(Notification::new("INFO.X", "hi", "there", now())));

        // Close the queue so the worker finishes, then join it — deterministic,
        // no sleep.
        drop(bus);
        handle.await.unwrap();

        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// A full queue drops rather than blocks — the property that keeps a burst
    /// of alerts off the trading path.
    #[test]
    fn a_full_queue_drops_instead_of_blocking() {
        // Capacity 1, no worker draining: the second enqueue must fail fast.
        let (rec, _seen) = recorder("rec", Severity::Info);
        let (bus, _worker) = NotificationBus::new(vec![rec], 1);

        assert!(
            bus.notify(Notification::new("A.B", "1", "", now())),
            "first fits"
        );
        assert!(
            !bus.notify(Notification::new("A.B", "2", "", now())),
            "second is dropped, not blocked on"
        );
    }

    /// A notify after the worker (and its receiver) is gone is dropped, not an
    /// error the caller must handle — the alert is advisory, and the loop is
    /// already tearing down.
    #[test]
    fn notify_after_the_worker_is_gone_drops_the_alert() {
        let (rec, _seen) = recorder("rec", Severity::Info);
        let (bus, worker) = NotificationBus::new(vec![rec], 8);
        // Dropping the worker future drops the receiver, closing the channel.
        drop(worker);
        assert!(
            !bus.notify(Notification::new("A.B", "gone", "", now())),
            "a closed queue drops rather than surfacing an error"
        );
    }

    // -- LogNotifier: the always-present channel -------------------------------

    /// The log notifier defaults to `Info` (records everything) and `new`
    /// overrides the threshold; it always reports the name `log`.
    #[test]
    fn log_notifier_threshold_and_name() {
        assert_eq!(LogNotifier::default().threshold(), Severity::Info);
        assert_eq!(
            LogNotifier::new(Severity::Error).threshold(),
            Severity::Error
        );
        assert_eq!(LogNotifier::default().name(), "log");
    }

    /// `send` maps every severity to a log line at the matching level and always
    /// succeeds — the log is the one channel that cannot itself fail or time out.
    /// Codes are chosen to hit each `severity` match arm: Info, Warn, Error, and
    /// Critical (the Error|Critical arm is exercised by both of the last two).
    #[tokio::test]
    async fn log_notifier_sends_at_every_severity() {
        let log = LogNotifier::default();
        for code in [
            "COMMAND.DUPLICATE",    // Info
            "VENUE.UNAVAILABLE",    // Warn
            "RISK.POSITION_LIMIT",  // Error (RISK family default)
            "RISK.DAILY_LOSS_HALT", // Critical
        ] {
            let n = Notification::new(code, "t", "b", now());
            log.send(&n).await.expect("the log channel never fails");
        }
    }
}
