//! The pane kinds the console can place.
//!
//! ONE list. The `alt-d` picker offers these, the finder searches them,
//! `:events` and `:perf` name them, and the default layout is built from them.
//! Before this existed the picker built its list one way, the commands named
//! kinds as string literals a second way, and the default layout a third — so a
//! kind could be placeable but unreachable by name, or named by a command and
//! absent from the picker, and nothing failed to say so.
//!
//! **This module is a placeholder for the node registry.** When self-describing
//! nodes land (see `docs/planning/console-plugins.md`), a kind stops being a
//! compiled-in constant and becomes an entry derived from a node's published
//! manifest: [`catalog`] reads the registry instead of this array, and the array
//! goes away. The seam is here so that change is one function body rather than a
//! sweep through every call site.
//!
//! Until then a kind here draws a placeholder pane — the data layer that fed
//! panes their rows was deleted, so `render_leaf` draws the frame and says so.
//! That is deliberate: the window manager (splits, floats, workspaces, focus)
//! never depended on the data layer and must stay exercisable without it.

/// A placeable pane kind: its name, and what it is for.
///
/// The description is what the finder searches and what the picker shows beside
/// the name, so it is written for an operator scanning a list, not as API prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kind {
    /// The name a layout file stores and `:` commands accept.
    pub name: &'static str,
    /// One line, lowercase, no trailing period — it is drawn inline.
    pub about: &'static str,
}

/// Every kind the console can place, in the order the picker lists them.
///
/// Ordered by how often an operator reaches for one, not alphabetically: the
/// picker opens with the cursor on the first entry, so the first entry should be
/// the one most often wanted.
const KINDS: &[Kind] = &[
    Kind {
        name: "health",
        about: "the health of every component",
    },
    Kind {
        name: "perf",
        about: "frame timings and redraw counters",
    },
    Kind {
        name: "table",
        about: "a grid of rows from a subscription",
    },
    Kind {
        name: "empty",
        about: "a blank pane, to split or fill later",
    },
    // The config editor is a WIDGET, placed in a pane like any other. It was a
    // floating modal with its own input owner, its own draw site and its own
    // rules for what closed it — a second way to be on screen, which is why it
    // needed a second way to be dismissed, focused and drawn.
    Kind {
        name: "config",
        about: "configure the widgets this console can place",
    },
];

/// The catalogue, as the picker and the finder read it.
///
/// A function rather than a public constant because this is the seam the node
/// registry replaces — see the module docs.
pub fn catalog() -> &'static [Kind] {
    KINDS
}

/// Is `name` a kind this console can place?
///
/// A layout file can name a kind that no longer exists (it was written by an
/// older build, or by one with a node installed that this one does not have).
/// That is not an error and must not drop the pane: an unknown kind still
/// occupies its place in the tree and draws as missing, because silently
/// deleting a pane rearranges a layout the operator arranged on purpose.
pub fn is_known(name: &str) -> bool {
    // A parameterised kind (`table:trades`) is known if its base kind is.
    let base = name.split_once(':').map_or(name, |(b, _)| b);
    KINDS.iter().any(|k| k.name == base)
}

/// What a kind is for, or `None` if this build does not know it.
pub fn about(name: &str) -> Option<&'static str> {
    let base = name.split_once(':').map_or(name, |(b, _)| b);
    KINDS.iter().find(|k| k.name == base).map(|k| k.about)
}

/// Does a pane of this kind draw rows from a bus topic?
///
/// **`table` alone, today.** `health` and `perf` compute their own rows from
/// what the console already knows, and a pane of either that drew market data
/// because a feed happened to be the only one running would be showing the
/// operator something they did not ask for under a label that says otherwise.
///
/// This is the seam the node registry replaces: when a kind comes from a node's
/// manifest, whether it takes a subscription is something the manifest states
/// rather than something this function knows. Until then it is one list, in the
/// module that already owns the kinds.
pub fn takes_a_feed(name: &str) -> bool {
    let base = name.split_once(':').map_or(name, |(b, _)| b);
    base == "table"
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

    /// The catalogue is the picker's whole list, so an empty one is a console
    /// where no pane can be placed at all — and that takes splits, floats and
    /// workspaces down with it, none of which ever depended on the data layer.
    #[test]
    fn the_catalogue_is_never_empty() {
        assert!(!catalog().is_empty(), "nothing could be placed");
    }

    /// Every entry is well formed, checked as a CLASS rather than one test per
    /// kind — so a kind added later cannot arrive half-filled without failing.
    #[test]
    fn every_kind_is_named_described_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for k in catalog() {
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
            assert!(seen.insert(k.name), "{} is listed twice", k.name);
        }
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
}
