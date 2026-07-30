//! A bus topic, projected into rows a pane can draw.
//!
//! This is the join between the two halves that were built to meet here: the
//! [`node::bus`](crate::node::bus) holds points typed against a node's own
//! manifest, and [`render_rows`](super::super::layout::render) draws a slice of
//! [`Row`]. Neither knows about the other, and this is the only thing that knows
//! about both.
//!
//! **The columns come from the node's schema, never from the data.** A pane that
//! inferred its columns from whichever points had arrived would gain and lose
//! columns as a feed warmed up — and a field that is legitimately absent on some
//! rows (an equity has no strike) would make the table change shape depending on
//! what happened to be in view. The manifest states the full shape once, so the
//! table has the same columns on its first frame as on its ten-thousandth.
//!
//! **The row key is derived, not invented.** It is the point's series key — the
//! measurement plus its sorted tags — which is unique by construction. Every row
//! identity this console has got wrong was one somebody made up.

use super::super::paint::row::{Align, Cell, Row, Tone};
use super::grid::{Column, GridCell, GridRow};
use crate::node::bus::{Bus, Topic};
use crate::node::point::FieldValue;
use crate::node::schema::View;

/// Which topic a pane is bound to, and why.
///
/// Carried rather than just the name so a pane can SAY what it is showing. A
/// pane that fell back to a topic the operator did not choose, and did not
/// mention it, is a pane that lies quietly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bound {
    /// The pane's config named this topic, and it exists.
    Named(String),
    /// The pane named a NODE and this is the topic that node declared.
    ViaNode(String),
    /// Nothing was configured and the bus has exactly one topic, so there is no
    /// ambiguity about what "the data" means. The pane says which it picked.
    OnlyOne(String),
    /// The pane ASKED for something that is not there, and the reason.
    ///
    /// Distinct from [`Bound::Unbound`] because the two want opposite
    /// treatment: a pane that named a topic and did not get it must say so,
    /// and a pane that named nothing has nothing to apologise for.
    Missing(&'static str),
    /// Nothing was configured and nothing could be inferred. The pane falls
    /// back to whatever it draws without a feed.
    Unbound,
    /// Several feeds are running and the pane named none of them.
    ///
    /// Distinct from [`Bound::Unbound`]: there IS something to show and the
    /// console is declining to guess which. Falling back to the placeholder
    /// here would tell an operator watching two live feeds that there is no
    /// data layer, which is the opposite of true and gives them nothing to act
    /// on. The names are carried so the message can list them.
    Ambiguous(Vec<String>),
}

impl Bound {
    pub fn topic(&self) -> Option<&str> {
        match self {
            Bound::Named(t) | Bound::ViaNode(t) | Bound::OnlyOne(t) => Some(t),
            Bound::Missing(_) | Bound::Unbound | Bound::Ambiguous(_) => None,
        }
    }
}

/// Work out which topic a pane should draw.
///
/// In order: an explicit `topic`, then the single topic of a named `node`, then
/// — only when the bus has exactly one topic — that one. The last is a
/// convenience for the common case of a console watching one feed, and it is
/// deliberately refused the moment there are two: silently picking one of
/// several would make a pane's content depend on the order a `BTreeMap`
/// happened to be in.
///
/// `node` is the key the config editor's source picker already writes, so
/// choosing a source in that editor binds the pane with no new mechanism.
pub fn bind(bus: &Bus, config: &serde_json::Value) -> Bound {
    let get = |k: &str| {
        config
            .get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };

    if let Some(t) = get("topic") {
        return match bus.topic(t) {
            Some(_) => Bound::Named(t.to_string()),
            // NAMED and absent is a different thing from unbound, and says so:
            // the node may not be registered, may be disabled, or may not have
            // declared its schema yet.
            None => Bound::Missing("no such topic — is that node running?"),
        };
    }

    if let Some(n) = get("node") {
        // A node's topic is `<node>.<measurement>`, and a node may declare more
        // than one. The first in sorted order is taken, which is stable.
        let prefix = format!("{n}.");
        if let Some((t, _)) = bus.topics().find(|(t, _)| t.starts_with(&prefix)) {
            return Bound::ViaNode(t.clone());
        }
        return Bound::Missing("that node has not declared a schema yet");
    }

    // NOTHING CONFIGURED. One feed on the bus is unambiguous, so show it;
    // anything else falls back rather than guessing. A pane's content must not
    // depend on the order a `BTreeMap` happened to be in.
    let names: Vec<String> = bus.topics().map(|(t, _)| t.clone()).collect();
    match names.len() {
        0 => Bound::Unbound,
        1 => Bound::OnlyOne(names.into_iter().next().expect("just counted")),
        // Which one a `BTreeMap` yields first is not a decision a pane's
        // content should depend on, so the operator is asked — and told what
        // there is to choose from.
        _ => Bound::Ambiguous(names),
    }
}

/// Every column a topic could draw, in DECLARED order: tags, then fields.
///
/// Declared rather than sorted: a node author puts `px` before `volume` for a
/// reason, and re-sorting a manifest alphabetically throws away the one piece of
/// layout information the node gave us.
pub fn all_columns(topic: &Topic) -> Vec<String> {
    topic
        .schema
        .tags
        .iter()
        .map(|t| t.id.clone())
        .chain(
            topic
                .schema
                .fields
                .iter()
                .filter(|f| f.visible)
                .map(|f| f.id.clone()),
        )
        .collect()
}

/// The columns THIS pane draws, in the order it draws them.
///
/// A pane's own `columns` key when it has one, else everything the manifest
/// declares. That key is what the column operations write: deleting one drops it
/// from the list, and yanking and pasting move it.
///
/// **Filtered against the manifest every time.** A stored order outlives the
/// schema that produced it — a node upgraded, a field renamed or dropped — and a
/// column the topic no longer has cannot be drawn. Dropping it quietly is right
/// here: the pane keeps the rest of the operator's arrangement instead of
/// falling back to the default and discarding all of it.
///
/// An order that ends up EMPTY falls back to the full set, because a table with
/// no columns is not a view of anything and there would be no way to get one
/// back with the keyboard.
pub fn columns(topic: &Topic, config: &serde_json::Value) -> Vec<String> {
    let all = all_columns(topic);
    let chosen: Vec<String> = config
        .get("columns")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .filter(|c| all.iter().any(|k| k == c))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if chosen.is_empty() {
        all
    } else {
        chosen
    }
}

/// **The keys a table pane answers, published as data.**
///
/// The table pane is a key surface like the grid and the config editor, and it
/// was the only one whose keys existed nowhere but the `match` in
/// `App::table_key`. That is the exact shape [`keys`](super::super::input::keys)
/// exists to retire: nothing could render a hint from them, so the pane that
/// most needed to say "press this to attach a feed" said `set \`topic\` to one
/// of these` instead — a config-file instruction for something that has had a
/// one-key picker since the picker was built.
///
/// Rendered by [`attach_hint`] and pressed, entry by entry, by
/// `every_published_key_is_one_its_handler_consumes`.
pub const KEYS: super::super::input::keys::KeyTable = &[
    ("j k / ↑ ↓", "move the row cursor"),
    ("g g", "first row"),
    ("G", "last row"),
    ("Enter", "act on this row"),
    ("h l / ← →", "move the column cursor"),
    ("d d", "delete the column"),
    ("y y", "yank the column"),
    ("p P", "paste it after / before"),
    ("u", "undo a column change"),
    ("v", "visual select"),
];

/// The key that ATTACHES a feed, and the sentence that offers it.
///
/// One spelling, read by every state that needs it — several feeds running,
/// none running, or a named topic that is not there — because those three lines
/// were the three places an operator could be told how to bind a pane and none
/// of them did.
///
/// Taken from [`KEYS`] rather than written out, so the class test that presses
/// every published key is also what keeps this sentence true.
pub fn attach_hint() -> String {
    let key = KEYS
        .iter()
        .find(|(_, what)| what.starts_with("act on"))
        .map(|(k, _)| *k)
        .unwrap_or("Enter");
    format!("{key} to choose one")
}

/// What a BOUND pane says while the operator is still at rest outside it.
///
/// **PANE is a resting level: bare keys move the focus, not the cursor.** That
/// is the design, and it is invisible — the very first thing anyone does with a
/// table full of rows is press `j`, watch the focus jump to the next pane, and
/// conclude the grid does not scroll. Reported the moment it was tried.
///
/// So the pane says how to get in, in the one place they are already looking:
/// beside the topic it is drawing. It goes away once they are inside, because
/// then it is answering a question nobody is asking any more.
pub fn enter_hint() -> String {
    "i to select · esc to leave".to_string()
}

/// Which visualization a pane is set to, and whether the node supports it.
///
/// **The offered set is DERIVED from the manifest**, not a fixed menu:
/// `Schema::views` gives a gauge only for a single numeric field, a heatmap
/// only with two tags and a number. A picker listing `line` for a feed of text
/// would be offering something the data cannot be.
///
/// A pane with no `view` gets the grid, which every node supports. A pane naming
/// one this build does not know, or one the node does not support, is REPORTED
/// rather than silently corrected — a layout that said `heatmap` and got a table
/// with no explanation is a console editing the operator's file behind their
/// back.
pub fn view_of(config: &serde_json::Value, topic: &Topic) -> Result<View, String> {
    let Some(name) = config
        .get("view")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(View::Grid);
    };
    let Some(v) = View::parse(name) else {
        return Err(format!("no such view: {name}"));
    };
    if !topic.schema.views().contains(&v) {
        return Err(format!(
            "{} cannot be drawn as {name} — it declares {}",
            topic.schema.measurement,
            topic
                .schema
                .views()
                .iter()
                .map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(v)
}

/// Which NODE a pane's config names, if any.
///
/// From `node` directly, or from the node half of an explicit `topic` — the two
/// ways a pane can be pointed at a feed, answered in one place so a pane bound
/// by topic is not treated as unconfigured.
pub fn node_of(config: &serde_json::Value) -> Option<String> {
    let get = |k: &str| {
        config
            .get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    if let Some(n) = get("node") {
        return Some(n.to_string());
    }
    get("topic").and_then(|t| t.split_once('.').map(|(n, _)| n.to_string()))
}

/// Is this column a tag (part of the row's identity) or a field?
fn is_tag(topic: &Topic, id: &str) -> bool {
    topic.schema.tags.iter().any(|t| t.id == id)
}

/// The header row, in the order the pane draws its columns.
///
/// Declared order rather than sorted: a node author puts `px` before `volume`
/// for a reason, and re-sorting a manifest alphabetically throws away the one
/// piece of layout information the node gave us.
fn header(topic: &Topic, cols: &[String]) -> Row {
    let cells: Vec<Cell> = cols
        .iter()
        .map(|id| {
            let numeric = topic.schema.field(id).is_some_and(|f| f.ty.is_numeric());
            let c = if numeric {
                Cell::num(id.to_uppercase())
            } else {
                Cell::text(id.to_uppercase())
            };
            c.toned(Tone::Muted)
        })
        .collect();
    Row {
        // Not a series key any point can collide with — a header that shared a
        // key with a row would be selectable as one.
        key: "\u{0}header".into(),
        cells,
    }
}

/// One field value as display text.
///
/// A `Decimal` renders from its own canonical string and is never formatted
/// through a float: going via `f64` to print a price is precisely the round trip
/// the type exists to prevent, and it would undo the exactness at the last step.
fn show(v: &FieldValue) -> String {
    match v {
        FieldValue::Text(s) | FieldValue::Enum(s) => s.clone(),
        FieldValue::Integer(n) | FieldValue::Timestamp(n) | FieldValue::Duration(n) => {
            n.to_string()
        }
        FieldValue::Float(x) => format!("{x}"),
        FieldValue::Decimal(d) => d.as_str().to_string(),
        FieldValue::Bool(b) => b.to_string(),
        FieldValue::Json(j) => j.to_string(),
    }
}

/// A topic as a GRID's input: its columns, and its rows.
///
/// **This is the seam `console-plugins.md` §6 describes** — "a pane is a
/// subscription to a topic plus a view over the materialised table". The
/// subscription is the topic; [`Grid`](super::grid::Grid) is the view, and it
/// already carries the cursor, the filters, the highlights, the alerts, the
/// search and the column window. Producing its two input types here is the
/// whole of what a feed has to do to get all of that.
///
/// **A numeric cell carries its NUMBER, not just its rendering.** The grid's
/// rules compare against the number when it is there, and comparing the
/// rendering is wrong in a way that looks right: `change_pct` renders as
/// `+2.10%`, which does not parse as a float, so `pct lt 0` fell through to
/// bytewise ordering — where `+` sorts below `0` — and matched every gain. That
/// bug is `table::figure`'s reason for existing and it applies verbatim here.
pub fn table(topic: &Topic, cols: &[String]) -> (Vec<Column>, Vec<GridRow>) {
    let columns: Vec<Column> = cols
        .iter()
        .map(|id| Column {
            key: id.clone(),
            title: id.to_uppercase(),
            align: if numeric(topic, id) {
                Align::Right
            } else {
                Align::Left
            },
        })
        .collect();

    let rows: Vec<GridRow> = topic
        .latest()
        .map(|(key, p)| {
            let cells = cols
                .iter()
                .map(|id| {
                    if is_tag(topic, id) {
                        return GridCell::text(p.tags.get(id).cloned().unwrap_or_default());
                    }
                    match p.fields.get(id) {
                        // A field a point does not carry draws EMPTY, not zero.
                        // An absent strike on an equity is not a strike of
                        // nought, and no rule should match it as one.
                        None => GridCell::text(String::new()),
                        Some(v) => {
                            let cell = GridCell::text(show(v));
                            match as_number(v) {
                                Some(x) => cell.valued(x),
                                None => cell,
                            }
                        }
                    }
                })
                .collect();
            GridRow {
                key: key.clone(),
                cells,
            }
        })
        .collect();

    (columns, rows)
}

/// Is this column's declared type a numeric one?
fn numeric(topic: &Topic, id: &str) -> bool {
    topic.schema.field(id).is_some_and(|f| f.ty.is_numeric())
}

/// A field value as a NUMBER, for the grid's rules to compare against.
///
/// A `Decimal` goes through `f64` HERE and only here: comparison needs an
/// ordering and the exact text stays on the cell, so the rendering an operator
/// reads is still the exact one. What is lost is precision in a `>` test on a
/// number with more digits than a float holds, which is the trade every rule
/// engine makes; what is NOT lost is the price on screen.
fn as_number(v: &FieldValue) -> Option<f64> {
    match v {
        FieldValue::Integer(n) | FieldValue::Timestamp(n) | FieldValue::Duration(n) => {
            Some(*n as f64)
        }
        FieldValue::Float(x) => Some(*x),
        FieldValue::Decimal(d) => d.as_str().parse::<f64>().ok(),
        FieldValue::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        FieldValue::Text(_) | FieldValue::Enum(_) | FieldValue::Json(_) => None,
    }
}

/// Project a topic's tabular reading into rows, header first.
///
/// The LATEST reading — one point per series, last value wins — which is what a
/// blotter is. A windowed topic's log is a different projection and is not this
/// function's job.
///
/// A field a point does not carry draws EMPTY, not zero. An absent strike on an
/// equity is not a strike of nought, and the difference is one a trader reads
/// off the screen without thinking about it.
pub fn rows(topic: &Topic, cols: &[String]) -> Vec<Row> {
    let mut out = vec![header(topic, cols)];
    for (key, p) in topic.latest() {
        let cells: Vec<Cell> = cols
            .iter()
            .map(|id| {
                if is_tag(topic, id) {
                    return Cell::text(p.tags.get(id).cloned().unwrap_or_default());
                }
                let numeric = topic.schema.field(id).is_some_and(|f| f.ty.is_numeric());
                match p.fields.get(id) {
                    Some(v) if numeric => Cell::num(show(v)),
                    Some(v) => Cell::text(show(v)),
                    None => Cell::text(String::new()),
                }
            })
            .collect();
        out.push(Row {
            key: key.clone(),
            cells,
        });
    }
    out
}

#[cfg(test)]
mod tests {

    /// **The views on offer are DERIVED from the manifest.**
    ///
    /// A picker of `table/bar/line` fixed in advance would offer a gauge for a
    /// feed with six numeric fields and a heatmap for one with no tags.
    /// `Schema::views` already answers this from the declared shape; the config
    /// UI offers exactly that, and a pane set to something the node cannot be
    /// drawn as is TOLD, not silently given a table.
    #[test]
    fn a_pane_may_only_choose_a_view_its_node_supports() {
        let b = bus_with(&[("A", serde_json::json!({"px": "1.5"}))]);
        let t = b.topic("gen.market").expect("declared");

        // No `view` at all is the grid, which every node supports.
        assert_eq!(view_of(&serde_json::json!({}), t), Ok(View::Grid));
        assert_eq!(
            view_of(&serde_json::json!({ "view": "grid" }), t),
            Ok(View::Grid)
        );

        // `market` has THREE numeric fields and ONE tag, so it declares bars
        // and a sparkline, but NOT a gauge (which wants exactly one number to
        // show) and NOT a heatmap (which wants two tags to lay out).
        let declared = t.schema.views();
        assert!(declared.contains(&View::Bars), "{declared:?}");
        assert!(!declared.contains(&View::Gauge), "{declared:?}");
        assert!(!declared.contains(&View::Heatmap), "{declared:?}");
        assert_eq!(
            view_of(&serde_json::json!({ "view": "bars" }), t),
            Ok(View::Bars)
        );

        let refused = view_of(&serde_json::json!({ "view": "heatmap" }), t);
        assert!(
            refused
                .as_ref()
                .is_err_and(|m| m.contains("cannot be drawn")),
            "a view the data cannot be was accepted: {refused:?}"
        );
        // And a name no build knows is refused by NAME rather than falling back
        // to a grid, which would lose what the layout file said.
        let unknown = view_of(&serde_json::json!({ "view": "line" }), t);
        assert!(
            unknown.as_ref().is_err_and(|m| m.contains("no such view")),
            "{unknown:?}"
        );
    }

    /// Only the grid is drawn today, and the type says so rather than each
    /// caller guessing.
    #[test]
    fn only_the_grid_is_drawn_so_far() {
        assert!(View::Grid.is_drawn());
        for v in [
            View::Bars,
            View::Sparkline,
            View::Gauge,
            View::Heatmap,
            View::Json,
            View::Text,
        ] {
            assert!(!v.is_drawn(), "{} claims to be drawn", v.as_str());
        }
    }
    use super::super::super::paint::row::Align;
    use super::*;
    use crate::node::schema::Schema;

    fn schema(json: serde_json::Value) -> Schema {
        serde_json::from_value(json).expect("a well-formed schema")
    }

    fn market() -> Schema {
        schema(serde_json::json!({
            "measurement": "market",
            "tags": [{"id": "symbol"}],
            "fields": [
                {"id": "px", "type": "decimal"},
                {"id": "name", "type": "text"},
                {"id": "strike", "type": "decimal"},
                {"id": "hidden", "type": "integer", "visible": false},
            ],
        }))
    }

    fn point(sym: &str, fields: serde_json::Value) -> crate::node::point::Point {
        market()
            .decode_point(&serde_json::json!({
                "tags": {"symbol": sym},
                "fields": fields,
                "time": 1,
            }))
            .expect("a decodable point")
    }

    fn bus_with(points: &[(&str, serde_json::Value)]) -> Bus {
        let mut b = Bus::new();
        b.declare("gen", market()).expect("declared");
        for (sym, f) in points {
            b.publish("gen", point(sym, f.clone())).expect("landed");
        }
        b
    }

    /// **The columns are the manifest's, in its order, and a hidden field is
    /// not drawn.**
    #[test]
    fn the_header_is_the_declared_shape() {
        let b = bus_with(&[("A", serde_json::json!({"px": "1.5"}))]);
        let t = b.topic("gen.market").expect("declared");
        let h = &rows(t, &all_columns(t))[0];
        let names: Vec<&str> = h.cells.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(
            names,
            vec!["SYMBOL", "PX", "NAME", "STRIKE"],
            "tags first, then fields in DECLARED order, and `hidden` withheld"
        );
    }

    /// **A field a point does not carry draws EMPTY, never zero.**
    ///
    /// An absent strike on an equity is not a strike of nought. Drawing a zero
    /// would be inventing a number the node never sent, in the column where a
    /// trader is least able to tell the difference.
    #[test]
    fn an_absent_field_is_blank_and_not_a_zero() {
        let b = bus_with(&[("A", serde_json::json!({"px": "1.5", "name": "Acme"}))]);
        let t = b.topic("gen.market").expect("declared");
        let r = &rows(t, &all_columns(t))[1];
        let cells: Vec<&str> = r.cells.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(cells, vec!["A", "1.5", "Acme", ""], "strike is blank");
    }

    /// **A decimal draws from its own exact string, not through a float.**
    ///
    /// The whole reason the type exists. `0.1 + 0.2` is the canonical example;
    /// a price with more digits than an `f64` can hold is the real one.
    #[test]
    fn a_decimal_keeps_every_digit_it_arrived_with() {
        let exact = "123456789012345678.123456789";
        let b = bus_with(&[("A", serde_json::json!({ "px": exact }))]);
        let t = b.topic("gen.market").expect("declared");
        let r = &rows(t, &all_columns(t))[1];
        assert_eq!(
            r.cells[1].text, exact,
            "a decimal went through a float on the way to the screen"
        );
        assert_eq!(r.cells[1].align, Align::Right, "and numbers align right");
    }

    /// **Rows are keyed by the SERIES key**, so a selection survives a refresh.
    #[test]
    fn a_row_is_keyed_by_its_series_and_not_its_position() {
        let b = bus_with(&[
            ("A", serde_json::json!({"px": "1"})),
            ("B", serde_json::json!({"px": "2"})),
        ]);
        let t = b.topic("gen.market").expect("declared");
        let out = rows(t, &all_columns(t));
        assert_eq!(out.len(), 3, "a header and two rows");
        assert!(
            out[1].key.contains("A") && out[2].key.contains("B"),
            "keys are derived from the tags: {:?}",
            out.iter().map(|r| &r.key).collect::<Vec<_>>()
        );
        assert_ne!(
            out[0].key, out[1].key,
            "the header cannot collide with a row"
        );
    }

    /// **Binding: explicit beats node, node beats the only-one fallback, and
    /// two feeds refuse to guess.**
    #[test]
    fn a_pane_binds_explicitly_then_by_node_then_only_when_unambiguous() {
        let b = bus_with(&[("A", serde_json::json!({"px": "1"}))]);

        assert_eq!(
            bind(&b, &serde_json::json!({"topic": "gen.market"})),
            Bound::Named("gen.market".into())
        );
        assert_eq!(
            bind(&b, &serde_json::json!({"node": "gen"})),
            Bound::ViaNode("gen.market".into())
        );
        // Unbound, one feed: no ambiguity, so show it.
        assert_eq!(
            bind(&b, &serde_json::json!({})),
            Bound::OnlyOne("gen.market".into())
        );
        // A named topic that is not there says so rather than falling back —
        // falling back would draw one feed under another feed's name.
        assert!(matches!(
            bind(&b, &serde_json::json!({"topic": "nope.x"})),
            Bound::Missing(_)
        ));

        // Two feeds: refuse to guess. Which one a `BTreeMap` yields first is
        // not a decision a pane's content should depend on.
        let mut two = b;
        two.declare(
            "news",
            schema(serde_json::json!({
                "measurement": "news",
                "fields": [{"id": "title", "type": "text"}],
            })),
        )
        .expect("declared");
        // Two feeds and no instruction: ASK, naming both. Falling back to the
        // placeholder would say "no data layer" to an operator watching two
        // live feeds.
        assert_eq!(
            bind(&two, &serde_json::json!({})),
            Bound::Ambiguous(vec!["gen.market".into(), "news.news".into()])
        );
        // But naming one still works with two on the bus.
        assert_eq!(
            bind(&two, &serde_json::json!({"node": "news"})),
            Bound::ViaNode("news.news".into())
        );
    }

    /// **An unconfigured pane on an empty bus is UNBOUND, not broken.**
    ///
    /// It must fall back to whatever the pane draws without a feed. Reporting
    /// "no feed is running" in every pane of a console that has none is noise
    /// on every pane at once, and it painted over the placeholder that says
    /// what the pane actually is.
    #[test]
    fn an_empty_bus_leaves_a_pane_unbound_rather_than_broken() {
        assert_eq!(bind(&Bus::new(), &serde_json::json!({})), Bound::Unbound);
        // But a pane that NAMED a topic still hears about it.
        assert!(matches!(
            bind(&Bus::new(), &serde_json::json!({"topic": "gen.market"})),
            Bound::Missing(_)
        ));
    }
}
