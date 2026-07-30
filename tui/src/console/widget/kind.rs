//! The pane kinds the console can place — **defined in a config file**.
//!
//! ONE list. The `alt-d` picker offers these, the finder searches them,
//! `:events` and `:perf` name them, and the default layout is built from them.
//! Before this existed the picker built its list one way, the commands named
//! kinds as string literals a second way, and the default layout a third — so a
//! kind could be placeable but unreachable by name, or named by a command and
//! absent from the picker, and nothing failed to say so.
//!
//! # The catalogue is DATA; the renderers are CODE
//!
//! `<config>/console/widgets.toml` says which widgets this console offers, what
//! each is called and what it says in the picker. An operator can rename one,
//! describe it in their own words, hide one they never place, reorder the
//! picker, or define two entries backed by the same renderer — `trades` and
//! `orders`, both drawn by `table`, each pane remembering its own topic and
//! columns.
//!
//! What a file cannot do is invent a new way of DRAWING, because only code
//! draws. [`Impl`] is the closed vocabulary of renderers, and an entry naming
//! one this build does not have is reported and skipped rather than silently
//! dropped. That split is the design: the catalogue is the operator's, the
//! renderers are the build's.
//!
//! It replaced a `const KINDS` compiled into the binary, and before that a
//! SQLite table that was written, never read, and asked an operator to keep
//! console configuration somewhere they could not open in an editor, diff, or
//! put in version control. Every other console config is a hand-edited TOML
//! file; this one had no reason to be different, and being a file is what lets
//! it carry the comment explaining each entry.
//!
//! Until nodes declare their own widgets (`docs/planning/console-plugins.md`) a
//! pane of most kinds draws a placeholder — the data layer that fed panes their
//! rows was deleted, so `render_leaf` draws the frame and says so. That is
//! deliberate: the window manager (splits, floats, workspaces, focus) never
//! depended on the data layer and must stay exercisable without it.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// **Which built-in draws a widget.** Closed, because only code draws.
///
/// A `kind` in the config file resolves to one of these. An entry naming
/// something else is not a widget this build can place, and saying so beats
/// drawing an empty pane: an operator who typed `kind = "tabel"` gets a line
/// telling them, not a pane that never fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Impl {
    /// A grid of rows from a bus topic. The only one that takes a feed.
    Table,
    /// The health of every component, computed from what the console knows.
    Health,
    /// Frame timings and redraw counters.
    Perf,
    /// A blank pane, to split or fill later.
    Empty,
}

impl Impl {
    /// Every renderer, for the round-trip test and for the seeded file's
    /// comment. A list rather than a derive so adding one is one line here and
    /// a compile error in [`Impl::as_str`] and [`Impl::parse`].
    pub const ALL: [Impl; 4] = [Impl::Table, Impl::Health, Impl::Perf, Impl::Empty];

    /// The name a config file writes, and a layout file stores.
    pub fn as_str(self) -> &'static str {
        match self {
            Impl::Table => "table",
            Impl::Health => "health",
            Impl::Perf => "perf",
            Impl::Empty => "empty",
        }
    }

    /// Parse the `kind` field, or `None` if this build has no such renderer.
    pub fn parse(s: &str) -> Option<Impl> {
        Impl::ALL.into_iter().find(|i| i.as_str() == s)
    }

    /// **Does this renderer draw rows from a bus topic?**
    ///
    /// `Table` alone. `Health` and `Perf` compute their own rows from what the
    /// console already knows, and a pane of either that drew market data
    /// because a feed happened to be the only one running would be showing the
    /// operator something they did not ask for under a label saying otherwise.
    ///
    /// A property of the RENDERER, not of the catalogue entry, so it cannot be
    /// got wrong in a config file. When nodes declare their own widgets this is
    /// what the manifest states.
    pub fn takes_a_feed(self) -> bool {
        matches!(self, Impl::Table)
    }
}

/// A placeable pane kind: what it is called, what draws it, and what it is for.
///
/// The description is what the finder searches and what the picker shows beside
/// the name, so it is written for an operator scanning a list, not as API prose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kind {
    /// The name a layout file stores and `:` commands accept.
    pub name: String,
    /// Which built-in draws it.
    pub imp: Impl,
    /// One line, lowercase, no trailing period — it is drawn inline.
    pub about: String,
}

/// One entry as the file spells it.
#[derive(Debug, serde::Deserialize)]
struct Entry {
    name: String,
    /// Which renderer draws it. Defaults to `name`, so the common case — an
    /// entry called what it is — says it once.
    kind: Option<String>,
    about: String,
    /// Offered by the picker. `false` KEEPS the entry: an operator hiding a
    /// widget has not asked to lose how they described it, and a delete
    /// masquerading as a toggle is how work goes missing.
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Default, serde::Deserialize)]
struct FileShape {
    #[serde(default)]
    widget: Vec<Entry>,
}

/// Where the catalogue lives.
pub fn path(config_dir: &Path) -> PathBuf {
    config_dir.join("console").join("widgets.toml")
}

/// The built-in catalogue — what the file is SEEDED with, and what is used when
/// there is no file or it cannot be read.
///
/// Ordered by how often an operator reaches for one, not alphabetically: the
/// picker opens with the cursor on the first entry, so the first entry should be
/// the one most often wanted.
///
/// A fallback rather than a merge. An operator who has trimmed the file has
/// said what they want, and quietly adding the built-ins back would make it
/// impossible to trim. What the fallback protects against is a file that does
/// not parse — see [`load`].
const BUILT_IN: &[(&str, Impl, &str)] = &[
    ("table", Impl::Table, "a grid of rows from a subscription"),
    ("health", Impl::Health, "the health of every component"),
    ("perf", Impl::Perf, "frame timings and redraw counters"),
    ("empty", Impl::Empty, "a blank pane, to split or fill later"),
];

fn built_in() -> Vec<Kind> {
    BUILT_IN
        .iter()
        .map(|(name, imp, about)| Kind {
            name: (*name).to_string(),
            imp: *imp,
            about: (*about).to_string(),
        })
        .collect()
}

/// The defaults, as a file — see [`super::super::config`], which writes it on
/// first run.
///
/// NOT a template. Every other seeded file ships commented out, because an
/// active line pins a value the operator never chose and a later change to the
/// built-in default would never reach them. This file is the opposite case:
/// commented out it would offer NOTHING to place, and a console where `alt-d`
/// opens an empty picker is not a console. What it pins is the list that was
/// already compiled in, so seeding changes nothing about what the console does
/// — the invariant every seeded file holds.
///
/// Generated from [`BUILT_IN`] rather than typed out beside it, so the seed and
/// the fallback cannot drift.
pub fn default_file() -> String {
    let renderers: Vec<&str> = Impl::ALL.iter().map(|i| i.as_str()).collect();
    let mut s = format!(
        "# The widgets this console can place — the `alt-d` picker's list.
#
#   name     what a layout file stores and what `:` commands accept
#   kind     which built-in draws it; defaults to `name`
#   about    one line, lowercase, no trailing period — drawn beside the name
#   enabled  false hides one from the picker WITHOUT losing this entry
#
# The order here is the order the picker lists them, and it opens on the first,
# so put what you reach for most at the top.
#
# `kind` is a closed set — the console can only draw what it was built with:
#   {}
#
# Two entries may share a `kind`. Name one `trades` and one `orders`, both drawn
# by `table`, and each pane remembers its own topic, columns and filters.
#
# A pane's own settings are NOT here — they live in the layout file, and a
# node's params live in <config>/console/nodes/<name>.toml.
",
        renderers.join(" · ")
    );
    for (name, imp, about) in BUILT_IN {
        s.push_str(&format!(
            "\n[[widget]]\nname  = \"{name}\"\nkind  = \"{}\"\nabout = \"{about}\"\n",
            imp.as_str()
        ));
    }
    s
}

/// Read the catalogue, reporting anything it had to skip.
///
/// **Every failure keeps the console placeable.** A file that will not parse
/// falls back to the built-ins, because the alternative — a picker with nothing
/// in it — takes splits, floats and workspaces down with it, none of which ever
/// depended on this file. An entry naming a `kind` this build does not have is
/// skipped and REPORTED, so a typo is a line on the status bar rather than a
/// widget that silently stopped existing.
pub fn load(config_dir: &Path) -> (Vec<Kind>, Vec<String>) {
    let Some((path, text)) = super::super::config::read(config_dir, "widgets") else {
        return (built_in(), Vec::new());
    };
    let shape: FileShape = match text.parse() {
        Ok(s) => s,
        Err(e) => {
            return (
                built_in(),
                vec![format!(
                    "{}: {e} — using the built-in widgets",
                    path.display()
                )],
            );
        }
    };
    let mut out: Vec<Kind> = Vec::new();
    let mut said = Vec::new();
    for e in shape.widget {
        if !e.enabled {
            continue;
        }
        let spelled = e.kind.as_deref().unwrap_or(&e.name);
        let Some(imp) = Impl::parse(spelled) else {
            said.push(format!(
                "{}: widget `{}` wants kind `{spelled}`, which this build cannot draw",
                path.display(),
                e.name
            ));
            continue;
        };
        if e.name.contains(':') {
            // `:` separates a kind from its parameter in a layout file, so a
            // name holding one would resolve to a base that is not this entry.
            said.push(format!(
                "{}: widget `{}` cannot contain `:`",
                path.display(),
                e.name
            ));
            continue;
        }
        if out.iter().any(|k| k.name == e.name) {
            said.push(format!(
                "{}: widget `{}` is listed twice — the first wins",
                path.display(),
                e.name
            ));
            continue;
        }
        out.push(Kind {
            name: e.name,
            imp,
            about: e.about,
        });
    }
    if out.is_empty() {
        said.push(format!(
            "{}: no widget could be placed — using the built-in list",
            path.display()
        ));
        return (built_in(), said);
    }
    (out, said)
}

static CATALOG: OnceLock<Vec<Kind>> = OnceLock::new();

/// The catalogue, as the picker, the finder and the renderer read it.
///
/// Read ONCE and cached: `is_known` and `about` are asked per pane per frame,
/// and a file read there would put the disk in the draw path. The console reads
/// its other config at startup for the same reason, and an operator who edits
/// this file restarts — which is also the only way to be sure a pane whose kind
/// vanished is handled the way [`is_known`] promises.
pub fn catalog() -> &'static [Kind] {
    CATALOG.get_or_init(|| load(&crate::client::paths::config_dir()).0)
}

/// Look a kind up by the name a layout file stored.
///
/// A parameterised kind (`table:trades`) resolves by its BASE, because that is
/// the form a layout file keeps.
fn find(name: &str) -> Option<&'static Kind> {
    let base = name.split_once(':').map_or(name, |(b, _)| b);
    catalog().iter().find(|k| k.name == base)
}

/// Is `name` a kind this console can place?
///
/// A layout file can name a kind that no longer exists — it was written by an
/// older build, by one whose `widgets.toml` defined it, or before the operator
/// removed that entry. That is not an error and must not drop the pane: an
/// unknown kind still occupies its place in the tree and draws as missing,
/// because silently deleting a pane rearranges a layout the operator arranged
/// on purpose.
pub fn is_known(name: &str) -> bool {
    find(name).is_some()
}

/// What a kind is for, or `None` if this build does not know it.
pub fn about(name: &str) -> Option<&'static str> {
    find(name).map(|k| k.about.as_str())
}

/// Which renderer draws this kind, or `None` if it is not in the catalogue.
pub fn implementation(name: &str) -> Option<Impl> {
    find(name).map(|k| k.imp)
}

/// Does a pane of this kind draw rows from a bus topic?
///
/// Resolved through the catalogue to the RENDERER — so a widget an operator
/// named `trades` and backed with `table` takes a feed, and one they named
/// `table` and backed with `empty` does not. The property belongs to the
/// renderer; the file only says which renderer.
pub fn takes_a_feed(name: &str) -> bool {
    implementation(name).is_some_and(Impl::takes_a_feed)
}

/// What a pane of `kind` draws while there is no data layer to feed it.
///
/// The data layer was deleted and its replacement — the event bus and the
/// plugin nodes that fill it — is not built yet, so every pane draws its frame
/// and this line. It is defined HERE, once, because both `render_leaf` and the
/// tests that assert on a drawn frame need the exact same string; when they
/// each held their own copy, changing the wording broke tests in two modules
/// that had no obvious connection to the change.
///
/// **This goes away with the placeholder.** When a pane can draw real rows,
/// delete this function and follow the compiler to every assertion that needs
/// to move back onto real content.
pub fn no_data_layer(kind: &str) -> String {
    format!("{kind} — no data layer")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read a catalogue out of a throwaway config dir. Not through
    /// [`catalog`], which is cached process-wide and would make one test's
    /// file answer for every other's.
    fn read(toml: &str) -> (Vec<Kind>, Vec<String>) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let console = dir.path().join("console");
        std::fs::create_dir_all(&console).expect("mkdir");
        std::fs::write(console.join("widgets.toml"), toml).expect("write");
        load(dir.path())
    }

    /// The catalogue is the picker's whole list, so an empty one is a console
    /// where no pane can be placed at all — and that takes splits, floats and
    /// workspaces down with it, none of which ever depended on the data layer.
    #[test]
    fn the_catalogue_is_never_empty() {
        assert!(!catalog().is_empty(), "nothing could be placed");
        assert!(!built_in().is_empty(), "the fallback is empty");
    }

    /// Every BUILT-IN entry is well formed, checked as a CLASS rather than one
    /// test per kind — so a kind added later cannot arrive half-filled.
    #[test]
    fn every_built_in_kind_is_named_described_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for k in built_in() {
            assert!(!k.name.is_empty(), "a kind with no name");
            assert!(!k.about.is_empty(), "{} has no description", k.name);
            assert!(
                !k.about.ends_with('.'),
                "{}: descriptions are drawn inline, no trailing period",
                k.name
            );
            assert!(
                !k.name.contains(':'),
                "{}: `:` separates a kind from its parameter, so a name cannot hold one",
                k.name
            );
            assert!(seen.insert(k.name.clone()), "{} is listed twice", k.name);
        }
    }

    /// **The seeded file is exactly the built-in list.**
    ///
    /// Seeding must never change what the console does — the invariant every
    /// file in `config::all` holds. A template offering a different set from
    /// the compiled-in fallback would make an operator's first run differ from
    /// a run where the file was deleted, with no way to tell which was meant.
    #[test]
    fn the_seeded_file_offers_exactly_the_built_in_list() {
        let (from_file, said) = read(&default_file());
        assert!(said.is_empty(), "the seeded file complained: {said:?}");
        assert_eq!(from_file, built_in(), "the seed and the fallback disagree");
    }

    /// A file the console cannot read leaves it placeable, and says so.
    #[test]
    fn an_unreadable_file_falls_back_and_reports() {
        let (kinds, said) = read("this is not toml [[[");
        assert_eq!(kinds, built_in(), "the built-ins carried it");
        assert!(
            said.iter().any(|s| s.contains("built-in")),
            "silently fell back: {said:?}"
        );
    }

    /// An entry naming a renderer this build does not have is SKIPPED and
    /// reported — not silently dropped, and not fatal to the entries around it.
    #[test]
    fn a_kind_this_build_cannot_draw_is_reported_and_skipped() {
        let (kinds, said) = read(
            "[[widget]]\nname = \"good\"\nkind = \"table\"\nabout = \"fine\"\n\
             [[widget]]\nname = \"bad\"\nkind = \"hologram\"\nabout = \"nope\"\n",
        );
        assert_eq!(kinds.len(), 1, "the good one survived: {kinds:?}");
        assert_eq!(kinds[0].name, "good");
        assert!(
            said.iter().any(|s| s.contains("hologram")),
            "the bad one was dropped in silence: {said:?}"
        );
    }

    /// `kind` defaults to `name`, and two entries may share one renderer —
    /// which is what lets an operator define `trades` and `orders` as tables.
    #[test]
    fn two_widgets_can_share_one_renderer_and_kind_defaults_to_the_name() {
        let (kinds, said) = read(
            "[[widget]]\nname = \"table\"\nabout = \"the plain one\"\n\
             [[widget]]\nname = \"trades\"\nkind = \"table\"\nabout = \"fills as they land\"\n",
        );
        assert!(said.is_empty(), "{said:?}");
        assert_eq!(kinds.len(), 2);
        assert_eq!(kinds[0].imp, Impl::Table, "kind defaulted to the name");
        assert_eq!(kinds[1].imp, Impl::Table);
        assert_eq!(kinds[1].about, "fills as they land");
    }

    /// `enabled = false` hides an entry from the picker without losing it —
    /// the file still carries how it was named and described.
    #[test]
    fn a_disabled_widget_is_not_offered() {
        let (kinds, said) = read(
            "[[widget]]\nname = \"table\"\nabout = \"kept\"\n\
             [[widget]]\nname = \"perf\"\nabout = \"hidden\"\nenabled = false\n",
        );
        assert!(said.is_empty(), "{said:?}");
        assert_eq!(kinds.len(), 1);
        assert_eq!(kinds[0].name, "table");
    }

    /// A file that hides EVERYTHING falls back rather than leaving a console in
    /// which no pane can be placed.
    #[test]
    fn a_file_that_offers_nothing_falls_back() {
        let (kinds, said) = read("[[widget]]\nname = \"perf\"\nabout = \"x\"\nenabled = false\n");
        assert_eq!(kinds, built_in());
        assert!(said.iter().any(|s| s.contains("no widget")), "{said:?}");
    }

    /// A name holding `:` is refused: the layout file spells a parameterised
    /// kind that way, so such an entry could never be resolved back to.
    #[test]
    fn a_name_with_a_colon_is_refused() {
        let (kinds, said) =
            read("[[widget]]\nname = \"table:trades\"\nkind = \"table\"\nabout = \"x\"\n");
        assert_eq!(kinds, built_in(), "nothing placeable was defined");
        assert!(said.iter().any(|s| s.contains("`:`")), "{said:?}");
    }

    /// `is_known` reads the BASE of a parameterised kind — `table:trades` is a
    /// `table`. Layout files store the parameterised form, so a check that only
    /// matched whole names would call every configured pane unknown.
    #[test]
    fn a_parameterised_kind_is_known_by_its_base() {
        assert!(is_known("table"));
        assert!(is_known("table:trades"), "the parameter does not hide it");
        assert_eq!(about("table:trades"), about("table"));
        assert!(!is_known("nonesuch"));
        assert_eq!(about("nonesuch"), None);
    }

    /// Whether a kind takes a feed is a property of the RENDERER, resolved
    /// through the catalogue — so it cannot be got wrong in a config file.
    #[test]
    fn taking_a_feed_follows_the_renderer_not_the_name() {
        assert!(Impl::Table.takes_a_feed());
        for i in Impl::ALL.into_iter().filter(|i| *i != Impl::Table) {
            assert!(!i.takes_a_feed(), "{} must not draw a feed", i.as_str());
        }
        assert!(takes_a_feed("table"));
        assert!(takes_a_feed("table:trades"));
        assert!(!takes_a_feed("health"));
        assert!(!takes_a_feed("nonesuch"), "an unknown kind draws nothing");
    }

    /// Every renderer round-trips through its name, so the file can spell any
    /// of them and `default_file` can write any of them.
    #[test]
    fn every_renderer_round_trips_through_its_name() {
        for i in Impl::ALL {
            assert_eq!(Impl::parse(i.as_str()), Some(i), "{}", i.as_str());
        }
        assert_eq!(Impl::parse("hologram"), None);
    }
}
