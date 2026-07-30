//! **The widget store** — which widgets are configured, and which are enabled.
//!
//! A SQLite file in the config directory. The `config` widget writes it; the
//! `add widget` picker reads it and offers what it finds to place in a pane.
//!
//! This is what replaces the compiled-in list in [`super::kind`]. A kind there
//! is a constant, so the set of placeable widgets is fixed at build time and an
//! operator can neither add one nor turn one off. Here a widget is a ROW: named,
//! configured, and enabled or not.
//!
//! **Why SQLite and not another TOML file.** Every other config the console has
//! is hand-edited, which is why they are TOML — a file a human writes needs
//! comments. This one is written by a UI and read by a picker, has a natural
//! primary key, and wants "the enabled ones, in order" as a query rather than a
//! parse-then-filter of the whole file. It is also the only console config that
//! grows without bound: one row per widget an operator configures.
//!
//! One connection, opened where it is needed. The store is small and local, and
//! every call here is a single statement — a pool would be machinery for a
//! problem this does not have.

use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// A configured widget: what the picker offers and what a pane loads.
#[derive(Debug, Clone, PartialEq)]
pub struct Widget {
    /// What the operator called it, and what the layout file stores. UNIQUE —
    /// a layout naming a widget has to resolve to exactly one row.
    pub name: String,
    /// Which implementation draws it — `grid`, `chart`, `config`. The `kind`
    /// vocabulary [`super::kind`] already owns; a row names one rather than
    /// inventing a second list.
    pub kind: String,
    /// One line for the picker, written for someone scanning a list.
    pub about: String,
    /// Whether the picker offers it. Disabled rows are KEPT — an operator
    /// turning a widget off has not asked to lose how it was configured, and a
    /// delete that masquerades as a toggle is how work goes missing.
    pub enabled: bool,
    /// The widget's own settings, in the shape that widget persists.
    pub config: Value,
}

/// The store's path under a config directory.
pub fn path(config_dir: &Path) -> PathBuf {
    config_dir.join("console").join("widgets.db")
}

/// The widget store, open.
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open (creating if absent) the store under `config_dir`.
    pub fn open(config_dir: &Path) -> rusqlite::Result<Store> {
        let p = path(config_dir);
        if let Some(dir) = p.parent() {
            // The console's own directory, which may not exist on first run —
            // the same directory `config::all` seeds its files into.
            let _ = std::fs::create_dir_all(dir);
        }
        let store = Store::from_conn(Connection::open(p)?)?;
        store.seed()?;
        Ok(store)
    }

    /// Put the built-in kinds in an EMPTY store, so a fresh console has
    /// something to place.
    ///
    /// Only when empty. Reseeding on every open would resurrect widgets an
    /// operator deleted — the one thing a store must never do, and the reason
    /// this is not simply an upsert of the built-ins.
    ///
    /// It is also the migration path off [`super::kind`]: once the picker reads
    /// the store, an operator's first run is populated with exactly what the
    /// compiled-in list used to offer, so nothing disappears the day the seam
    /// moves.
    fn seed(&self) -> rusqlite::Result<()> {
        // Seeding is a ONE-TIME EVENT, recorded as one.
        //
        // It used to be inferred from the data — "the table is empty, so this
        // must be a fresh install". Those are not the same statement, and the
        // gap between them is reachable: an operator who removes every widget
        // has an empty table, and the next open resurrected all four built-ins.
        // The doc above promises exactly that will not happen, and the test
        // that was meant to prove it removed ONE row while three remained, so
        // it never reached the case the promise is about.
        //
        // `user_version` is SQLite's own slot for this, costs no table, and is
        // where a schema migration would key off later.
        let seeded: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if seeded > 0 {
            return Ok(());
        }
        self.conn.pragma_update(None, "user_version", 1)?;
        for k in super::kind::catalog() {
            self.save(&Widget {
                name: k.name.to_string(),
                // Seeded rows are the kind itself — one row per implementation,
                // named after it. An operator renaming or copying one is how a
                // name and a kind come to differ.
                kind: k.name.to_string(),
                about: k.about.to_string(),
                enabled: true,
                config: Value::Null,
            })?;
        }
        Ok(())
    }

    /// An in-memory store — what the tests use, and a console with nowhere to
    /// write falls back to rather than failing to start.
    ///
    /// NOT seeded: a test that starts with four built-ins in the way has to
    /// filter them out of every assertion, and a fallback store exists because
    /// something is already wrong, not to offer a menu.
    pub fn in_memory() -> rusqlite::Result<Store> {
        Store::from_conn(Connection::open_in_memory()?)
    }

    fn from_conn(conn: Connection) -> rusqlite::Result<Store> {
        // `IF NOT EXISTS` rather than a migration table: there is one version of
        // this schema so far, and inventing a migration framework before the
        // first migration is machinery with nothing to do. The moment column 2
        // changes shape, this grows a `user_version` check.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS widget (
                 name    TEXT PRIMARY KEY,
                 kind    TEXT NOT NULL,
                 about   TEXT NOT NULL DEFAULT '',
                 enabled INTEGER NOT NULL DEFAULT 1,
                 config  TEXT NOT NULL DEFAULT '{}'
             );
             -- A NODE's stored answers to its own declared params.
             --
             -- Separate from `widget` because they are different things: a
             -- widget is something the console DRAWS, a node is a process it
             -- RUNS, and the same name can legitimately be both. Sharing one
             -- table would have made `kind` mean two vocabularies at once.
             --
             -- The registry file keeps the identity — what to run, and whether
             -- it is wanted — because that is what an operator edits, copies
             -- between machines and version-controls. What lives here is the
             -- ANSWERS: values typed against a manifest the console only learns
             -- at runtime, which is exactly the thing a hand-edited TOML cannot
             -- validate and a database can hold per install.
             CREATE TABLE IF NOT EXISTS node (
                 name   TEXT PRIMARY KEY,
                 config TEXT NOT NULL DEFAULT '{}'
             );",
        )?;
        Ok(Store { conn })
    }

    /// Every configured widget, enabled or not — what the CONFIG widget lists.
    pub fn all(&self) -> rusqlite::Result<Vec<Widget>> {
        self.query("SELECT name, kind, about, enabled, config FROM widget ORDER BY name")
    }

    /// The widgets the picker offers — configured AND enabled.
    ///
    /// The query, rather than `all().filter(…)`: "what can I place" is the
    /// question the picker asks, and answering it in one place means a disabled
    /// widget cannot reach a pane through some other caller that forgot to
    /// filter.
    /// `<> 0`, not `= 1`, because that is what the row decoder below means by
    /// enabled. The two used to disagree: a row holding any other non-zero
    /// value — hand-edited in a file the operator can open, or written by a
    /// build spelling true differently — was decoded as enabled, drawn as ON by
    /// the config widget, and silently never offered by the picker. One
    /// question answered in one place is the point of this being a query at all.
    pub fn enabled(&self) -> rusqlite::Result<Vec<Widget>> {
        self.query(
            "SELECT name, kind, about, enabled, config
               FROM widget WHERE enabled <> 0 ORDER BY name",
        )
    }

    fn query(&self, sql: &str) -> rusqlite::Result<Vec<Widget>> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map([], |r| {
            let config: String = r.get(4)?;
            Ok(Widget {
                name: r.get(0)?,
                kind: r.get(1)?,
                about: r.get(2)?,
                enabled: r.get::<_, i64>(3)? != 0,
                // A row whose config will not parse is kept and read as empty
                // rather than failing the whole listing: one bad row must not
                // make every widget unplaceable.
                config: serde_json::from_str(&config).unwrap_or(Value::Null),
            })
        })?;
        rows.collect()
    }

    /// One widget by name.
    pub fn get(&self, name: &str) -> rusqlite::Result<Option<Widget>> {
        let mut stmt = self
            .conn
            .prepare("SELECT name, kind, about, enabled, config FROM widget WHERE name = ?1")?;
        stmt.query_row([name], |r| {
            let config: String = r.get(4)?;
            Ok(Widget {
                name: r.get(0)?,
                kind: r.get(1)?,
                about: r.get(2)?,
                enabled: r.get::<_, i64>(3)? != 0,
                config: serde_json::from_str(&config).unwrap_or(Value::Null),
            })
        })
        .optional()
    }

    /// Write a widget, replacing any row of the same name.
    pub fn save(&self, w: &Widget) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO widget (name, kind, about, enabled, config)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(name) DO UPDATE SET
                 kind = excluded.kind,
                 about = excluded.about,
                 enabled = excluded.enabled,
                 config = excluded.config",
            rusqlite::params![
                w.name,
                w.kind,
                w.about,
                i64::from(w.enabled),
                w.config.to_string()
            ],
        )?;
        Ok(())
    }

    /// Switch one on or off, keeping how it was configured.
    pub fn set_enabled(&self, name: &str, on: bool) -> rusqlite::Result<bool> {
        let n = self.conn.execute(
            "UPDATE widget SET enabled = ?2 WHERE name = ?1",
            rusqlite::params![name, i64::from(on)],
        )?;
        Ok(n > 0)
    }

    /// A node's stored config, or `None` if it has never been configured.
    ///
    /// `None` and `Some({})` are deliberately different: never-configured means
    /// every declared default applies, and an empty object is an operator who
    /// cleared it. The manager sends the same line either way, so the node
    /// cannot tell — but the config UI can, and "unset" and "set to nothing"
    /// are not the same thing to show someone.
    pub fn node_config(&self, name: &str) -> rusqlite::Result<Option<Value>> {
        let mut q = self
            .conn
            .prepare("SELECT config FROM node WHERE name = ?1")?;
        let mut rows = q.query([name])?;
        match rows.next()? {
            Some(r) => {
                let text: String = r.get(0)?;
                // A row that will not parse is treated as unset rather than
                // failing the read: the console must still start, and the
                // alternative is a database one bad write makes unopenable.
                Ok(Some(
                    serde_json::from_str(&text)
                        .unwrap_or_else(|_| Value::Object(Default::default())),
                ))
            }
            None => Ok(None),
        }
    }

    /// Write a node's config, replacing whatever was there.
    pub fn save_node_config(&self, name: &str, config: &Value) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO node (name, config) VALUES (?1, ?2)
             ON CONFLICT(name) DO UPDATE SET config = excluded.config",
            rusqlite::params![name, config.to_string()],
        )?;
        Ok(())
    }

    /// Every node that has stored config, by name.
    pub fn nodes(&self) -> rusqlite::Result<Vec<String>> {
        let mut q = self.conn.prepare("SELECT name FROM node ORDER BY name")?;
        let rows = q.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect()
    }

    /// Forget a widget entirely.
    pub fn remove(&self, name: &str) -> rusqlite::Result<bool> {
        let n = self
            .conn
            .execute("DELETE FROM widget WHERE name = ?1", [name])?;
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(name: &str, enabled: bool) -> Widget {
        Widget {
            name: name.to_string(),
            kind: "grid".to_string(),
            about: "a table".to_string(),
            enabled,
            config: serde_json::json!({ "source": "positions" }),
        }
    }

    /// A widget round-trips: what was saved is what comes back, config included.
    #[test]
    fn a_saved_widget_reads_back_whole() {
        let s = Store::in_memory().expect("a store");
        s.save(&w("positions", true)).expect("saved");
        assert_eq!(
            s.get("positions").expect("read"),
            Some(w("positions", true))
        );
    }

    /// **The picker sees only what is enabled**, and a disabled widget is KEPT.
    ///
    /// The two halves are one property: turning a widget off must not be a
    /// delete, or an operator loses its configuration to a keystroke they
    /// thought was reversible.
    #[test]
    fn disabling_hides_a_widget_from_the_picker_without_losing_it() {
        let s = Store::in_memory().expect("a store");
        s.save(&w("positions", true)).expect("saved");
        s.save(&w("orders", true)).expect("saved");

        assert_eq!(s.enabled().expect("list").len(), 2, "both on offer");

        assert!(s.set_enabled("orders", false).expect("toggled"));
        let offered: Vec<String> = s
            .enabled()
            .expect("list")
            .into_iter()
            .map(|x| x.name)
            .collect();
        assert_eq!(
            offered,
            vec!["positions".to_string()],
            "only the enabled one"
        );

        // Still configured, and its settings survived.
        let kept = s.get("orders").expect("read").expect("still there");
        assert!(!kept.enabled, "off");
        assert_eq!(kept.config["source"], "positions", "and unchanged");
        assert_eq!(
            s.all().expect("list").len(),
            2,
            "the CONFIG widget sees both"
        );
    }

    /// Saving the same name twice edits it rather than duplicating it — the
    /// layout stores widgets BY NAME, so two rows sharing one would make a
    /// layout ambiguous about which it meant.
    #[test]
    fn saving_the_same_name_edits_rather_than_duplicates() {
        let s = Store::in_memory().expect("a store");
        s.save(&w("positions", true)).expect("saved");
        let mut edited = w("positions", true);
        edited.about = "the book".to_string();
        s.save(&edited).expect("saved again");

        let all = s.all().expect("list");
        assert_eq!(all.len(), 1, "one row, not two");
        assert_eq!(all[0].about, "the book", "and it is the newer one");
    }

    /// A row whose config is not JSON is still listed. One unreadable widget
    /// must not make every OTHER widget unplaceable.
    #[test]
    fn an_unreadable_config_does_not_break_the_listing() {
        let s = Store::in_memory().expect("a store");
        s.save(&w("positions", true)).expect("saved");
        s.conn
            .execute(
                "INSERT INTO widget (name, kind, config) VALUES ('broken', 'grid', 'not json')",
                [],
            )
            .expect("inserted");

        let all = s.all().expect("the listing survives");
        assert_eq!(all.len(), 2, "both rows come back");
        let broken = all.iter().find(|x| x.name == "broken").expect("present");
        assert_eq!(broken.config, Value::Null, "read as empty, not fatal");
    }

    /// **`all()` and `enabled()` mean the same thing by "enabled".**
    ///
    /// The listing decoded the column as `!= 0`; the picker's query asked for
    /// `= 1`. So a row holding any other non-zero value was drawn as ON by the
    /// config widget and silently never offered by the picker — a widget the
    /// operator can see is enabled and cannot place, with nothing anywhere
    /// saying why. The db is a file an operator can open, and this module's own
    /// tests insert rows directly, so the value is not hypothetical.
    #[test]
    fn any_truthy_enabled_value_means_enabled_to_both_readers() {
        let s = Store::in_memory().expect("a store");
        s.conn
            .execute(
                "INSERT INTO widget (name, kind, about, enabled, config)
                 VALUES ('odd', 'grid', '', 2, '{}')",
                [],
            )
            .expect("inserted");

        let listed = s.all().expect("listed");
        assert_eq!(listed.len(), 1);
        assert!(listed[0].enabled, "the listing reads it as enabled");
        assert_eq!(
            s.enabled().expect("offered").len(),
            1,
            "and the picker offers what the listing calls enabled"
        );
    }

    /// The store is created on first open, in the console's own directory.
    #[test]
    fn opening_creates_the_file_under_the_config_dir() {
        let dir = std::env::temp_dir().join(format!("quantui-store-{}", uuid::Uuid::new_v4()));
        let s = Store::open(&dir).expect("opened");
        assert!(path(&dir).exists(), "the db file is there");

        // SEEDED on first run, so a fresh console has something to place.
        let seeded = s.all().expect("list");
        assert_eq!(
            seeded.len(),
            super::super::kind::catalog().len(),
            "the built-in kinds are there: {seeded:?}"
        );

        // A second open does NOT reseed — it reads what the first wrote, and a
        // widget removed stays removed. Removing EVERY row is the case that
        // matters: an empty table is what a fresh install also looks like, so
        // inferring "seed me" from the row count resurrected all four built-ins
        // for an operator who had deliberately cleared them out.
        for row in s.all().expect("list") {
            assert!(s.remove(&row.name).expect("removed"));
        }
        assert!(s.all().expect("list").is_empty(), "cleared out");
        drop(s);

        // Reopen with the table EMPTY and nothing else saved. That is the whole
        // case: an emptied store and a fresh install look identical in the data,
        // so seeding must key off "have I seeded" rather than "is this empty".
        //
        // Saving a row before reopening — which this test used to do — puts a
        // row back and stops the store ever being empty at open, so it passed
        // against the broken version. A regression test that passes against the
        // defect is a comment with a runner.
        let again = Store::open(&dir).expect("reopened");
        assert!(
            again.all().expect("list").is_empty(),
            "an emptied store stays emptied — nothing was resurrected: {:?}",
            again.all().expect("list")
        );

        // And it still WORKS after that — an emptied store is usable, not inert.
        again.save(&w("positions", true)).expect("saved");
        assert_eq!(again.all().expect("list").len(), 1, "still writable");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
