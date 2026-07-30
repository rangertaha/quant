//! The bus: shared state, read on a clock.
//!
//! **There are no subscriber queues.** Publishing is `O(1)` in the number of
//! readers — take the lock, update the series, bump the sequence — and the
//! CLOCK is the only thing that causes a redraw. That makes redraw
//! amplification unrepresentable rather than a rule to be careful about: a
//! 5,000/s feed cannot cause 5,000 redraws when nothing but the tick can cause
//! one, and the console's cost is bounded by its refresh rate whatever a node
//! does.
//!
//! It also means the host can publish from inside its own render loop without
//! the possibility of blocking, which a queue design could not offer while also
//! promising never to drop a health note. There is nothing to block on and
//! nothing to drop.
//!
//! # Two readings of one stream
//!
//! Each topic keeps both, because panes want different ones and re-deriving
//! either from the other is what the old `Batch::Replace`/`Append` was groping
//! for:
//!
//! - **latest** — one point per series. The tabular reading; last value wins.
//!   This is what a grid draws.
//! - **log** — a bounded ring of recent points in arrival order, each stamped
//!   with a sequence. The windowed reading: charts, append-only feeds, and
//!   alert rules that must see a threshold crossed and reverted between two
//!   ticks.
//!
//! A reader holds a [`Cursor`] and walks the log from where it left off. If it
//! falls further behind than the ring is long it loses the oldest points — and
//! **knows that it did**, which is the whole difference between this and a queue
//! that silently drops. It can report "480 points lost" instead of quietly
//! showing less than happened.
//!
//! # What this module does not do
//!
//! No I/O, no threads, no clock. `Bus` is a plain value; the caller wraps it in
//! whatever lock it needs and ticks it from the run loop. Every rule here is
//! therefore testable without spawning anything.

use std::collections::{BTreeMap, VecDeque};

use super::point::Point;
use super::schema::{RetainMode, Schema};
use super::wire;

/// The most series one topic may hold, whatever a node asks for.
///
/// A node is not trusted to bound the console's memory: `series_max` in a
/// manifest is a request, and this is the ceiling. The number is the deleted
/// `source::WINDOW`'s order of magnitude, chosen so a 1,000-instrument feed
/// with a couple of tags fits with room to spare.
pub const SERIES_CAP: usize = 2_000;

/// The most points one topic's log may hold.
///
/// Bounded because this process runs for weeks. A topic in `last` mode keeps no
/// log at all; only a declared `window` opts in.
pub const LOG_CAP: usize = 5_000;

/// How many TOPICS the bus will hold, over every node.
///
/// A topic is one node's one measurement, so this is generous: a dozen nodes
/// declaring a dozen kinds of reading each is well inside it. It exists because
/// nothing ever removes a topic — a node that re-declares under a new
/// measurement per point (an id in the measurement name, a wedged template)
/// grew the map until the console died, each topic holding up to
/// [`SERIES_CAP`] series of its own.
pub const TOPIC_CAP: usize = 256;

/// Why a point did not land.
///
/// Refused, counted and reportable — never silently discarded. A feed that is
/// half-landing must look different from one that is working.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// Inside the namespace that guards the money path.
    Guarded(String),
    /// The topic already holds as many distinct series as it may.
    ///
    /// The new series is refused rather than an old one evicted: evicting means
    /// a row the operator was reading vanishes, and "your tags are unbounded"
    /// is a thing to be told, not to be silently absorbed.
    SeriesFull { max: usize },
    /// A point arrived for a topic with no manifest.
    Undeclared,
    /// The bus already holds as many topics as it may.
    ///
    /// Refused for the same reason as [`Refused::SeriesFull`], one level up: a
    /// manifest names a MEASUREMENT, and a node re-declaring under a fresh name
    /// each time — an id or a timestamp in the measurement — adds a topic that
    /// nothing ever removes, each free to hold `SERIES_CAP` series of its own.
    TopicsFull { max: usize },
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Guarded(m) => write!(
                f,
                "`{m}` is inside the namespace that guards the money path"
            ),
            Refused::SeriesFull { max } => write!(
                f,
                "the topic already holds {max} series — tags are meant to be low \
                 cardinality; an id or a timestamp in a tag is unbounded rows"
            ),
            Refused::Undeclared => {
                write!(f, "no schema has been declared for this topic")
            }
            Refused::TopicsFull { max } => write!(
                f,
                "the bus already holds {max} topics — a measurement names a \
                 KIND of reading, not one of them; a new name per point is \
                 unbounded topics"
            ),
        }
    }
}

/// A point in the log, with the sequence it landed at.
#[derive(Debug, Clone, PartialEq)]
pub struct Logged {
    pub seq: u64,
    pub point: Point,
}

/// Where a reader has read up to.
///
/// Opaque and cheap to hold. A pane keeps one per topic it watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor(u64);

/// What a reader got, and what it missed.
///
/// Holds TWO slices, not one. The log is a ring, so the points a reader wants
/// can straddle the wrap — and a single slice would silently return only the
/// part before it, which is a reader quietly seeing less than happened. Exactly
/// the failure this design exists to avoid, reintroduced by the container.
#[derive(Debug, Clone, PartialEq)]
pub struct Since<'a> {
    head: &'a [Logged],
    tail: &'a [Logged],
    /// How many points fell out of the ring before this reader got to them.
    ///
    /// Non-zero means the reader is slower than the feed. It is REPORTED rather
    /// than absorbed: showing fewer rows than happened, with nothing saying so,
    /// is the failure a queue's silent drop produces.
    pub lost: u64,
    /// Where to resume.
    pub next: Cursor,
}

impl Since<'_> {
    /// Points since the cursor, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &Logged> {
        self.head.iter().chain(self.tail.iter())
    }

    pub fn len(&self) -> usize {
        self.head.len() + self.tail.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One node's one measurement.
#[derive(Debug, Clone)]
pub struct Topic {
    /// The manifest. Points are typed against it, so it must arrive first.
    pub schema: Schema,
    /// Last point per series — the tabular reading.
    latest: BTreeMap<String, Point>,
    /// Recent points in arrival order — the windowed reading.
    log: VecDeque<Logged>,
    /// How long the log may be. Zero for `retain = last`.
    log_cap: usize,
    /// How many series may exist.
    series_cap: usize,
    /// Bumped on every landed point. A reader compares this to decide whether
    /// anything happened at all, without touching the data.
    seq: u64,
    /// Points refused, by reason, since the topic was declared.
    pub refused: u64,
}

impl Topic {
    fn new(schema: Schema) -> Topic {
        // A FLOOR as well as a ceiling, through the shared clamp. Only the
        // ceiling was applied, so a manifest declaring `series_max = 0` — which
        // nothing validates — produced a topic that refused every point it was
        // ever offered, and said so in the words written for a node with runaway
        // tag cardinality: "the topic already holds 0 series". A dead feed,
        // blaming a cause that does not exist. Zero series is not a smaller
        // request than one; it is a request for a topic that cannot work.
        let series_cap = crate::clamped(
            schema.retain.series_max.unwrap_or(SERIES_CAP),
            1,
            SERIES_CAP,
        );
        let log_cap = match schema.retain.mode {
            // `last` keeps no history: the grid reading needs only the latest,
            // and a ring nobody reads is memory spent for nothing.
            RetainMode::Last => 0,
            // Same floor, same reason: a declared `window = 0` is a windowed
            // topic that keeps nothing, so every reader of it gets nothing back
            // for points that really landed.
            RetainMode::Window => {
                crate::clamped(schema.retain.window.unwrap_or(LOG_CAP), 1, LOG_CAP)
            }
        };
        Topic {
            schema,
            latest: BTreeMap::new(),
            log: VecDeque::new(),
            log_cap,
            series_cap,
            seq: 0,
            refused: 0,
        }
    }

    /// The sequence, for a cheap "did anything change" check on the tick.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// How many distinct series this topic holds.
    pub fn series_len(&self) -> usize {
        self.latest.len()
    }

    /// The tabular reading: last point per series, in series-key order.
    ///
    /// Sorted because the key is derived and stable, so the row order is too —
    /// a grid whose rows reshuffle on every tick cannot be read.
    pub fn latest(&self) -> impl Iterator<Item = (&String, &Point)> {
        self.latest.iter()
    }

    /// The oldest sequence still READABLE from the log.
    ///
    /// With an empty log that is `seq + 1` — the next point that will land —
    /// because nothing already landed can still be read. It used to answer
    /// `seq`, the last point that DID land, which reads as "that one is still
    /// available" and it is not.
    ///
    /// The difference is invisible while a topic keeps a window and fatal when
    /// it keeps none: `retain = "last"` gives `log_cap == 0`, so points land,
    /// bump `seq`, and are never logged. A reader holding the previous sequence
    /// was then told `lost = 0` with nothing to read — a silent drop, which the
    /// module header says this type makes unrepresentable. From a fresh cursor
    /// it under-reported by one on every topic.
    fn oldest_seq(&self) -> u64 {
        self.log.front().map_or(self.seq + 1, |l| l.seq)
    }

    /// Everything since `cursor`, and how much was missed.
    pub fn since(&self, cursor: Cursor) -> Since<'_> {
        let oldest = self.oldest_seq();
        // A cursor is "the last sequence I have seen", so the next one this
        // reader expects is `cursor + 1`. Anything between that and the ring's
        // oldest entry fell out before the reader reached it.
        //
        // The `+ 1` is the whole correctness of this: without it a FRESH cursor
        // (0) against a topic whose first point is seq 1 reports one point lost
        // when nothing has been lost at all, and every pane would open by
        // announcing data loss.
        let lost = oldest.saturating_sub(cursor.0 + 1);
        // First entry the reader has not seen. The log is ordered by sequence,
        // so this is a binary search rather than a scan — a reader that is up
        // to date costs `log2(cap)` per tick, not `cap`.
        let i = self.log.partition_point(|l| l.seq <= cursor.0);
        let (a, b) = self.log.as_slices();
        let (head, tail) = if i < a.len() {
            (&a[i..], b)
        } else {
            (&b[(i - a.len()).min(b.len())..], &b[b.len()..])
        };
        Since {
            head,
            tail,
            lost,
            next: Cursor(self.seq),
        }
    }

    /// A cursor positioned at the head — a reader that wants only what happens
    /// from now on, rather than replaying the whole ring on its first tick.
    pub fn head(&self) -> Cursor {
        Cursor(self.seq)
    }

    fn land(&mut self, p: Point) -> Result<(), Refused> {
        let key = p.series_key();
        if !self.latest.contains_key(&key) && self.latest.len() >= self.series_cap {
            self.refused += 1;
            return Err(Refused::SeriesFull {
                max: self.series_cap,
            });
        }
        self.seq += 1;
        if self.log_cap > 0 {
            if self.log.len() == self.log_cap {
                self.log.pop_front();
            }
            self.log.push_back(Logged {
                seq: self.seq,
                point: p.clone(),
            });
        }
        self.latest.insert(key, p);
        Ok(())
    }
}

/// Every topic the console knows about.
#[derive(Debug, Default, Clone)]
pub struct Bus {
    topics: BTreeMap<String, Topic>,
}

impl Bus {
    pub fn new() -> Bus {
        Bus::default()
    }

    /// Declare a node's manifest, creating or reshaping its topic.
    ///
    /// **An identical re-send is a no-op.** A node may re-send its schema at any
    /// time, and treating that as a change would drop every pane's data and
    /// reset every cursor for nothing. The memo is what LANDED, not what was
    /// offered — comparing against the offer would make a rejected schema look
    /// accepted the second time it arrived.
    pub fn declare(&mut self, node: &str, schema: Schema) -> Result<&Topic, Refused> {
        if wire::is_guarded(&schema.measurement) {
            return Err(Refused::Guarded(schema.measurement));
        }
        let topic = format!("{node}.{}", schema.measurement);
        if !self.topics.contains_key(&topic) && self.topics.len() >= TOPIC_CAP {
            return Err(Refused::TopicsFull { max: TOPIC_CAP });
        }
        match self.topics.get(&topic) {
            Some(t) if t.schema == schema => {}
            // A CHANGED schema reshapes the topic. The retained points were
            // typed against the old manifest, so keeping them would mean a
            // column whose values do not match its declared type — the exact
            // state `decode_point` refuses one point at a time.
            _ => {
                self.topics.insert(topic.clone(), Topic::new(schema));
            }
        }
        Ok(self.topics.get(&topic).expect("just inserted"))
    }

    /// Land a point on its node's topic.
    pub fn publish(&mut self, node: &str, point: Point) -> Result<(), Refused> {
        if wire::is_guarded(&point.measurement) {
            return Err(Refused::Guarded(point.measurement));
        }
        let topic = point.topic(node);
        match self.topics.get_mut(&topic) {
            Some(t) => t.land(point),
            None => Err(Refused::Undeclared),
        }
    }

    pub fn topic(&self, topic: &str) -> Option<&Topic> {
        self.topics.get(topic)
    }

    /// Every topic name, sorted.
    pub fn topics(&self) -> impl Iterator<Item = (&String, &Topic)> {
        self.topics.iter()
    }

    /// One number summarising whether anything anywhere changed.
    ///
    /// The tick reads THIS first and does nothing further when it has not
    /// moved. It is the cheap half of "draw only if something changed", and the
    /// reason a console watching an idle feed costs nothing per tick.
    pub fn seq(&self) -> u64 {
        self.topics.values().map(Topic::seq).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::schema::{FieldSpec, FieldType, Retain, TagSpec};
    use serde_json::json;

    fn schema(mode: RetainMode, window: Option<usize>) -> Schema {
        Schema {
            version: 1,
            measurement: "quote".into(),
            tags: vec![TagSpec {
                id: "symbol".into(),
            }],
            fields: vec![FieldSpec {
                id: "last".into(),
                ty: FieldType::Float,
                scale: None,
                unit: None,
                of: vec![],
                visible: true,
            }],
            params: vec![],
            actions: vec![],
            retain: Retain {
                mode,
                series_max: None,
                window,
            },
        }
    }

    fn point(sym: &str, last: f64) -> Point {
        let s = schema(RetainMode::Last, None);
        s.decode_point(&json!({"tags":{"symbol":sym},"fields":{"last":last}}))
            .expect("decodes")
    }

    /// **The bus holds a bounded number of TOPICS.**
    ///
    /// A topic is never removed, so a node re-declaring under a fresh
    /// measurement each time — an id in the name, a wedged template — grew the
    /// map until the console died, each topic free to hold `SERIES_CAP` series
    /// of its own. Refused with a reason, like a topic that is out of series:
    /// the operator is told their measurement names are unbounded rather than
    /// watching memory climb.
    #[test]
    fn the_bus_refuses_a_topic_past_the_cap() {
        let mut bus = Bus::new();
        let of = |m: &str| -> Schema {
            serde_json::from_value(serde_json::json!({
                "measurement": m,
                "tags": [{"id": "symbol"}],
                "fields": [{"id": "px", "type": "decimal"}],
            }))
            .expect("a well-formed schema")
        };
        for i in 0..TOPIC_CAP {
            bus.declare("gen", of(&format!("m{i}"))).expect("landed");
        }
        let over = bus.declare("gen", of("one_too_many"));
        assert!(
            matches!(over, Err(Refused::TopicsFull { max }) if max == TOPIC_CAP),
            "the cap did not hold: {over:?}"
        );
        // And a topic already declared is still re-declarable at the cap —
        // refusing that would stop a running node reshaping its own manifest.
        assert!(bus.declare("gen", of("m0")).is_ok(), "an existing topic");
    }

    #[test]
    fn a_point_lands_on_its_nodes_topic_and_the_last_value_wins() {
        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Last, None))
            .expect("declared");
        bus.publish("gen", point("BTC", 1.0)).expect("landed");
        bus.publish("gen", point("BTC", 2.0)).expect("landed");
        bus.publish("gen", point("ETH", 3.0)).expect("landed");

        let t = bus.topic("gen.quote").expect("the topic");
        assert_eq!(t.series_len(), 2, "two series, not three points");
        let rows: Vec<&String> = t.latest().map(|(k, _)| k).collect();
        assert_eq!(rows.len(), 2);
        // Sorted by the derived key, so the row order does not reshuffle on a
        // tick — a grid whose rows move every frame cannot be read.
        assert!(rows[0] < rows[1]);
    }

    /// Two nodes emitting one measurement do not collide.
    #[test]
    fn a_topic_belongs_to_one_node() {
        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Last, None)).unwrap();
        bus.declare("sim", schema(RetainMode::Last, None)).unwrap();
        bus.publish("gen", point("BTC", 1.0)).unwrap();
        assert_eq!(bus.topic("gen.quote").unwrap().series_len(), 1);
        assert_eq!(bus.topic("sim.quote").unwrap().series_len(), 0);
    }

    /// A point with no manifest has nothing to be typed against.
    #[test]
    fn a_point_before_its_schema_is_refused() {
        let mut bus = Bus::new();
        assert_eq!(
            bus.publish("gen", point("BTC", 1.0)),
            Err(Refused::Undeclared)
        );
    }

    #[test]
    fn the_money_path_is_refused_at_publish_and_at_declare() {
        let mut bus = Bus::new();
        let mut s = schema(RetainMode::Last, None);
        s.measurement = "order".into();
        assert!(matches!(bus.declare("evil", s), Err(Refused::Guarded(_))));

        // And a point cannot sneak in under a topic that was declared clean.
        bus.declare("gen", schema(RetainMode::Last, None)).unwrap();
        let mut p = point("BTC", 1.0);
        p.measurement = "order".into();
        assert!(matches!(bus.publish("gen", p), Err(Refused::Guarded(_))));
    }

    /// An identical re-send must not reset the topic — every pane bound to it
    /// would lose its data and its cursor for nothing.
    #[test]
    fn re_declaring_the_same_schema_keeps_the_data() {
        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Last, None)).unwrap();
        bus.publish("gen", point("BTC", 1.0)).unwrap();
        let seq = bus.topic("gen.quote").unwrap().seq();

        bus.declare("gen", schema(RetainMode::Last, None)).unwrap();
        let t = bus.topic("gen.quote").unwrap();
        assert_eq!(t.series_len(), 1, "the data survived an identical re-send");
        assert_eq!(t.seq(), seq, "and so did the sequence");

        // A CHANGED schema reshapes: the retained points were typed against the
        // old manifest, and keeping them would mean a column whose values do
        // not match its declared type.
        let mut changed = schema(RetainMode::Last, None);
        changed.version = 2;
        bus.declare("gen", changed).unwrap();
        assert_eq!(bus.topic("gen.quote").unwrap().series_len(), 0);
    }

    /// Cardinality is bounded, and the REFUSAL is the report.
    #[test]
    fn a_topic_refuses_new_series_past_its_cap_rather_than_evicting() {
        let mut bus = Bus::new();
        let mut s = schema(RetainMode::Last, None);
        s.retain.series_max = Some(2);
        bus.declare("gen", s).unwrap();
        bus.publish("gen", point("A", 1.0)).unwrap();
        bus.publish("gen", point("B", 1.0)).unwrap();
        assert_eq!(
            bus.publish("gen", point("C", 1.0)),
            Err(Refused::SeriesFull { max: 2 })
        );
        // The series already there still update — the cap is on how many, not
        // on how often.
        bus.publish("gen", point("A", 9.0))
            .expect("an existing series still lands");
        let t = bus.topic("gen.quote").unwrap();
        assert_eq!(t.series_len(), 2, "nothing was evicted to make room");
        assert_eq!(t.refused, 1, "and the refusal is counted");
    }

    /// A node cannot raise the console's ceiling on its own memory.
    #[test]
    fn a_node_cannot_ask_for_more_series_than_the_console_allows() {
        let mut bus = Bus::new();
        let mut s = schema(RetainMode::Last, None);
        s.retain.series_max = Some(usize::MAX);
        bus.declare("gen", s).unwrap();
        assert_eq!(bus.topic("gen.quote").unwrap().series_cap, SERIES_CAP);
    }

    /// `last` keeps no history — a ring nobody reads is memory for nothing.
    #[test]
    fn retain_last_keeps_no_log() {
        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Last, None)).unwrap();
        for i in 0..10 {
            bus.publish("gen", point("BTC", i as f64)).unwrap();
        }
        let t = bus.topic("gen.quote").unwrap();
        assert_eq!(t.log.len(), 0);
        assert_eq!(t.series_len(), 1);
        assert_eq!(
            t.seq(),
            10,
            "the sequence still moves, so a tick still sees it"
        );
    }

    /// **A point that landed and was not kept is REPORTED lost, never silent.**
    ///
    /// `retain = "last"` keeps no log, so every point that lands is immediately
    /// unreadable. `oldest_seq` answered `seq` — the last point that landed —
    /// for an empty log, which claims that point is still available. A reader
    /// one behind was told "nothing new, nothing lost" for a point it never
    /// saw: exactly the silent drop this module's header says the type makes
    /// unrepresentable.
    #[test]
    fn a_topic_that_keeps_no_log_still_reports_what_it_dropped() {
        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Last, None)).unwrap();

        // Three land, and a reader catches up to them.
        for i in 0..3 {
            bus.publish("gen", point("BTC", i as f64)).unwrap();
        }
        let caught_up = bus.topic("gen.quote").unwrap().head();

        // A fourth lands and is discarded.
        bus.publish("gen", point("BTC", 4.0)).unwrap();
        let since = bus.topic("gen.quote").unwrap().since(caught_up);
        assert_eq!(
            since.lost, 1,
            "a point landed and was dropped; the reader must be told"
        );

        // And from a fresh cursor, all four are accounted for rather than three.
        let fresh = bus.topic("gen.quote").unwrap().since(Cursor::default());
        assert_eq!(fresh.lost, 4, "every dropped point is counted");
    }

    /// **A topic cannot be declared into a state where nothing works.**
    ///
    /// Only the ceiling was clamped. `series_max = 0` — which nothing validates
    /// — made `latest.len() >= 0` true forever, so every point was refused and
    /// blamed on runaway tag cardinality: a dead feed pointing the operator at
    /// a cause that does not exist. `window = 0` is the same shape.
    #[test]
    fn a_zero_retain_bound_is_a_floor_not_a_dead_topic() {
        let mut bus = Bus::new();
        let mut s = schema(RetainMode::Last, None);
        s.retain.series_max = Some(0);
        bus.declare("gen", s).unwrap();
        bus.publish("gen", point("BTC", 1.0))
            .expect("a topic that refuses everything is not a smaller topic");
        assert_eq!(bus.topic("gen.quote").unwrap().series_len(), 1);

        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Window, Some(0)))
            .unwrap();
        bus.publish("gen", point("BTC", 1.0)).unwrap();
        let t = bus.topic("gen.quote").unwrap();
        assert_eq!(t.since(Cursor::default()).iter().count(), 1, "kept");
    }

    /// The windowed reading: a reader sees every point, without a queue.
    #[test]
    fn a_reader_walks_the_log_from_its_cursor() {
        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Window, Some(100)))
            .unwrap();
        let mut cursor = Cursor::default();

        for i in 0..3 {
            bus.publish("gen", point("BTC", i as f64)).unwrap();
        }
        let t = bus.topic("gen.quote").unwrap();
        let s = t.since(cursor);
        assert_eq!(s.len(), 3, "every point, not just the latest");
        assert_eq!(s.lost, 0);
        cursor = s.next;

        // Nothing new: an empty read, not a repeat.
        assert!(t.since(cursor).is_empty());

        bus.publish("gen", point("BTC", 9.0)).unwrap();
        let t = bus.topic("gen.quote").unwrap();
        let s = t.since(cursor);
        assert_eq!(s.len(), 1, "only what is new");
        assert_eq!(
            s.iter().next().expect("one").point.fields["last"],
            crate::node::FieldValue::Float(9.0)
        );
    }

    /// The whole difference between this and a queue that drops silently.
    #[test]
    fn a_reader_that_falls_behind_the_ring_is_told_how_much_it_lost() {
        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Window, Some(4)))
            .unwrap();
        let cursor = Cursor::default();
        for i in 0..10 {
            bus.publish("gen", point("BTC", i as f64)).unwrap();
        }
        let t = bus.topic("gen.quote").unwrap();
        let s = t.since(cursor);
        assert_eq!(t.log.len(), 4, "the ring is bounded");
        assert_eq!(
            s.lost, 6,
            "and the reader is TOLD, rather than quietly shown less than happened"
        );
        assert_eq!(s.len(), 4);
        assert_eq!(s.next, Cursor(10));
    }

    /// **The ring WRAPS, and a reader spanning the wrap must get everything.**
    ///
    /// A `VecDeque` that has wrapped stores its contents as two slices. A
    /// `since` returning one slice compiles, passes every test that does not
    /// wrap, and then silently hands a reader half its points — which is the
    /// exact failure this whole design exists to avoid, reintroduced by the
    /// container rather than by the policy.
    #[test]
    fn a_reader_spanning_the_rings_wrap_gets_every_point() {
        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Window, Some(4)))
            .unwrap();

        // Fill and overflow, so the deque's head is no longer at index 0.
        for i in 0..6 {
            bus.publish("gen", point("BTC", i as f64)).unwrap();
        }
        let t = bus.topic("gen.quote").unwrap();
        assert!(
            !t.log.as_slices().1.is_empty(),
            "this test is only meaningful once the ring has actually wrapped"
        );

        // A reader that has seen seq 3 wants 4, 5 and 6 — which straddle it.
        let s = t.since(Cursor(3));
        assert_eq!(s.len(), 3, "every point across the wrap, not just one side");
        let seqs: Vec<u64> = s.iter().map(|l| l.seq).collect();
        assert_eq!(seqs, [4, 5, 6], "in order, across the split");
        assert_eq!(s.lost, 0);

        // And from the very start: 4 kept, 2 gone.
        let s = t.since(Cursor(0));
        assert_eq!(s.len(), 4);
        assert_eq!(s.lost, 2);
        assert_eq!(s.iter().map(|l| l.seq).collect::<Vec<_>>(), [3, 4, 5, 6]);
    }

    /// A cursor ahead of the log (a topic reshaped under a reader) must not
    /// panic or return the whole ring as if it were new.
    #[test]
    fn a_cursor_past_the_head_reads_nothing() {
        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Window, Some(4)))
            .unwrap();
        bus.publish("gen", point("BTC", 1.0)).unwrap();
        let t = bus.topic("gen.quote").unwrap();
        let s = t.since(Cursor(999));
        assert!(s.is_empty(), "nothing is newer than a cursor past the head");
        assert_eq!(s.lost, 0);
    }

    /// A reader that only wants what happens from now on.
    #[test]
    fn a_cursor_at_the_head_replays_nothing() {
        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Window, Some(100)))
            .unwrap();
        for i in 0..5 {
            bus.publish("gen", point("BTC", i as f64)).unwrap();
        }
        let t = bus.topic("gen.quote").unwrap();
        let c = t.head();
        assert!(t.since(c).is_empty());
        assert_eq!(t.since(c).lost, 0, "starting fresh is not data loss");
    }

    /// The cheap half of "draw only if something changed".
    #[test]
    fn the_sequence_answers_did_anything_happen_without_touching_the_data() {
        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Last, None)).unwrap();
        let before = bus.seq();
        assert_eq!(
            bus.seq(),
            before,
            "an idle tick costs nothing and shows nothing"
        );
        bus.publish("gen", point("BTC", 1.0)).unwrap();
        assert!(bus.seq() > before);
        // A refused point does not move it: nothing landed, so nothing to draw.
        let mut p = point("BTC", 1.0);
        p.measurement = "order".into();
        let after = bus.seq();
        let _ = bus.publish("gen", p);
        assert_eq!(bus.seq(), after);
    }

    /// A node publishing far faster than anyone reads must not grow memory.
    #[test]
    fn a_fast_feed_is_bounded_in_both_readings() {
        let mut bus = Bus::new();
        bus.declare("gen", schema(RetainMode::Window, Some(50)))
            .unwrap();
        for i in 0..10_000 {
            // 100 series, cycled, so both caps are exercised at once.
            let _ = bus.publish("gen", point(&format!("S{}", i % 100), i as f64));
        }
        let t = bus.topic("gen.quote").unwrap();
        assert_eq!(t.log.len(), 50, "the log is capped");
        assert_eq!(t.series_len(), 100, "and the series are what arrived");
        assert_eq!(t.seq(), 10_000, "every one of them landed");
    }
}
