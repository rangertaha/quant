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
//! Residual (documented): a stalled live source stalls the frontier. Finite
//! sources (replay) finish and drop out. Live feeds will add bounded-lateness
//! heartbeats when they land — a liveness/determinism trade the operator
//! should choose, not a default.

use std::collections::VecDeque;

use tokio::sync::mpsc;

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
}

/// Deterministic fan-in over per-service lanes.
pub struct FrontierMerge {
    lanes: Vec<Lane>,
    /// The highest tier ts released so far — where a lane added MID-RUN joins.
    released: i64,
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
                })
                .collect(),
            released: i64::MIN,
        }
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
        });
    }

    /// Retire a lane MID-RUN (a live-reconciled removal): mark it done so it
    /// stops holding the frontier. Anything still buffered drains through the
    /// normal tiers.
    pub fn remove_lane(&mut self, id: &str) {
        for lane in &mut self.lanes {
            if lane.id == id {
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
            loop {
                match lane.rx.try_recv() {
                    Ok(ev) => {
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
