//! [`Table`] — the one shape tabular data takes in the console.
//!
//! Every grid-backed widget answers the same question ("what are the columns
//! and rows this frame?") and every one of them used to answer it as a bare
//! `(Vec<Column>, Vec<GridRow>)`. Seven of those, plus the data sources, plus
//! the grid on the receiving end. A tuple is a type with no name, which means:
//!
//! - the rules that hold BETWEEN the two halves — every row has one cell per
//!   column, a row's `key` is unique — have nowhere to live, so each producer
//!   re-derives them and some get it wrong,
//! - there is nothing to hang `is_empty` / `column_index` / `find` on, so those
//!   get rewritten per widget,
//! - and the two halves can be swapped at a call site with no complaint from
//!   the compiler beyond a type error if they happen to differ.
//!
//! So: one named type, one set of constructors, one set of invariants. A widget
//! builds a `Table`, a data source produces a `Table`, the grid renders a
//! `Table`.
//!
//! The type deliberately stays *dumb*: it is presentation-ready text plus tones,
//! not a query engine. Filtering, search, highlight rules and sorting belong to
//! [`Grid`](super::grid::Grid), which already has them and applies them
//! uniformly to every producer. A `Table` that could filter itself would be a
//! second place for a rule that already has a home.
// `quant-tui` builds as two BINARIES with no lib target, so `dead_code` cannot
// see `#[cfg(test)]` usage: every item here that only tests call reads as dead.
// The items below are this module's public surface — a driver author calls
// `Config::new`, `kinds`, `Sink::dropped`; `:sources` and the status board grew
// out of the rest. Giving the crate a lib target is the structural fix and
// removes this (tracked as its own task); a blanket allow is the cost until then.
#![allow(dead_code)]

use serde_json::Value;

use super::grid::{Column, GridCell, GridRow};
use super::widget::{Align, Tone};

mod json;

pub use json::rows_against;

/// Columns and the rows that fill them.
///
/// The invariant, enforced by the constructors and by
/// [`normalize`](Table::normalize): **every row has exactly one cell per
/// column**. A short row draws a ragged table; a long one silently hides data
/// past the last header. Neither is worth catching at the render layer, where
/// the producer that caused it is no longer in scope.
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
    /// speaks JSON. See [`json`] for what counts as a record.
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

    /// Give every row exactly one cell per column.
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
    }

    /// Whether any two rows share an identity.
    ///
    /// Not fixed automatically: a duplicate key means the *producer* has no
    /// real identity for its rows and should say so (by falling back to an
    /// index), rather than having one silently invented underneath it. Used by
    /// tests and by the `sources` widget's diagnostics.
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

/// A row whose cells carry tones, in column order.
pub fn toned_row(key: impl Into<String>, cells: Vec<(String, Tone)>) -> GridRow {
    GridRow {
        key: key.into(),
        cells: cells
            .into_iter()
            .map(|(t, tone)| GridCell::text(t).toned(tone))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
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
    fn duplicate_identities_are_reported_not_repaired() {
        let table = Table::of(&["x"], vec![row("same", &["1"]), row("same", &["2"])]);
        assert!(
            table.has_duplicate_keys(),
            "the producer has no real identity and should be told, not patched"
        );
        assert!(!t().has_duplicate_keys());
    }

    #[test]
    fn the_tuple_every_widget_used_to_return_converts() {
        let table: Table = (vec![column("a", Align::Left)], vec![row("k", &["v"])]).into();
        assert_eq!(table.len(), 1);
        assert!(!table.is_empty());
        assert!(Table::empty().is_empty());
    }
}
