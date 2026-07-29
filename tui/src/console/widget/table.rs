//! [`Table`] — the one shape tabular data takes in the console.
//!
//! Everything grid-backed answers the same question ("what are the columns and
//! rows this frame?") and every one of them used to answer it as a bare
//! `(Vec<Column>, Vec<GridRow>)` — seven widgets and the data sources behind
//! them, plus the grid on the receiving end. A tuple is a type with no name,
//! which means:
//!
//! - the rules that hold BETWEEN the two halves — every row has one cell per
//!   column, a row's `key` is unique — have nowhere to live, so each producer
//!   re-derives them and some get it wrong,
//! - there is nothing to hang `is_empty` / `column_index` / `find` on, so those
//!   get rewritten per widget,
//! - and the two halves can be swapped at a call site with no complaint from
//!   the compiler beyond a type error if they happen to differ.
//!
//! So: one named type, one set of constructors, one set of invariants —
//! whatever builds rows builds a `Table`, and the grid renders a `Table`.
//!
//! Those seven widgets and their sources are deleted; the type outlived them on
//! purpose, because it is the contract the replacement is written against. The
//! planned `View::render(&self, t: &Table)` of
//! `docs/planning/console-plugins.md` §6 takes exactly this, so the argument
//! above is about the NEXT set of producers as much as the last.
//!
//! The type deliberately stays *dumb*: it is presentation-ready text plus tones,
//! not a query engine. Filtering, search, highlight rules and sorting belong to
//! [`Grid`](super::grid::Grid), which already has them and applies them
//! uniformly to every producer. A `Table` that could filter itself would be a
//! second place for a rule that already has a home.
use serde_json::Value;

use super::super::paint::row::Align;
use super::grid::{Column, GridCell, GridRow};

pub(crate) mod json;

pub use json::rows_against;

/// Columns and the rows that fill them.
///
/// Two invariants, enforced by the constructors and by
/// [`normalize`](Table::normalize):
///
/// 1. **Every row has exactly one cell per column.** A short row draws a ragged
///    table; a long one silently hides data past the last header. Neither is
///    worth catching at the render layer, where the producer that caused it is
///    no longer in scope.
/// 2. **Every row key is unique.** The key is the row's identity — what the
///    cursor, the visual anchor and alert dedup are all held by — so a repeat
///    is two rows the grid cannot tell apart, so a repeat is suffixed with the
///    row's position.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<GridRow>,
}

impl Table {
    /// An empty table with no columns — what a widget shows before its first
    /// payload arrives.
    pub fn empty() -> Table {
        Table::default()
    }

    /// A table from parts, padded and truncated so the invariant holds.
    pub fn new(columns: Vec<Column>, rows: Vec<GridRow>) -> Table {
        let mut t = Table { columns, rows };
        t.normalize();
        t
    }

    /// Shape a JSON payload into a table — the rule shared by every source that
    /// speaks JSON. See the `json` submodule for what counts as a record.
    pub fn from_json(v: &Value) -> Table {
        json::table(v)
    }

    /// A table whose columns are titles and whose rows are plain text, for the
    /// widgets that build a fixed shape by hand.
    pub fn of(titles: &[&str], rows: Vec<GridRow>) -> Table {
        Table::new(
            titles.iter().map(|t| column(t, Align::Left)).collect(),
            rows,
        )
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Which column has this key. The lookup every filter, highlight rule and
    /// alert needs, hoisted out of the row loops that used to do it per row.
    pub fn column_index(&self, key: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.key == key)
    }

    /// The row with this identity. Identity, never index: a cursor held by
    /// position lands on a different record when a row above it is deleted.
    pub fn find(&self, key: &str) -> Option<&GridRow> {
        self.rows.iter().find(|r| r.key == key)
    }

    /// One cell's text by row identity and column key — `None` if either is
    /// absent, rather than an empty string that cannot be told from a blank.
    pub fn cell(&self, row_key: &str, column_key: &str) -> Option<&str> {
        let i = self.column_index(column_key)?;
        self.find(row_key)?.cells.get(i).map(|c| c.text.as_str())
    }

    /// Add a column and a cell for it to every existing row, so the invariant
    /// survives. Used by the widgets that decorate a shaped payload.
    pub fn push_column(&mut self, col: Column, mut fill: impl FnMut(&GridRow) -> GridCell) {
        let cells: Vec<GridCell> = self.rows.iter().map(&mut fill).collect();
        self.columns.push(col);
        for (row, cell) in self.rows.iter_mut().zip(cells) {
            row.cells.push(cell);
        }
    }

    /// Give every row exactly one cell per column, and its own identity.
    ///
    /// Public because a widget that builds rows incrementally can call it once
    /// at the end rather than counting cells as it goes.
    pub fn normalize(&mut self) {
        let n = self.columns.len();
        for row in &mut self.rows {
            row.cells.truncate(n);
            while row.cells.len() < n {
                row.cells.push(GridCell::text(""));
            }
        }
        self.dedupe_keys();
    }

    /// Append streamed rows, keep the last `window`, and give each new row an
    /// identity nothing already in the table holds.
    ///
    /// **Not `Table::new` over the accumulated window**, which is what the
    /// supervisor did and which grew a key by a character per frame. The rows
    /// already here have been through [`normalize`](Self::normalize), so their
    /// keys are already disambiguated — re-running the dedup over them
    /// re-disambiguates the disambiguation. On a stream whose records all carry
    /// the same identity value (`{"symbol":"BTC-USD",...}`, every frame) that
    /// compounds: with `WINDOW` at 5000 the newest key reached ~5 000
    /// characters and the window held ~13 MB of key strings, all of it rehashed
    /// on the UI thread on every frame. Appending only the new rows keeps the
    /// longest key around a dozen characters.
    ///
    /// `seq` is how many rows this table has been given BEFORE these — the
    /// supervisor's `received`. A collision is broken with that number rather
    /// than with the row's position, because a position repeats once the window
    /// starts dropping from the front, and a repeat is what forced the old code
    /// to keep pushing characters. A count only goes up.
    pub fn append(&mut self, rows: Vec<GridRow>, window: usize, seq: u64) {
        let n = self.columns.len();
        let mut keys: std::collections::HashSet<&str> =
            self.rows.iter().map(|r| r.key.as_str()).collect();
        let mut taken: Vec<GridRow> = Vec::with_capacity(rows.len());
        for (i, mut row) in rows.into_iter().enumerate() {
            row.cells.truncate(n);
            while row.cells.len() < n {
                row.cells.push(GridCell::text(""));
            }
            if keys.contains(row.key.as_str()) || taken.iter().any(|t: &GridRow| t.key == row.key) {
                row.key = format!("{}#{}", row.key, seq + i as u64);
            }
            taken.push(row);
        }
        keys.clear();
        self.rows.extend(taken);
        if self.rows.len() > window {
            self.rows.drain(..self.rows.len() - window);
        }
    }

    /// Suffix a repeated row key with its position, so no two rows share one
    /// identity.
    ///
    /// This used to be refused on principle — a duplicate key meant the
    /// producer had no real identity and "should say so" — but nothing ever
    /// listened: [`has_duplicate_keys`](Self::has_duplicate_keys) had no caller
    /// outside the tests, so "reported" meant reported to nobody while the grid
    /// quietly misbehaved. Identity is what the cursor, the visual anchor and
    /// alert dedup are keyed on, and `SELECT symbol, ...` over a trade log
    /// repeats by nature: the second `BTC-USD` row could never raise an alert
    /// (the first had already armed that `rule|row`) and the cursor jumped back
    /// to the first on every poll.
    ///
    /// Per row rather than dropping the whole table to positional keys: the
    /// rows that DO have an identity keep it, which is what holds a cursor
    /// still while a source streams.
    fn dedupe_keys(&mut self) {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (i, row) in self.rows.iter_mut().enumerate() {
            if seen.insert(row.key.clone()) {
                continue;
            }
            row.key = format!("{}#{i}", row.key);
            // The disambiguated key can itself collide with a literal one.
            while !seen.insert(row.key.clone()) {
                row.key.push('#');
            }
        }
    }

    /// Whether any two rows share an identity — the invariant
    /// [`normalize`](Self::normalize) enforces, asserted by tests and available
    /// to a widget that builds rows without going through a `Table`.
    pub fn has_duplicate_keys(&self) -> bool {
        let mut seen = std::collections::BTreeSet::new();
        self.rows.iter().any(|r| !seen.insert(r.key.as_str()))
    }
}

impl From<(Vec<Column>, Vec<GridRow>)> for Table {
    fn from((columns, rows): (Vec<Column>, Vec<GridRow>)) -> Table {
        Table::new(columns, rows)
    }
}

/// The number behind a JSON value, whether it arrived as a number or a STRING.
///
/// The server encodes money and decimals as strings to avoid float rounding on
/// the wire — `"equity": "10412.50"`, `"price": "70000.00"` — so `as_f64` is
/// `None` for every figure that matters. A cell without its quantity cannot be
/// matched by `Op::Eq`/`Ne`, which consult only the quantity: `price eq 70000`
/// matched nothing while the operator read `70000.00`, and `price ne 70000` fired
/// on that row. `Gt`/`Lt` survived on a text fallback, which is why it went
/// unnoticed — half of an operator's rules worked.
///
/// ONE definition, for every row builder there is. There were three when this
/// was written — `widget::gnum` for server routes, `json::row` for JSON
/// sources, and the sqlite driver — and it was fixed in `gnum` alone first,
/// which left the source path, the one every data source actually used, still
/// broken. Two of the three are deleted; the rule stays here rather than
/// folding back into `json`, so the next producer inherits it instead of
/// re-deriving it.
pub fn number_of(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        Value::String(s) => decimal(s.trim()),
        _ => None,
    }
}

/// A string that is a FIGURE, not an identifier that happens to be digits.
///
/// The distinction matters because `Op::Eq` compares the quantity when a cell
/// has one: attaching a number to every parseable string made `id eq 7` match a
/// row whose id is `007`, and `id ne 7` exclude it — which is not what filtering
/// an id means, and which `grid`'s own test says must not happen. That test
/// passed anyway, because it builds its cell by hand; the production path was
/// the one that broke the rule.
///
/// So: a plain decimal only. An optional sign, digits, an optional fractional
/// part — and NO redundant leading zero, which is what marks a padded
/// identifier (`007`, `0042`). `1e9`, `0x10`, `NaN` and `inf` are not figures
/// either: the last two are worse than useless, because a non-finite value makes
/// both `Gt` and `Lt` false and the row vanishes from either comparison.
fn decimal(s: &str) -> Option<f64> {
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (int, frac) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    if int.is_empty() || !int.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if frac.is_some_and(|f| f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    // `0` and `0.25` are figures; `007` and `00.5` are padding.
    if int.len() > 1 && int.starts_with('0') {
        return None;
    }
    s.parse::<f64>().ok().filter(|x| x.is_finite())
}

/// A cell for a figure: the text as rendered, plus the quantity behind it.
///
/// Every row builder showing a number from a payload builds its cell here.
pub fn figure(text: impl Into<String>, from: Option<&Value>) -> GridCell {
    let cell = GridCell::text(text);
    match number_of(from) {
        Some(x) => cell.valued(x),
        None => cell,
    }
}

/// A column with a key equal to its title — the common case.
pub fn column(title: &str, align: Align) -> Column {
    Column {
        key: title.to_string(),
        title: title.to_string(),
        align,
    }
}

/// A row from plain strings, in column order.
pub fn row(key: impl Into<String>, cells: &[&str]) -> GridRow {
    GridRow {
        key: key.into(),
        cells: cells.iter().map(|t| GridCell::text(*t)).collect(),
    }
}

#[cfg(test)]
mod tests {

    /// EVERY row builder attaches the quantity behind a figure — including for
    /// the STRING form the server actually sends.
    ///
    /// The class test. It was fixed in `widget::gnum` first and that left the
    /// path every data source uses — `json::row` — still comparing text: an `eq`
    /// filter on any JSON source matched nothing while the number was on
    /// screen, and `ne` fired on that row. `Gt`/`Lt` worked via a text fallback,
    /// which is how half-working hid it.
    #[test]
    fn every_row_builder_attaches_the_number_behind_a_figure() {
        // The shared parser, on both wire shapes and the things that are not
        // numbers.
        assert_eq!(number_of(Some(&serde_json::json!(70000.0))), Some(70000.0));
        assert_eq!(
            number_of(Some(&serde_json::json!("70000.00"))),
            Some(70000.0)
        );
        assert_eq!(number_of(Some(&serde_json::json!(" +2.10 "))), Some(2.10));
        assert_eq!(number_of(Some(&serde_json::json!("n/a"))), None);
        assert_eq!(number_of(Some(&serde_json::json!(null))), None);
        assert_eq!(number_of(None), None);

        // An IDENTIFIER that happens to be digits is NOT widened into a number.
        // `grid`'s own test says `007` must not equal `7`; it passed while the
        // production path broke the rule, because it built its cell by hand.
        assert_eq!(
            number_of(Some(&serde_json::json!("007"))),
            None,
            "padded id"
        );
        assert_eq!(number_of(Some(&serde_json::json!("0042"))), None);
        assert_eq!(number_of(Some(&serde_json::json!("00.5"))), None);
        // But a plain zero and a fraction below one still are figures.
        assert_eq!(number_of(Some(&serde_json::json!("0"))), Some(0.0));
        assert_eq!(number_of(Some(&serde_json::json!("0.25"))), Some(0.25));
        assert_eq!(number_of(Some(&serde_json::json!("-0.0250"))), Some(-0.025));

        // Nor is anything that is not a plain decimal. `NaN`/`inf` matter most:
        // a non-finite value makes `Gt` AND `Lt` false, so the row vanishes from
        // either comparison rather than falling back to text.
        for not_a_figure in ["1e9", "0x10", "NaN", "inf", "-inf", "1.2.3", "5m", ""] {
            assert_eq!(
                number_of(Some(&serde_json::json!(not_a_figure))),
                None,
                "{not_a_figure:?} is not a figure"
            );
        }
        assert_eq!(
            number_of(Some(&serde_json::json!(f64::NAN))),
            None,
            "nor a NaN number"
        );

        // And an id column from a REAL payload keeps `eq` exact.
        let t = Table::from_json(&serde_json::json!([
            {"id": "007", "px": "1.50"},
            {"id": "7", "px": "2.50"},
        ]));
        let id = t.column_index("id").expect("id column");
        assert_eq!(t.rows[0].cells[id].num, None, "`007` is an id, not 7");
        assert_eq!(t.rows[1].cells[id].num, Some(7.0), "`7` is a number");

        // And the JSON table path — what an http source produces — carries it.
        let t = Table::from_json(&serde_json::json!([
            {"symbol": "BTC-USD", "price": "70000.00", "qty": 3},
        ]));
        let col = |k: &str| t.column_index(k).unwrap_or_else(|| panic!("{k} column"));
        let row = &t.rows[0];
        assert_eq!(
            row.cells[col("price")].num,
            Some(70000.0),
            "a string-encoded figure carries its quantity"
        );
        assert_eq!(
            row.cells[col("qty")].num,
            Some(3.0),
            "so does a plain number"
        );
        assert_eq!(
            row.cells[col("symbol")].num,
            None,
            "and a symbol is not a number"
        );
        // The rendering is untouched — this is about the value, not the text.
        assert_eq!(row.cells[col("price")].text, "70000.00");
    }

    /// The JSON path holds the unique-key invariant, like every other producer.
    ///
    /// Regression: `from_json` built the struct literal directly instead of
    /// going through `Table::new`, so `dedupe_keys` never ran on it — while the
    /// type's doc says the invariant is enforced by the constructors and the
    /// sqlite path, which does go through one, came out correct. Two rows with
    /// the same key are two rows the grid cannot tell apart: the cursor snaps
    /// back to the first on every poll and the second can never arm an alert.
    #[test]
    fn the_json_path_gives_duplicate_records_distinct_keys() {
        let t = Table::from_json(&serde_json::json!([
            {"symbol": "BTC-USD", "px": 1},
            {"symbol": "BTC-USD", "px": 2},
        ]));
        assert_eq!(t.rows.len(), 2);
        assert_ne!(
            t.rows[0].key, t.rows[1].key,
            "two rows under one key are indistinguishable to the grid"
        );
    }
    use super::*;

    fn t() -> Table {
        Table::of(
            &["name", "state"],
            vec![row("a", &["a", "RUNNING"]), row("b", &["b", "STOPPED"])],
        )
    }

    #[test]
    fn a_short_row_is_padded_and_a_long_one_truncated() {
        // The producer got the count wrong. A ragged table and silently hidden
        // data are both worse than a blank cell.
        let table = Table::new(
            vec![column("a", Align::Left), column("b", Align::Left)],
            vec![row("short", &["only"]), row("long", &["1", "2", "3"])],
        );
        assert_eq!(table.rows[0].cells.len(), 2);
        assert_eq!(table.rows[0].cells[1].text, "");
        assert_eq!(table.rows[1].cells.len(), 2);
        assert_eq!(table.rows[1].cells[1].text, "2");
    }

    #[test]
    fn lookups_are_by_identity_not_position() {
        let table = t();
        assert_eq!(table.column_index("state"), Some(1));
        assert_eq!(table.column_index("nope"), None);
        assert_eq!(table.find("b").expect("present").cells[1].text, "STOPPED");
        assert_eq!(table.cell("a", "state"), Some("RUNNING"));
        assert_eq!(table.cell("a", "nope"), None);
        assert_eq!(table.cell("nope", "state"), None);
    }

    #[test]
    fn pushing_a_column_keeps_every_row_the_same_width() {
        let mut table = t();
        table.push_column(column("pnl", Align::Right), |r| {
            GridCell::text(if r.key == "a" { "+1" } else { "-1" })
        });
        assert_eq!(table.columns.len(), 3);
        assert!(table.rows.iter().all(|r| r.cells.len() == 3));
        assert_eq!(table.cell("b", "pnl"), Some("-1"));
    }

    #[test]
    fn pushing_a_column_onto_an_empty_table_is_not_a_panic() {
        let mut table = Table::empty();
        table.push_column(column("x", Align::Left), |_| GridCell::text(""));
        assert_eq!(table.columns.len(), 1);
        assert!(table.is_empty());
    }

    #[test]
    fn duplicate_identities_are_disambiguated_by_position() {
        let table = Table::of(&["x"], vec![row("same", &["1"]), row("same", &["2"])]);
        assert!(!table.has_duplicate_keys());
        assert_eq!(table.rows[0].key, "same", "the first keeps its identity");
        assert_eq!(table.rows[1].key, "same#1");
        // The one that already had an identity of its own is untouched.
        assert!(!t().has_duplicate_keys());
    }

    /// The suffix does not collide with a row that literally carries it.
    #[test]
    fn a_disambiguated_key_that_already_exists_is_pushed_further() {
        let table = Table::of(
            &["x"],
            vec![row("a", &["1"]), row("a", &["2"]), row("a#1", &["3"])],
        );
        assert!(!table.has_duplicate_keys(), "{:?}", table.rows);
        assert_eq!(table.rows[1].key, "a#1");
        assert_eq!(table.rows[2].key, "a#1#2", "the literal one moved aside");
    }

    #[test]
    fn the_tuple_every_widget_used_to_return_converts() {
        let table: Table = (vec![column("a", Align::Left)], vec![row("k", &["v"])]).into();
        assert_eq!(table.len(), 1);
        assert!(!table.is_empty());
        assert!(Table::empty().is_empty());
    }
}
