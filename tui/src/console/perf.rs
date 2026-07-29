//! **Frame performance counters** — always collecting, shown on demand.
//!
//! # Why collection is not behind a flag
//!
//! The obvious shape is a `[perf] enabled = false` setting, the way the engine
//! gates its Prometheus surface. That is right for a server, where a scrape
//! endpoint and its cardinality cost real money. It is wrong here, and in a way
//! that only shows up when you need the data: if collection is off by default
//! then every report arrives from a session that was not measuring, and the
//! answer is always "reproduce it with profiling on" — which is exactly when it
//! stops reproducing.
//!
//! So collection is unconditional and only the DISPLAY is a command. The cost
//! is a handful of `Instant::now()` and one screen-sized buffer comparison per
//! frame, against a terminal write that is orders of magnitude more expensive,
//! on a loop that only runs when something asked for a redraw.
//!
//! # What is worth counting in a TUI
//!
//! Not throughput — there is none. The two numbers that matter are how long a
//! frame takes, and **how often the console redraws when nothing changed**. The
//! second is the one that finds real waste: `dirty` is set by a great many
//! places, and a redraw that produces a byte-identical screen is work the
//! operator paid for and did not receive.
//!
//! # The keyed half currently has no producer
//!
//! [`Perf::widget`] and [`Perf::by_widget`] break a slow frame down by SOURCE,
//! so a stall can be NAMED rather than leaving every pane on screen under
//! suspicion. Nothing records into it today: the widget layer that called it
//! was deleted, and [`render::Ctx::measuring`](super::render::Ctx::measuring)
//! still takes the handle but never times anything with it.
//!
//! It is kept, and kept whole, for two reasons. The reporting side is still
//! called — `App::publish_perf` reads [`Perf::by_widget`] every heartbeat — so
//! it cannot go without editing a caller. And the mechanism is generic: a
//! string key and a `Duration`, with nothing about it tied to the trait that
//! used to feed it. When the console is rebuilt on self-describing plugin
//! nodes the same aggregation is what answers "which PANE is slow" or "which
//! SUBSCRIPTION is slow" — a different key, not a different mechanism.
//!
//! The frame half above it is live and measured every frame; only the key is
//! waiting for its next producer.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How many frames the rolling window holds.
///
/// Enough that a p99 means something and small enough that the window still
/// describes what the console is doing NOW — a window over the whole session
/// hides a stall behind an hour of idle frames.
const WINDOW: usize = 240;

/// One key's render cost, aggregated.
///
/// The key was a widget kind; see the module docs — nothing records into it at
/// present, and the next producer is expected to key it by pane or by
/// subscription rather than by widget.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub calls: u64,
    pub total: Duration,
    pub worst: Duration,
}

impl Stat {
    fn add(&mut self, d: Duration) {
        self.calls += 1;
        self.total += d;
        self.worst = self.worst.max(d);
    }

    /// Mean cost per call, or zero when it has never been called.
    ///
    /// `try_from`, not `as`. `Duration::checked_div` takes a `u32` and `calls` is
    /// a `u64`, so the cast truncated: at 2^32 calls it became 0 and the mean
    /// read as zero, sorting the most-rendered widget LAST in `:perf`; just past
    /// it, the mean came out hundreds of millions of times too large and sorted
    /// first. Saturating is the honest answer — a count that large makes the
    /// mean meaningless either way, and a wrong number that sorts confidently is
    /// worse than a small one.
    pub fn mean(&self) -> Duration {
        let calls = u32::try_from(self.calls.max(1)).unwrap_or(u32::MAX);
        self.total.checked_div(calls).unwrap_or_default()
    }
}

/// Rolling frame counters for the whole console.
#[derive(Debug, Default)]
pub struct Perf {
    /// The last [`WINDOW`] frame durations, oldest first.
    frames: std::collections::VecDeque<Duration>,
    /// Frames drawn since start.
    pub drawn: u64,
    /// Of those, the ones that produced a screen identical to the one before.
    ///
    /// Pure waste: something set `dirty`, the whole tree was walked, every
    /// widget rendered, and the operator saw exactly what they were already
    /// looking at.
    pub wasted: u64,
    /// Render cost by key. **No producer right now** — see the module docs.
    widgets: BTreeMap<String, Stat>,
    /// When the window started, for a frames-per-second figure that is measured
    /// rather than assumed.
    since: Option<Instant>,
}

impl Perf {
    pub fn new() -> Perf {
        Perf::default()
    }

    /// Record a completed frame. `changed` is false when the frame produced the
    /// same screen as the one before it.
    pub fn frame(&mut self, took: Duration, changed: bool) {
        if self.since.is_none() {
            self.since = Some(Instant::now());
        }
        self.drawn += 1;
        if !changed {
            self.wasted += 1;
        }
        if self.frames.len() == WINDOW {
            self.frames.pop_front();
        }
        self.frames.push_back(took);
    }

    /// Record one keyed render call.
    ///
    /// **Currently has no caller.** The widget layer that used to call it was
    /// deleted; the mechanism is kept because [`Perf::by_widget`] is still read
    /// and because the key is just a string — see the module docs.
    pub fn widget(&mut self, kind: &str, took: Duration) {
        self.widgets.entry(kind.to_string()).or_default().add(took);
    }

    /// The window's median frame time.
    pub fn p50(&self) -> Duration {
        self.percentile(50)
    }

    /// The window's 99th-percentile frame time — the stalls, which is what an
    /// operator actually feels. A mean hides them by construction.
    pub fn p99(&self) -> Duration {
        self.percentile(99)
    }

    fn percentile(&self, p: usize) -> Duration {
        if self.frames.is_empty() {
            return Duration::ZERO;
        }
        let mut v: Vec<Duration> = self.frames.iter().copied().collect();
        v.sort_unstable();
        // Nearest-rank, clamped: with a short window `p99` and `p50` can name
        // the same sample, which is honest — there is no 99th percentile of
        // four frames, and interpolating one would invent precision.
        let rank = (p * v.len()).div_ceil(100).max(1);
        v[(rank - 1).min(v.len() - 1)]
    }

    /// Frames in the window.
    pub fn sampled(&self) -> usize {
        self.frames.len()
    }

    /// Measured frames per second since the first frame, or `None` before there
    /// is enough elapsed time to divide by.
    pub fn fps(&self) -> Option<f64> {
        let since = self.since?;
        let secs = since.elapsed().as_secs_f64();
        (secs > 0.5).then(|| self.drawn as f64 / secs)
    }

    /// Keyed costs, worst mean first — the ordering an operator wants, since
    /// the question is always "which one is slow".
    ///
    /// Read live by `App::publish_perf`, and empty until something calls
    /// [`Perf::widget`] again.
    pub fn by_widget(&self) -> Vec<(String, Stat)> {
        let mut v: Vec<(String, Stat)> = self
            .widgets
            .iter()
            .map(|(k, s)| (k.clone(), *s))
            .collect();
        v.sort_by(|a, b| b.1.mean().cmp(&a.1.mean()).then_with(|| a.0.cmp(&b.0)));
        v
    }

    /// Forget everything — `:perf reset`, for measuring one operation rather
    /// than a whole session.
    pub fn reset(&mut self) {
        *self = Perf::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_that_changed_nothing_counts_as_wasted() {
        let mut p = Perf::new();
        p.frame(Duration::from_millis(1), true);
        p.frame(Duration::from_millis(1), false);
        p.frame(Duration::from_millis(1), false);
        assert_eq!(p.drawn, 3);
        assert_eq!(p.wasted, 2, "the redraws that produced the same screen");
    }

    /// The window is bounded, and it holds the RECENT frames — a window that
    /// kept the oldest would describe a console that has since stopped doing
    /// whatever it was doing.
    #[test]
    fn the_window_is_bounded_and_keeps_the_recent_frames() {
        let mut p = Perf::new();
        for i in 0..(WINDOW + 50) {
            p.frame(Duration::from_micros(i as u64), true);
        }
        assert_eq!(p.sampled(), WINDOW, "bounded");
        assert_eq!(p.drawn as usize, WINDOW + 50, "but the total is not");
        // The oldest 50 are gone, so the smallest sample is the 50th.
        assert_eq!(
            p.percentile(0),
            Duration::from_micros(50),
            "the early frames aged out"
        );
    }

    /// p99 names a stall that p50 does not — which is the whole reason both are
    /// reported.
    #[test]
    fn p99_sees_the_stall_that_p50_hides() {
        let mut p = Perf::new();
        for _ in 0..98 {
            p.frame(Duration::from_millis(1), true);
        }
        // TWO slow frames in a hundred. Nearest-rank p99 is the 99th sample, so
        // a stall has to recur at roughly 1% to be a 99th percentile at all —
        // one in a hundred is the 100th sample and p99 correctly does not
        // report it. That is what a percentile means; `worst` is the statistic
        // for a single outlier, and `by_widget` carries it.
        p.frame(Duration::from_millis(500), true);
        p.frame(Duration::from_millis(500), true);
        assert_eq!(p.p50(), Duration::from_millis(1));
        assert_eq!(p.p99(), Duration::from_millis(500), "the stall shows");
    }

    /// With too few frames to have a 99th percentile, it reports a real sample
    /// rather than inventing one.
    #[test]
    fn a_short_window_does_not_invent_precision() {
        let mut p = Perf::new();
        p.frame(Duration::from_millis(2), true);
        assert_eq!(p.p50(), Duration::from_millis(2));
        assert_eq!(p.p99(), Duration::from_millis(2));
        assert_eq!(Perf::new().p50(), Duration::ZERO, "and none at all is zero");
    }

    #[test]
    fn widgets_are_ranked_by_what_they_cost_per_call() {
        let mut p = Perf::new();
        // `bots` is called far more often but is cheap; `news` is the slow one.
        for _ in 0..100 {
            p.widget("bots", Duration::from_micros(10));
        }
        p.widget("news", Duration::from_millis(5));
        let ranked = p.by_widget();
        assert_eq!(ranked[0].0, "news", "worst MEAN first, not worst total");
        assert_eq!(ranked[0].1.calls, 1);
        assert_eq!(ranked[1].1.calls, 100);
        assert_eq!(ranked[1].1.mean(), Duration::from_micros(10));
    }
}
