//! The frontier merge — deterministic fan-in across many sources.
//!
//! Each service feeds its own **lane**. A lane's *watermark* is the highest
//! timestamp it has shown; the **frontier** is the minimum watermark over the
//! lanes still running. An event at ts `T` is released only when the frontier
//! is strictly past `T` (or every lane has finished) — which guarantees every
//! event with that timestamp, from every lane, has already arrived. Order
//! within a release is total and deterministic: `(ts, lane index, per-lane
//! arrival sequence)`.
//!
//! Releases happen one **timestamp tier** at a time (all events sharing the
//! globally-next ts), so the runtime's rounds — and therefore the EventLog —
//! are canonical: how the scheduler happened to batch arrivals cannot change
//! what a round contains.
//!
//! Contract per lane: timestamps are **non-decreasing**. A regressing ts (a
//! late event) is kept but ordered AT the lane's watermark, and warned — data
//! is never silently dropped, and order never goes backwards.
//!
//! **Bounded lateness** (opt-in, for live feeds): a stalled live source would
//! stall the frontier forever. With [`with_lateness`](FrontierMerge::with_lateness)
//! set, a lane silent past the bound (and holding nothing) defers to the
//! fastest lane — its watermark advances so the stream proceeds. This TRADES
//! DETERMINISM FOR LIVENESS: a revived lane's older events are late-clamped
//! (kept, warned, never reordered backwards). It is the operator's choice,
//! never a default — replay/finite runs stay strict and deterministic.

use std::collections::VecDeque;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::dataflow::event::Event;

struct Lane {
    id: String,
    rx: mpsc::Receiver<Event>,
    /// `(arrival seq, effective ts, event)` — effective ts is the ordering key
    /// (equals the event ts unless the lane regressed).
    buf: VecDeque<(u64, i64, Event)>,
    watermark: i64,
    seq: u64,
    done: bool,
    /// Last time this lane produced anything — drives the lateness bound.
    last_activity: Instant,
}

/// Pull everything currently available on ONE lane into its buffer, advancing
/// the lane watermark (a regressing event is clamped to the watermark, never
/// dropped). Marks the lane done when its channel has disconnected. Shared by
/// `poll` and `remove_lane` so a retiring lane drains exactly like a live one.
fn drain_lane(lane: &mut Lane) {
    loop {
        match lane.rx.try_recv() {
            Ok(ev) => {
                lane.last_activity = Instant::now();
                let eff = if ev.ts < lane.watermark {
                    tracing::warn!(
                        lane = %lane.id,
                        ts = ev.ts,
                        watermark = lane.watermark,
                        "FRONTIER.LATE_EVENT: ordered at the lane watermark"
                    );
                    lane.watermark
                } else {
                    lane.watermark = ev.ts;
                    ev.ts
                };
                lane.buf.push_back((lane.seq, eff, ev));
                lane.seq += 1;
            }
            Err(mpsc::error::TryRecvError::Empty) => break,
            Err(mpsc::error::TryRecvError::Disconnected) => {
                lane.done = true;
                break;
            }
        }
    }
}

/// Deterministic fan-in over per-service lanes.
pub struct FrontierMerge {
    lanes: Vec<Lane>,
    /// The highest tier ts released so far — where a lane added MID-RUN joins.
    released: i64,
    /// Bounded lateness: a lane silent past this defers to the fastest lane.
    /// `None` (the default) = strict determinism.
    lateness: Option<Duration>,
}

impl FrontierMerge {
    pub fn new(lanes: Vec<(String, mpsc::Receiver<Event>)>) -> Self {
        FrontierMerge {
            lanes: lanes
                .into_iter()
                .map(|(id, rx)| Lane {
                    id,
                    rx,
                    buf: VecDeque::new(),
                    watermark: i64::MIN,
                    seq: 0,
                    done: false,
                    last_activity: Instant::now(),
                })
                .collect(),
            released: i64::MIN,
            lateness: None,
        }
    }

    /// Opt in to bounded lateness — the liveness/determinism trade for live
    /// feeds. See the module docs; never enabled for replay.
    pub fn with_lateness(mut self, bound: Duration) -> Self {
        self.lateness = Some(bound);
        self
    }

    /// In-place variant of [`with_lateness`](Self::with_lateness).
    pub fn set_lateness(&mut self, bound: Duration) {
        self.lateness = Some(bound);
    }

    /// Add a lane MID-RUN (a live-reconciled source). It joins at the released
    /// watermark, NOT `i64::MIN` — a silent newcomer must not stall the whole
    /// stream, and it cannot rewind time: anything it emits below the join
    /// point is late-clamped like any regressing event.
    pub fn add_lane(&mut self, id: String, rx: mpsc::Receiver<Event>) {
        self.lanes.push(Lane {
            id,
            rx,
            buf: VecDeque::new(),
            watermark: self.released,
            seq: 0,
            done: false,
            last_activity: Instant::now(),
        });
    }

    /// Retire a lane MID-RUN (a live-reconciled removal): drain whatever the
    /// source already produced, then mark it done so it stops holding the
    /// frontier. The final drain matters — events the source had ALREADY sent
    /// but the frontier had not yet polled sit in the channel, and a plain
    /// `done = true` would skip them in `poll` and lose them silently. Once
    /// buffered they release through the normal tiers (`next_tier` reads every
    /// lane's buffer, done or not).
    pub fn remove_lane(&mut self, id: &str) {
        for lane in &mut self.lanes {
            if lane.id == id {
                drain_lane(lane);
                lane.done = true;
            }
        }
    }

    /// Pull everything currently available into the lane buffers.
    fn poll(&mut self) {
        for lane in &mut self.lanes {
            if lane.done {
                continue;
            }
            drain_lane(lane);
        }

        // Bounded lateness: a lane silent past the bound, holding nothing,
        // defers to the fastest lane so the stream proceeds. If EVERY lane is
        // silent there is nothing to release anyway — nothing advances.
        if let Some(bound) = self.lateness {
            let now = Instant::now();
            let Some(max_wm) = self
                .lanes
                .iter()
                .filter(|l| !l.done)
                .map(|l| l.watermark)
                .max()
            else {
                return;
            };
            for lane in &mut self.lanes {
                // NOTE: a lane holding buffered events must ALSO advance — its
                // own buffered tier pins the frontier at its watermark, which
                // would otherwise freeze the stream forever (buf stays full
                // because the tier never releases; lateness skipped because
                // buf is full). The buffered events keep their effective ts
                // and release in order once the watermark moves.
                if !lane.done
                    && lane.watermark < max_wm
                    && now.duration_since(lane.last_activity) > bound
                {
                    tracing::warn!(
                        lane = %lane.id,
                        from = lane.watermark,
                        to = max_wm,
                        "FRONTIER.LANE_STALLED: watermark advanced (bounded lateness)"
                    );
                    lane.watermark = max_wm;
                }
            }
        }
    }

    /// The frontier: the minimum watermark over unfinished lanes. `None` when
    /// every lane has finished (nothing holds anything back any more).
    fn frontier(&self) -> Option<i64> {
        self.lanes
            .iter()
            .filter(|l| !l.done)
            .map(|l| l.watermark)
            .min()
    }

    /// Poll the lanes and release the next **timestamp tier**: every buffered
    /// event carrying the globally smallest effective ts, provided the frontier
    /// is strictly past it (or all lanes are done). Returns the tier in
    /// deterministic `(ts, lane, seq)` order, or empty if nothing is safe yet.
    pub fn next_tier(&mut self) -> Vec<Event> {
        self.poll();

        let Some(tier_ts) = self
            .lanes
            .iter()
            .flat_map(|l| l.buf.front().map(|(_, eff, _)| *eff))
            .min()
        else {
            return Vec::new(); // nothing buffered anywhere
        };
        if let Some(frontier) = self.frontier() {
            if tier_ts >= frontier {
                return Vec::new(); // some lane could still produce this ts
            }
        }

        // Collect the whole tier; lanes are FIFO so pops stay in seq order.
        let mut tier: Vec<(i64, usize, u64, Event)> = Vec::new();
        for (idx, lane) in self.lanes.iter_mut().enumerate() {
            while lane.buf.front().is_some_and(|(_, eff, _)| *eff == tier_ts) {
                let (seq, eff, ev) = lane.buf.pop_front().expect("front checked");
                tier.push((eff, idx, seq, ev));
            }
        }
        tier.sort_by_key(|(eff, lane, seq, _)| (*eff, *lane, *seq));
        self.released = self.released.max(tier_ts);
        tier.into_iter().map(|(_, _, _, ev)| ev).collect()
    }

    /// Every lane finished AND every buffer empty — the stream is over.
    pub fn drained(&self) -> bool {
        self.lanes.iter().all(|l| l.done && l.buf.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataflow::event::Value;

    fn ev(lane_tag: &str, ts: i64) -> Event {
        Event::new("tick", ts)
            .tag("src", lane_tag)
            .field("n", Value::Int(ts))
    }

    fn lanes(n: usize) -> (Vec<mpsc::Sender<Event>>, FrontierMerge) {
        let mut txs = Vec::new();
        let mut rxs = Vec::new();
        for i in 0..n {
            let (tx, rx) = mpsc::channel(64);
            txs.push(tx);
            rxs.push((format!("lane{i}"), rx));
        }
        (txs, FrontierMerge::new(rxs))
    }

    #[tokio::test]
    async fn an_event_is_held_until_every_lane_passes_it() {
        let (txs, mut m) = lanes(2);
        txs[0].send(ev("a", 5)).await.unwrap();
        // Lane 1 has shown nothing — ts 5 is not safe.
        assert!(
            m.next_tier().is_empty(),
            "held: lane1 could still emit ts<5"
        );

        // Lane 1 shows ts 3 — even 3 is not safe yet: lane1 itself could still
        // emit another ts-3 event (watermarks are non-strict).
        txs[1].send(ev("b", 3)).await.unwrap();
        assert!(m.next_tier().is_empty(), "a tier at the frontier is held");

        // Lane 1 passes 3 → the ts-3 tier is complete and releases.
        txs[1].send(ev("b", 9)).await.unwrap();
        let tier = m.next_tier();
        assert_eq!(tier.len(), 1);
        assert_eq!(tier[0].ts, 3, "the smallest safe tier releases first");

        // ts 5 still held: lane0's own watermark sits AT 5.
        assert!(m.next_tier().is_empty(), "ts 5 held until lane0 passes it");
        txs[0].send(ev("a", 8)).await.unwrap();
        let tier = m.next_tier();
        assert_eq!(tier.len(), 1);
        assert_eq!(tier[0].ts, 5, "released once every lane moved past it");
    }

    #[tokio::test]
    async fn retiring_a_lane_keeps_what_it_already_produced() {
        // A source retired mid-run (live reconcile) must not lose events it had
        // ALREADY sent but the frontier had not yet polled: they sit in the
        // channel, and marking the lane done without a final drain skips them.
        let (txs, mut m) = lanes(2);
        txs[0].send(ev("a", 5)).await.unwrap();
        txs[0].send(ev("a", 6)).await.unwrap();
        // Not polled yet — both events are still in lane0's channel.
        m.remove_lane("lane0");
        // Lane 1 advances past them so the tiers can release.
        txs[1].send(ev("b", 9)).await.unwrap();
        let mut got: Vec<i64> = Vec::new();
        for _ in 0..4 {
            got.extend(m.next_tier().into_iter().map(|e| e.ts));
        }
        assert!(
            got.contains(&5) && got.contains(&6),
            "events produced before the lane retired still release: {got:?}"
        );
    }

    #[tokio::test]
    async fn a_retired_lane_stops_holding_the_frontier() {
        // The other half of the contract: once retired, the lane must not pin
        // the frontier — the remaining lane's events release without it.
        let (txs, mut m) = lanes(2);
        txs[1].send(ev("b", 3)).await.unwrap();
        txs[1].send(ev("b", 8)).await.unwrap();
        assert!(m.next_tier().is_empty(), "lane0 still holds ts 3");
        m.remove_lane("lane0"); // silent lane retires
        let tier = m.next_tier();
        assert_eq!(tier.len(), 1);
        assert_eq!(
            tier[0].ts, 3,
            "released once the retired lane stopped holding"
        );
    }

    #[tokio::test]
    async fn equal_timestamps_release_together_in_lane_order() {
        let (txs, mut m) = lanes(2);
        // Both lanes emit ts 7, then advance past it.
        txs[1].send(ev("b", 7)).await.unwrap();
        txs[0].send(ev("a", 7)).await.unwrap();
        txs[0].send(ev("a", 10)).await.unwrap();
        txs[1].send(ev("b", 11)).await.unwrap();

        let tier = m.next_tier();
        assert_eq!(tier.len(), 2, "the whole ts-7 tier releases at once");
        // Deterministic tie-break: lane 0 before lane 1, regardless of the
        // arrival interleaving above.
        assert_eq!(tier[0].tags["src"], "a");
        assert_eq!(tier[1].tags["src"], "b");
    }

    #[tokio::test]
    async fn finished_lanes_stop_holding_the_frontier() {
        let (mut txs, mut m) = lanes(2);
        txs[0].send(ev("a", 5)).await.unwrap();
        drop(txs.remove(1)); // lane1 finishes without emitting
        drop(txs.remove(0)); // lane0 finishes too
        let tier = m.next_tier();
        assert_eq!(tier.len(), 1, "all-done releases the remainder");
        assert!(m.drained());
    }

    /// Bounded lateness: a silent lane stops holding the frontier after the
    /// bound — and a revived lane's older events are late-clamped, not lost.
    #[tokio::test(start_paused = true)]
    async fn a_stalled_lane_stops_holding_after_the_lateness_bound() {
        let (txs, m) = lanes(2);
        let mut m = m.with_lateness(Duration::from_millis(100));

        txs[0].send(ev("a", 5)).await.unwrap();
        txs[0].send(ev("a", 6)).await.unwrap();
        // Lane 1 is silent — strictly, ts 5 is held forever.
        assert!(m.next_tier().is_empty(), "held while inside the bound");

        // Past the bound, the stalled lane defers to the fastest.
        tokio::time::advance(Duration::from_millis(150)).await;
        let tier = m.next_tier();
        assert_eq!(tier.len(), 1);
        assert_eq!(tier[0].ts, 5, "the stream proceeds without lane1");

        // Lane 1 revives with an OLDER ts: kept, late-clamped, never reordered.
        txs[1].send(ev("b", 2)).await.unwrap();
        drop(txs);
        let mut rest = Vec::new();
        while !m.drained() {
            rest.extend(m.next_tier());
        }
        let ts: Vec<i64> = rest.iter().map(|e| e.ts).collect();
        // a@6 drains, then b@2 — clamped to the advanced watermark (eff 6),
        // ordered after, never rewinding the stream.
        assert_eq!(ts, vec![6, 2], "late revival kept, order never regresses");
    }

    /// Regression: a lane that emitted ONE event and then stalled froze the
    /// stream forever — its own buffered tier pinned the frontier, and the old
    /// `buf.is_empty()` guard skipped it for lateness. The advance must apply
    /// to buffered lanes too.
    #[tokio::test(start_paused = true)]
    async fn a_lane_with_a_buffered_event_unfreezes_under_lateness() {
        let (txs, m) = lanes(2);
        let mut m = m.with_lateness(Duration::from_millis(100));

        txs[0].send(ev("a", 5)).await.unwrap(); // then lane0 stalls, holding ts5
        txs[1].send(ev("b", 100)).await.unwrap();
        txs[1].send(ev("b", 101)).await.unwrap();
        assert!(m.next_tier().is_empty(), "strictly held while in the bound");

        tokio::time::advance(Duration::from_millis(150)).await;
        let tier = m.next_tier();
        assert_eq!(tier.len(), 1);
        assert_eq!(tier[0].ts, 5, "the buffered event releases — no freeze");
        let tier = m.next_tier();
        assert_eq!(tier.first().map(|e| e.ts), Some(100), "stream proceeds");
    }

    #[tokio::test]
    async fn a_regressing_timestamp_is_kept_but_never_reorders() {
        let (txs, mut m) = lanes(1);
        txs[0].send(ev("a", 10)).await.unwrap();
        txs[0].send(ev("a", 4)).await.unwrap(); // late — ordered AT watermark 10
        drop(txs);
        let mut got = Vec::new();
        while !m.drained() {
            got.extend(m.next_tier());
        }
        assert_eq!(got.len(), 2, "late data is kept");
        assert_eq!(got[0].ts, 10, "arrival order preserved");
        assert_eq!(
            got[1].ts, 4,
            "the late event follows — order never regresses"
        );
    }
}
