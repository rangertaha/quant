//! The `sqlite` driver: re-run a query on the widget's interval.
//!
//! The answer to "show me data with no server running" that needs no network at
//! all — the console opens the file itself. `dsn` is the path, `query` is the
//! SQL, and the interval is the one on the widget's SOURCE header.
//!
//! **The connection is opened read-only.** A console is a viewer; an operator
//! typing SQL into a widget config should not be able to `DROP TABLE` the
//! catalogue by accident, and a read-only handle makes that a property of the
//! connection rather than a rule someone has to remember. It also means the
//! console cannot take a write lock on a database the engine is using.

use rusqlite::types::ValueRef;
use rusqlite::OpenFlags;

use super::{Batch, Cancel, Config, DataSource, Sink, SourceError, SourceInfo};
use crate::console::grid::{Column, GridCell, GridRow};
use crate::console::table::Table;
use crate::console::widget::Align;

/// Rows one query may return. A `SELECT *` over a year of bars would otherwise
/// pull millions of rows into memory to render a screenful.
const MAX_ROWS: usize = 10_000;

pub struct SqliteSource {
    cfg: Config,
}

impl SqliteSource {
    pub fn new(cfg: &Config) -> SqliteSource {
        SqliteSource { cfg: cfg.clone() }
    }
}

#[async_trait::async_trait]
impl DataSource for SqliteSource {
    fn describe(&self) -> SourceInfo {
        SourceInfo {
            name: self.cfg.name.clone(),
            // Known only once the statement is prepared.
            columns: Vec::new(),
        }
    }

    async fn run(&mut self, sink: Sink, mut cancel: Cancel) -> Result<(), SourceError> {
        let path = Config::resolve(&self.cfg.dsn)?;
        if path.trim().is_empty() {
            return Err(SourceError::config("no database configured (set `dsn`)"));
        }
        let sql = self.cfg.query.trim().to_string();
        if sql.is_empty() {
            return Err(SourceError::config("no query configured"));
        }

        loop {
            if cancel.is_cancelled() {
                return Ok(());
            }
            let (path, sql) = (path.clone(), sql.clone());
            // rusqlite is blocking. On the tokio pool that would park a worker
            // thread for the whole query; a slow one would then be competing
            // with the render tick for a thread.
            let table = tokio::task::spawn_blocking(move || query(&path, &sql))
                .await
                .map_err(|e| SourceError::transient(format!("query task failed: {e}")))??;

            // Rows only once the consumer has the shape to lay them against:
            // a declaration dropped for a full channel is retried next poll,
            // and sending rows regardless would have them truncated to the
            // columns it still had.
            if sink.declare(table.columns) {
                sink.send(Batch::Replace(table.rows));
            }

            if !cancel.sleep(self.cfg.every).await {
                return Ok(());
            }
        }
    }
}

/// Run one query against a read-only connection.
fn query(path: &str, sql: &str) -> Result<Table, SourceError> {
    let conn = rusqlite::Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| {
        // A missing file is a configuration problem, not a transient one:
        // retrying six times will not make the path exist.
        if e.to_string().contains("unable to open database file") {
            SourceError::config(format!("cannot open {path}: {e}"))
        } else {
            SourceError::transient(e)
        }
    })?;

    let mut stmt = conn
        .prepare(sql)
        // A syntax error is the operator's typo. Backing off for two minutes
        // before saying so would hide it behind "retrying".
        .map_err(|e| SourceError::config(format!("{e}")))?;

    let columns: Vec<Column> = stmt
        .column_names()
        .into_iter()
        .map(|name| Column {
            key: name.to_string(),
            title: name.to_string(),
            // SQLite is dynamically typed, so a column's alignment is decided
            // from the values below rather than from a declared type.
            align: Align::Left,
        })
        .collect();
    let ncols = columns.len();

    let mut rows = Vec::new();
    // Per column: has it held only numbers so far?
    let mut numeric = vec![true; ncols];
    let mut result = stmt.query([]).map_err(SourceError::transient)?;
    let mut index = 0usize;
    while let Some(r) = result.next().map_err(SourceError::transient)? {
        if rows.len() >= MAX_ROWS {
            break;
        }
        let mut cells = Vec::with_capacity(ncols);
        for (i, is_num) in numeric.iter_mut().enumerate() {
            let raw = r.get_ref(i).map_err(SourceError::transient)?;
            if !matches!(
                raw,
                ValueRef::Integer(_) | ValueRef::Real(_) | ValueRef::Null
            ) {
                *is_num = false;
            }
            // A NUMBER carries its quantity. The driver already knows which
            // values are numeric — it is tracking exactly that two lines up —
            // and then threw it away, so no SQL column could be matched by an
            // `eq` rule at all: `price eq 70000` on a sqlite source compared
            // `"70000.0"` to `"70000"` as text and found nothing.
            let cell = GridCell::text(text(raw));
            cells.push(match raw {
                ValueRef::Integer(n) => cell.valued(n as f64),
                ValueRef::Real(x) => cell.valued(x),
                _ => cell,
            });
        }
        // The first column is the row's identity if it looks like one; failing
        // that, the position — which at least holds under a stable ORDER BY.
        let key = cells
            .first()
            .map(|c| c.text.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| format!("#{index}"));
        rows.push(GridRow { key, cells });
        index += 1;
    }

    let mut table = Table::new(columns, rows);
    for (i, is_num) in numeric.iter().enumerate() {
        if *is_num {
            if let Some(c) = table.columns.get_mut(i) {
                c.align = Align::Right;
            }
        }
    }
    Ok(table)
}

/// Render one SQLite value as cell text.
fn text(v: ValueRef<'_>) -> String {
    match v {
        // NULL is blank, not the word "NULL" — a table full of it is unreadable,
        // and an empty string is what every other driver shows for absent.
        ValueRef::Null => String::new(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) => f.to_string(),
        ValueRef::Text(b) => String::from_utf8_lossy(b).into_owned(),
        // A blob's bytes are not printable; its size is the useful fact.
        ValueRef::Blob(b) => format!("<{} bytes>", b.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::source::{State, Supervisor};
    use std::time::Duration;

    /// A database on disk with one table, for the driver to actually open.
    fn db(dir: &std::path::Path, setup: &str) -> String {
        let path = dir.join("t.db");
        let conn = rusqlite::Connection::open(&path).expect("create");
        conn.execute_batch(setup).expect("setup");
        path.to_string_lossy().into_owned()
    }

    async fn drain_until(
        sup: &mut Supervisor,
        name: &str,
        f: impl Fn(&crate::console::source::Service) -> bool,
    ) {
        for _ in 0..300 {
            sup.drain();
            if sup.get(name).is_some_and(&f) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "never held; state {:?}",
            sup.get(name).map(|s| s.state().clone())
        );
    }

    #[tokio::test]
    async fn a_query_becomes_a_table() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = db(
            dir.path(),
            "CREATE TABLE fills (id TEXT, qty INTEGER, px REAL);
             INSERT INTO fills VALUES ('f1', 3, 61234.5), ('f2', 1, 61240.0);",
        );
        let mut cfg = Config::new("fills", "sqlite");
        cfg.dsn = path;
        cfg.query = "SELECT id, qty, px FROM fills ORDER BY id".into();
        cfg.every = Duration::from_millis(50);

        let mut sup = Supervisor::new();
        sup.start(cfg);
        drain_until(&mut sup, "fills", |s| s.rows().len() == 2).await;

        let svc = sup.get("fills").expect("svc");
        assert_eq!(*svc.state(), State::Running);
        assert_eq!(
            svc.columns()
                .iter()
                .map(|c| c.title.as_str())
                .collect::<Vec<_>>(),
            ["id", "qty", "px"]
        );
        assert_eq!(svc.rows()[0].key, "f1");
        // SQLite is dynamically typed and Rust renders a whole f64 without a
        // fractional part, so a REAL column can show "61234.5" and "61240".
        assert_eq!(svc.rows()[1].cells[2].text, "61240");
        assert_eq!(svc.rows()[0].cells[2].text, "61234.5");
        // Numeric columns right-align; the text one does not.
        assert_eq!(svc.columns()[0].align, Align::Left);
        assert_eq!(svc.columns()[1].align, Align::Right);
        assert_eq!(svc.columns()[2].align, Align::Right);
    }

    #[test]
    fn the_connection_is_read_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = db(
            dir.path(),
            "CREATE TABLE t (a INTEGER); INSERT INTO t VALUES (1);",
        );
        // A console is a viewer. This must fail at the CONNECTION, so no query
        // an operator can type into a widget config can destroy data.
        let err = query(&path, "DELETE FROM t").expect_err("refused");
        assert!(
            err.to_string().contains("readonly") || err.to_string().contains("read-only"),
            "a write was not refused by the connection: {err}"
        );
        // ...and the row is still there.
        let t = query(&path, "SELECT COUNT(*) AS n FROM t").expect("read");
        assert_eq!(t.rows[0].cells[0].text, "1");
    }

    #[test]
    fn null_is_blank_and_a_blob_shows_its_size() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = db(
            dir.path(),
            "CREATE TABLE t (a TEXT, b BLOB); INSERT INTO t VALUES (NULL, x'00ff10');",
        );
        let t = query(&path, "SELECT a, b FROM t").expect("read");
        assert_eq!(t.rows[0].cells[0].text, "", "NULL is blank, not the word");
        assert_eq!(t.rows[0].cells[1].text, "<3 bytes>");
        // The row had no usable identity, so it fell back to its position.
        assert_eq!(t.rows[0].key, "#0");
    }

    /// A first column that repeats does not hand two rows one identity.
    ///
    /// `SELECT symbol, ...` over a book or a trade log repeats by nature. The
    /// grid keys the cursor, the visual anchor and alert dedup on the row key,
    /// so two rows called `BTC-USD` meant: an alert on the second never fired
    /// (the first had already armed that `rule|row`), and the cursor jumped to
    /// the first on every poll.
    #[test]
    fn a_repeated_first_column_still_gives_each_row_its_own_identity() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = db(
            dir.path(),
            "CREATE TABLE trades (symbol TEXT, px REAL);
             INSERT INTO trades VALUES ('BTC-USD', 1.0), ('BTC-USD', 2.0);",
        );
        let t = query(&path, "SELECT symbol, px FROM trades").expect("read");
        assert!(!t.has_duplicate_keys(), "keys: {:?}", keys(&t));
        assert_eq!(keys(&t), ["BTC-USD", "BTC-USD#1"]);
    }

    fn keys(t: &crate::console::table::Table) -> Vec<String> {
        t.rows.iter().map(|r| r.key.clone()).collect()
    }

    #[test]
    fn a_null_does_not_make_a_numeric_column_left_aligned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = db(
            dir.path(),
            "CREATE TABLE t (n INTEGER); INSERT INTO t VALUES (1), (NULL), (3);",
        );
        let t = query(&path, "SELECT n FROM t").expect("read");
        assert_eq!(t.columns[0].align, Align::Right);
    }

    #[test]
    fn an_empty_result_still_has_its_header() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = db(dir.path(), "CREATE TABLE t (a TEXT, b INTEGER);");
        let t = query(&path, "SELECT a, b FROM t").expect("read");
        assert!(t.is_empty());
        assert_eq!(t.columns.len(), 2, "a headerless box reads as broken");
    }

    #[tokio::test]
    async fn a_typo_in_the_sql_says_so_instead_of_retrying_for_two_minutes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = db(dir.path(), "CREATE TABLE t (a TEXT);");
        let mut cfg = Config::new("typo", "sqlite");
        cfg.dsn = path;
        cfg.query = "SELCT * FROM t".into();
        let mut sup = Supervisor::new();
        sup.start(cfg);
        drain_until(&mut sup, "typo", |s| {
            matches!(s.state(), State::Failed { .. })
        })
        .await;
    }

    #[tokio::test]
    async fn a_missing_file_is_a_config_error_not_an_endless_retry() {
        let mut cfg = Config::new("gone", "sqlite");
        cfg.dsn = "/nonexistent/quant/nope.db".into();
        cfg.query = "SELECT 1".into();
        let mut sup = Supervisor::new();
        sup.start(cfg);
        drain_until(&mut sup, "gone", |s| {
            matches!(s.state(), State::Failed { .. })
        })
        .await;
        assert!(sup
            .get("gone")
            .expect("svc")
            .state()
            .error()
            .is_some_and(|e| e.contains("nope.db")));
    }

    #[test]
    fn a_runaway_result_set_is_capped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = db(
            dir.path(),
            "CREATE TABLE t (n INTEGER);
             WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM c WHERE n < 20000)
             INSERT INTO t SELECT n FROM c;",
        );
        let t = query(&path, "SELECT n FROM t").expect("read");
        assert_eq!(
            t.len(),
            MAX_ROWS,
            "a SELECT * over a year of bars must not pull millions of rows in \
             to render a screenful"
        );
    }
}
