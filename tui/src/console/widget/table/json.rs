//! Turning arbitrary JSON into a table.
//!
//! Anything that hands the console JSON needs the same answer to the same
//! question — where are the records, and what are the columns — so the rule
//! lives here once. It was written for three drivers at once (an HTTP endpoint,
//! an SSE frame, an InfluxDB response), and the reason for one copy is what the
//! three of them showed: written separately they drift, into slightly different
//! ideas of where the records are and different column orders for the same
//! payload. Those drivers are gone with the rest of the data layer; the planned
//! plugin nodes speak JSONL (`docs/planning/console-plugins.md`), so the same
//! question is asked again by more callers, not fewer.
//!
//! The shape rule, in order:
//!
//! 1. An **array of objects** is the table.
//! 2. An **object with exactly one array-of-objects field** is the table (the
//!    `{"bots": [...]}` envelope every quant route uses).
//! 3. An object with several such fields uses the *first by key order*, so the
//!    choice is stable across payloads rather than depending on serialization.
//! 4. A **single object** is a one-row table.
//! 5. An **array of scalars** is a one-column table.
//!
//! Columns are the union of every record's keys: **sorted within a record**,
//! then **appended across records**, so a field only later rows carry does not
//! resort the header an operator is already reading.
//!
//! The sort is EXPLICIT, and that matters. `serde_json`'s `Map` is a `BTreeMap`
//! by default but an `IndexMap` under the `preserve_order` feature — and features
//! unify across a workspace, so another crate turning it on would silently
//! change this console's column order. Relying on the map's own iteration order
//! made `cargo test -p quantui` and `cargo test --workspace` disagree. Column
//! order is presentation this module owns; it must not be a function of who else
//! is in the build graph.

use serde_json::{Map, Value};

use super::Table;
use crate::console::paint::row::Align;
use crate::console::widget::grid::{Column, GridRow};

/// The keys tried, in order, as a row's stable identity. A grid needs one so
/// the cursor and any selection survive a refresh; falling back to the row's
/// index would move the operator's cursor whenever a row above it was deleted.
const ID_KEYS: [&str; 6] = ["id", "key", "name", "symbol", "time", "timestamp"];

/// Columns and rows for a JSON payload.
pub(super) fn table(v: &Value) -> Table {
    let records = records(v);
    let columns = columns(&records);
    let rows = records
        .iter()
        .enumerate()
        .map(|(i, r)| row(r, &columns, i))
        .collect();
    // Through the CONSTRUCTOR, not the struct literal. `Table`'s own doc says
    // the unique-key invariant is "enforced by the constructors", and this path
    // built the literal directly — so a payload with two records sharing an
    // `ID_KEYS` value (two rows for one symbol, say) produced two rows the grid
    // could not tell apart: the cursor snapped back to the first on every poll
    // and the second could never arm an alert. The sqlite path went through
    // `Table::new` and came out right, so the two producers disagreed.
    Table::new(columns, rows)
}

/// Rows only, against columns already known — the streaming case, where the
/// header was fixed by the first frame and later frames must line up with it
/// rather than inventing their own.
pub fn rows_against(v: &Value, columns: &[Column], offset: usize) -> Vec<GridRow> {
    records(v)
        .iter()
        .enumerate()
        .map(|(i, r)| row(r, columns, offset + i))
        .collect()
}

/// Find the records in a payload.
fn records(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(items) => items.clone(),
        Value::Object(map) => {
            // The envelope case: one field holding the array.
            //
            // Preferring an array OF OBJECTS is what the rule always said and
            // the code did not do. Taking the lowest-keyed array of any element
            // type breaks the column-vector shape that ClickHouse, Presto and
            // the InfluxDB family all return —
            // `{"columns": ["ts","price"], "rows": [{...}]}` — because
            // `columns` sorts first and holds strings: its elements became the
            // table and every actual row was discarded, with no error and a
            // `running` state. A sidecar `{"errors": [], "data": [...]}` fails
            // the same way.
            //
            // Lowest key still decides BETWEEN arrays of objects, so the choice
            // stays deterministic (see the module note on `preserve_order`).
            // An EMPTY array qualifies too. A query that matched nothing is an
            // everyday answer, and `{"columns": [...], "rows": []}` is how
            // several engines spell it — with `rows` empty, this filter used to
            // reject it and the fallback below picked `columns`, whose two
            // strings became two fabricated DATA rows reading `ts` and `price`.
            // That is the very failure the note above says this filter exists to
            // prevent, reached through the back door by an empty result.
            let records_array = |v: &&Value| {
                matches!(v, Value::Array(items)
                    if items.is_empty() || items.iter().any(|i| matches!(i, Value::Object(_))))
            };
            let is_empty = |v: &Value| matches!(v, Value::Array(i) if i.is_empty());
            let chosen = map
                .iter()
                .filter(|(_, v)| records_array(v))
                // One that HAS records beats one that does not, and only then
                // does the lowest key decide. Without the first term the
                // sidecar `{"errors": [], "data": [...]}` would resolve to
                // `errors` — empty, lowest-keyed, and not the records.
                .min_by(|(a, va), (b, vb)| is_empty(va).cmp(&is_empty(vb)).then_with(|| a.cmp(b)))
                .map(|(_, v)| v)
                // Nothing holds records: fall back to any array, so a payload
                // of bare scalars still shows something.
                .or_else(|| {
                    map.iter()
                        .filter(|(_, v)| matches!(v, Value::Array(_)))
                        .min_by(|(a, _), (b, _)| a.cmp(b))
                        .map(|(_, v)| v)
                });
            match chosen {
                Some(Value::Array(items)) => items.clone(),
                // No array field: the object itself is one record.
                _ => vec![v.clone()],
            }
        }
        Value::Null => Vec::new(),
        // A bare scalar is a one-cell table rather than nothing — a source
        // returning `42` should show 42, not an empty grid that reads as broken.
        other => vec![other.clone()],
    }
}

/// The union of the records' keys, in first-seen order.
fn columns(records: &[Value]) -> Vec<Column> {
    let mut keys: Vec<String> = Vec::new();
    let mut scalar = false;
    for r in records {
        match r {
            Value::Object(map) => {
                // Sorted per record, appended across records. Both halves are
                // explicit so the header is identical in every build.
                let mut fresh: Vec<&String> = map
                    .keys()
                    .filter(|k| !keys.iter().any(|x| x == *k))
                    .collect();
                fresh.sort();
                keys.extend(fresh.into_iter().cloned());
            }
            _ => scalar = true,
        }
    }
    if keys.is_empty() {
        // All scalars, or no records at all. One column either way, so an empty
        // result still draws a header instead of a bare box. The no-records case
        // is NAMELESS, and [`is_placeholder`] is how a consumer tells that shape
        // from a real one.
        keys.push(if scalar { "value" } else { "" }.to_string());
    }
    keys.into_iter()
        .map(|k| {
            let align = align_of(records, &k);
            Column {
                title: k.clone(),
                key: k,
                align,
            }
        })
        .collect()
}

/// The value a record carries for `key`.
///
/// An object answers by field. A SCALAR record — a bare number or string in the
/// records array — IS its single column, the one [`table`] names `value`, so it
/// answers for that key and for nothing else.
///
/// **Both the cell builder and the alignment rule ask through here**, because
/// the scalar half used to live in `row`'s TEXT branch alone: the number behind
/// the cell was still fetched with `record.get(&key)`, which answers `None` for
/// anything that is not an object. So a payload of bare numbers drew its digits
/// and carried no quantity — `price eq 70000` matched nothing while the operator
/// read `70000.00` on screen, and the column left-aligned as if it were text.
/// A rule about what a record IS belongs in one place, not once per consumer.
fn field<'a>(record: &'a Value, key: &str) -> Option<&'a Value> {
    match record {
        Value::Object(_) => record.get(key),
        other if key == "value" || key.is_empty() => Some(other),
        _ => None,
    }
}

/// Numbers right-align; everything else left-aligns.
///
/// Decided per COLUMN from the records, not per cell: a column whose values
/// alternate alignment is unreadable, and a null in an otherwise numeric column
/// should not shove one row to the left.
fn align_of(records: &[Value], key: &str) -> Align {
    let mut saw_number = false;
    for r in records {
        match field(r, key) {
            Some(Value::Number(_)) => saw_number = true,
            // A string, bool or array anywhere in the column makes it text.
            Some(Value::String(_) | Value::Bool(_) | Value::Array(_) | Value::Object(_)) => {
                return Align::Left
            }
            _ => {}
        }
    }
    if saw_number {
        Align::Right
    } else {
        Align::Left
    }
}

/// One record against the known columns.
fn row(record: &Value, columns: &[Column], index: usize) -> GridRow {
    let cells = columns
        .iter()
        .map(|c| {
            // ONE lookup, feeding both the text and the number below it. They
            // used to be fetched separately, and only this one knew what a
            // scalar record is — see `field`.
            let raw = field(record, &c.key);
            let text = cell_text(raw);
            // Alignment is a property of the COLUMN, not the cell — the grid
            // reads it from the header, so a cell carries only its text and,
            // for a JSON number, the value behind it (so `price gt 100` on a
            // source is a numeric question, not a lexicographic one).
            // Through the shared builder: a figure the server sent as a STRING
            // (its wire format for money and decimals) carried no quantity here,
            // so an `eq` rule on any http/sse source matched nothing while the
            // number was on screen.
            super::figure(text, raw)
        })
        .collect();
    GridRow {
        key: identity(record, index),
        cells,
    }
}

/// A row's stable identity.
fn identity(record: &Value, index: usize) -> String {
    if let Value::Object(map) = record {
        if let Some(id) = ID_KEYS.iter().find_map(|k| id_of(map, k)) {
            return id;
        }
    }
    // Nothing identifying: the index, which is at least stable for a stream
    // that only appends.
    format!("#{index}")
}

fn id_of(map: &Map<String, Value>, key: &str) -> Option<String> {
    match map.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

/// Render one JSON value as cell text.
fn cell_text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        // A nested object or array is shown compactly rather than dropped: a
        // blank cell where there is data is a lie about the payload.
        Some(other) => other.to_string(),
    }
}

/// Is this the shape [`table`] invents for a payload with NO records?
///
/// One nameless column. It exists so an empty result still draws a header
/// rather than a bare box.
///
/// # The rule
///
/// **A shape derived from REAL records is never replaced by this placeholder.**
///
/// Anything that holds a column shape ACROSS payloads — a pane, a subscription,
/// a stream whose header was fixed by its first frame — must consult this
/// before adopting a newly-derived shape, and keep the one it has when the new
/// one is a placeholder. The rows still flow: an empty payload is an empty row
/// batch, so the table empties and keeps its header, which is the whole point
/// of the placeholder.
///
/// # No caller today. Deliberately kept.
///
/// The predicate lives next to [`columns`], which CREATES the placeholder, so
/// the two cannot drift — that pairing is why it is here and not at the
/// consumer. Its enforcer, `source::Sink::declare`, was deleted with the data
/// layer (`fc57b33`), taking its regression test
/// (`an_empty_payload_does_not_collapse_a_shape_the_source_already_has`) with
/// it. The producer above did NOT go, so the rule is real and currently
/// unenforced rather than obsolete — deleting the predicate would turn a
/// temporarily-unenforced invariant into a permanently-lost one, and the check
/// is only ever written once someone has already watched a header flicker.
///
/// It had to be learned twice before it was written down once. The sse driver
/// carried a `!rows.is_empty()` guard for it; the http poller — which hit it
/// most, since `{"orders": []}` is what a flat account returns — did not, so
/// its header collapsed to one blank column on every empty poll and came back
/// on the next non-empty one, the columns flickering with the data. A widget
/// whose config named real column keys rendered nothing at all while it was
/// collapsed. `Sink::declare` was where every driver went through, which is why
/// the check ended up there.
///
/// **When the plugin bus lands** (`docs/planning/console-plugins.md`): the
/// shape-declaring step of a pane's subscription is the successor to
/// `Sink::declare` and is what must call this — one place every plugin's points
/// pass through, not a guard re-written per plugin. Until then
/// `an_empty_payloads_shape_is_recognisable_as_a_real_ones_is_not` below pins
/// the producer/predicate pair, so a change to either is caught by the build
/// rather than by an operator watching a header flicker.
#[allow(dead_code)]
pub(crate) fn is_placeholder(columns: &[super::Column]) -> bool {
    matches!(columns, [only] if only.key.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn titles(cols: &[Column]) -> Vec<&str> {
        cols.iter().map(|c| c.title.as_str()).collect()
    }
    fn texts(row: &GridRow) -> Vec<&str> {
        row.cells.iter().map(|c| c.text.as_str()).collect()
    }

    #[test]
    fn an_array_of_objects_is_the_table() {
        let Table {
            columns: cols,
            rows,
        } = table(&json!([
            {"symbol": "BTC-USD", "last": 61234.5},
            {"symbol": "ETH-USD", "last": 3410.0},
        ]));
        // Key order — see `column_order_within_a_record_is_key_order`.
        assert_eq!(titles(&cols), ["last", "symbol"]);
        assert_eq!(rows.len(), 2);
        assert_eq!(texts(&rows[0]), ["61234.5", "BTC-USD"]);
        assert_eq!(
            rows[0].key, "BTC-USD",
            "an identifying field became the key"
        );
    }

    #[test]
    fn the_envelope_every_quant_route_uses_is_unwrapped() {
        let Table {
            columns: cols,
            rows,
        } = table(&json!({"bots": [{"name": "band1", "state": "RUNNING"}]}));
        assert_eq!(titles(&cols), ["name", "state"]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, "band1");
    }

    /// Within a record the order is key order, sorted explicitly. Asserted so
    /// the header is known to be *stable* — including across builds, which it
    /// was not while this leaned on `serde_json`'s map ordering.
    #[test]
    fn column_order_within_a_record_is_key_order() {
        let Table { columns: cols, .. } = table(&json!([{"ts": 1, "symbol": "X", "id": "a"}]));
        assert_eq!(titles(&cols), ["id", "symbol", "ts"]);
    }

    #[test]
    fn a_key_only_later_rows_carry_is_appended_not_resorted() {
        // `aaa` sorts first, but the columns an operator is already reading
        // must not jump sideways when a new field turns up in row two.
        let Table {
            columns: cols,
            rows,
        } = table(&json!([
            {"m": 1, "z": 2},
            {"z": 3, "aaa": 4},
        ]));
        assert_eq!(titles(&cols), ["m", "z", "aaa"]);
        // A record missing a column gets a blank, not a shifted row.
        assert_eq!(texts(&rows[1]), ["", "3", "4"]);
    }

    #[test]
    fn numeric_columns_right_align_and_a_mixed_one_does_not() {
        let Table { columns: cols, .. } = table(&json!([
            {"n": 1, "mixed": 1, "s": "x"},
            {"n": 2, "mixed": "two", "s": "y"},
        ]));
        // Key order: mixed, n, s.
        assert_eq!(titles(&cols), ["mixed", "n", "s"]);
        assert_eq!(
            cols[0].align,
            Align::Left,
            "one string makes the whole column text, or rows alternate alignment"
        );
        assert_eq!(cols[1].align, Align::Right, "all numbers");
        assert_eq!(cols[2].align, Align::Left);
    }

    #[test]
    fn a_null_does_not_unalign_a_numeric_column() {
        let Table {
            columns: cols,
            rows,
        } = table(&json!([{"n": 1}, {"n": null}]));
        assert_eq!(cols[0].align, Align::Right);
        assert_eq!(texts(&rows[1]), [""], "null renders as empty, not \"null\"");
    }

    #[test]
    fn a_single_object_is_one_row() {
        let Table {
            columns: cols,
            rows,
        } = table(&json!({"equity": "1000", "mode": "paper"}));
        assert_eq!(titles(&cols), ["equity", "mode"]);
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn scalars_get_a_column_so_the_grid_is_not_mysteriously_empty() {
        let Table {
            columns: cols,
            rows,
        } = table(&json!([1, 2, 3]));
        assert_eq!(titles(&cols), ["value"]);
        assert_eq!(texts(&rows[2]), ["3"]);
        let Table { rows: one, .. } = table(&json!(42));
        assert_eq!(texts(&one[0]), ["42"]);
    }

    /// **A scalar record carries its NUMBER, not just its digits.**
    ///
    /// The text came from the scalar itself and the number from
    /// `record.get(&key)`, which answers `None` for anything that is not an
    /// object — so every cell of a scalar payload was built with no quantity
    /// behind it. `value eq 70000` then matched nothing while `70000` was on
    /// screen, and `value ne 70000` fired on that very row: the half-working
    /// signature this module's own notes say has shipped twice already.
    #[test]
    fn a_scalar_record_is_a_number_the_grid_can_compare() {
        let Table {
            columns: cols,
            rows,
        } = table(&json!([70000, 70001]));
        assert_eq!(titles(&cols), ["value"]);
        assert_eq!(
            rows[0].cells[0].num,
            Some(70000.0),
            "the digits on screen carry the quantity behind them"
        );
        // And the column knows it is numeric, so it right-aligns like every
        // other number column.
        assert_eq!(cols[0].align, Align::Right, "numbers right-align");

        // The wire format for money is a STRING, and it must compare too.
        let Table { rows: money, .. } = table(&json!(["70000.00"]));
        assert_eq!(money[0].cells[0].num, Some(70000.0));
    }

    /// **A query that matched nothing draws nothing — not the column names.**
    ///
    /// `{"columns": [...], "rows": []}` is how several engines spell an empty
    /// result. The records filter demanded an array *containing an object*, so
    /// an empty `rows` failed it and the scalar fallback picked the
    /// lowest-keyed array instead: `columns`, whose strings became fabricated
    /// DATA rows. The operator read `ts` and `price` as results.
    #[test]
    fn an_empty_result_does_not_turn_its_column_names_into_rows() {
        let Table { rows, .. } = table(&json!({"columns": ["ts", "price"], "rows": []}));
        assert!(
            rows.is_empty(),
            "no rows matched, so no rows are drawn: {:?}",
            rows.iter().map(texts).collect::<Vec<_>>()
        );
        // The sidecar shape must not regress the other way: an empty `errors`
        // sorts first, and the records are still what is shown.
        let Table { rows: data, .. } = table(&json!({"errors": [], "data": [{"id": "a"}]}));
        assert_eq!(data.len(), 1, "the records win over an empty sidecar");
    }

    #[test]
    fn an_empty_payload_still_has_a_header() {
        let Table {
            columns: cols,
            rows,
        } = table(&json!([]));
        assert_eq!(cols.len(), 1, "a headerless box reads as broken");
        assert!(rows.is_empty());
        assert!(table(&Value::Null).rows.is_empty());
    }

    /// The placeholder shape is TELLABLE APART from one derived from records.
    ///
    /// The pair, asserted together, because that is the invariant: a consumer
    /// holding a shape across payloads keeps the real one rather than adopting
    /// the nameless column an empty payload shapes to (see `is_placeholder`).
    /// A predicate that said "yes" to both, or "no" to both, would let a header
    /// collapse on every empty poll — which is what happened before the check
    /// existed, and what its deleted enforcer was written to stop.
    #[test]
    fn an_empty_payloads_shape_is_recognisable_as_a_real_ones_is_not() {
        let empty = table(&json!([])).columns;
        assert!(
            is_placeholder(&empty),
            "the invented header is recognisable: {empty:?}"
        );
        let real = table(&json!([{"symbol": "BTC-USD", "px": 1}])).columns;
        assert!(
            !is_placeholder(&real),
            "and a shape from real records is not: {real:?}"
        );
        // A named single column is a real shape too — the test is emptiness of
        // the KEY, not the column count.
        let one = table(&json!([1, 2, 3])).columns;
        assert!(!is_placeholder(&one), "`value` is a name: {one:?}");
    }

    #[test]
    fn a_nested_value_is_shown_rather_than_dropped() {
        let Table { rows, .. } = table(&json!([{"tags": ["a", "b"]}]));
        assert_eq!(texts(&rows[0]), [r#"["a","b"]"#]);
    }

    #[test]
    fn rows_without_an_id_fall_back_to_a_stable_index() {
        let Table { rows, .. } = table(&json!([{"x": 1}, {"x": 2}]));
        assert_eq!(rows[0].key, "#0");
        assert_eq!(rows[1].key, "#1");
    }

    #[test]
    fn a_numeric_id_is_usable_as_an_identity() {
        let Table { rows, .. } = table(&json!([{"id": 7, "x": 1}]));
        assert_eq!(rows[0].key, "7");
    }

    #[test]
    fn an_empty_id_string_is_not_an_identity() {
        // Two rows both keyed "" would collide, and the grid would treat them
        // as one row for selection.
        let Table { rows, .. } = table(&json!([{"id": "", "name": "real"}]));
        assert_eq!(rows[0].key, "real", "it fell through to the next id key");
    }

    #[test]
    fn streaming_rows_line_up_with_the_header_the_first_frame_fixed() {
        let Table { columns: cols, .. } = table(&json!([{"a": 1, "b": 2}]));
        // A later frame carrying an extra field must not shift the columns —
        // the header is already drawn.
        let rows = rows_against(&json!([{"b": 9, "c": 5}]), &cols, 3);
        assert_eq!(
            texts(&rows[0]),
            ["", "9"],
            "c has nowhere to go, and a is blank"
        );
        assert_eq!(rows[0].key, "#3", "the offset keeps stream keys unique");
    }

    /// A sidecar array must not beat the records. This is the shape ClickHouse
    /// / Presto / InfluxDB return, and `columns` sorts before `rows`.
    #[test]
    fn a_column_vector_envelope_shows_its_rows_not_its_column_names() {
        let v = json!({
            "columns": ["ts", "price"],
            "rows": [{"ts": 1, "price": 61234.5}, {"ts": 2, "price": 61240.0}],
        });
        let Table {
            columns: cols,
            rows,
        } = table(&v);
        assert_eq!(titles(&cols), ["price", "ts"], "the records won: {cols:?}");
        assert_eq!(rows.len(), 2, "every data row was being discarded");
        assert_eq!(texts(&rows[0]), ["61234.5", "1"]);

        // The same for an empty sidecar that sorts first.
        let v = json!({"errors": [], "data": [{"id": "a"}]});
        assert_eq!(table(&v).rows.len(), 1);
    }

    /// With no array of records anywhere, a scalar array is still better than
    /// nothing.
    #[test]
    fn a_scalar_array_is_still_used_when_there_are_no_records() {
        let Table { rows, .. } = table(&json!({"values": [1, 2, 3]}));
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn the_first_array_field_by_key_order_is_chosen_deterministically() {
        // Two array fields. The choice must not depend on which one serde
        // yielded first — which, under `preserve_order`, is insertion order.
        // `zeta` is written FIRST here precisely so a map-order implementation
        // fails this test.
        let v = json!({"zeta": [{"a": 1}], "alpha": [{"b": 2}]});
        let Table { columns: cols, .. } = table(&v);
        assert_eq!(
            titles(&cols),
            ["b"],
            "`alpha` wins by key order, every time"
        );
    }
}
