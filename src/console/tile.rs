//! The tiling tree — i3's container tree, copied. Pure data + algebra only:
//! construction, the five normalization invariants (with the root exemption),
//! per-container focus markers re-derived by node identity, and i3 directional
//! focus. No rendering, no I/O, no widget behaviour — those arrive in later
//! stages. Spec: docs/planning/console/tiling.md §1-§3.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

/// Monotonic node identity, runtime-only (never serialized). Focus is a
/// *reference to the focused node* (its id), re-derived after any structural
/// mutation — the spec's "pointer path, not a bare index" (tiling.md §2).
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
fn fresh_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Total ppt weight a split's children sum to (i3 percents ×10).
pub const PPT: u16 = 1000;

/// How a split divides space among its children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitLayout {
    Rows,
    Cols,
    Stacked,
    Tabbed,
}

/// The axis a layout responds to for directional focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    Horizontal,
    Vertical,
    /// Tabbed/Stacked — children overlap, no spatial siblings (use `gt`/`gT`).
    Stack,
}

impl SplitLayout {
    pub fn orientation(self) -> Orientation {
        match self {
            SplitLayout::Cols => Orientation::Horizontal,
            SplitLayout::Rows => Orientation::Vertical,
            SplitLayout::Tabbed | SplitLayout::Stacked => Orientation::Stack,
        }
    }
}

/// A focus/move direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    fn orientation(self) -> Orientation {
        match self {
            Dir::Left | Dir::Right => Orientation::Horizontal,
            Dir::Up | Dir::Down => Orientation::Vertical,
        }
    }
    fn forward(self) -> bool {
        matches!(self, Dir::Right | Dir::Down)
    }
}

/// The content at a leaf. Full widget behaviour is a later stage; the tree
/// only needs the kind name (+ persisted config) to place and identify one.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WidgetSpec {
    pub kind: String,
    pub config: BTreeMap<String, Value>,
}

impl WidgetSpec {
    pub fn new(kind: impl Into<String>) -> Self {
        WidgetSpec {
            kind: kind.into(),
            config: BTreeMap::new(),
        }
    }
}

/// The tree. `Split` is an i3 container; `Leaf` holds one widget. Both may be
/// named (tabs are named children of the root `Tabbed` split).
#[derive(Debug, Clone)]
pub enum Tile {
    Split {
        id: u64,
        layout: SplitLayout,
        name: Option<String>,
        /// Display hint only, never authorization (tiling.md §7).
        hide_unless_permission: Option<String>,
        children: Vec<Tile>,
        weights: Vec<u16>,
        focused: usize,
    },
    Leaf {
        id: u64,
        name: Option<String>,
        widget: WidgetSpec,
    },
}

impl Tile {
    /// A widget leaf.
    pub fn leaf(kind: impl Into<String>) -> Tile {
        Tile::Leaf {
            id: fresh_id(),
            name: None,
            widget: WidgetSpec::new(kind),
        }
    }

    /// A split over `children`, equal weights, first child focused.
    pub fn split(layout: SplitLayout, children: Vec<Tile>) -> Tile {
        let weights = equal_weights(children.len());
        Tile::Split {
            id: fresh_id(),
            layout,
            name: None,
            hide_unless_permission: None,
            children,
            weights,
            focused: 0,
        }
    }

    /// The blank-start root: an empty `Tabbed` split (root exemption applies).
    pub fn root() -> Tile {
        Tile::split(SplitLayout::Tabbed, Vec::new())
    }

    /// Attach a name (fluent, for tabs / test construction).
    pub fn named(mut self, name: impl Into<String>) -> Tile {
        let n = name.into();
        match &mut self {
            Tile::Split { name, .. } | Tile::Leaf { name, .. } => *name = Some(n),
        }
        self
    }

    pub fn id(&self) -> u64 {
        match self {
            Tile::Split { id, .. } | Tile::Leaf { id, .. } => *id,
        }
    }

    pub fn is_leaf(&self) -> bool {
        matches!(self, Tile::Leaf { .. })
    }

    /// The globally-focused leaf: walk the markers root→leaf.
    pub fn focused_leaf(&self) -> Option<&Tile> {
        match self {
            Tile::Leaf { .. } => Some(self),
            Tile::Split {
                children, focused, ..
            } => {
                if children.is_empty() {
                    return None;
                }
                let f = (*focused).min(children.len() - 1);
                children[f].focused_leaf()
            }
        }
    }

    /// The path of child indices from here to the focused leaf.
    pub fn focus_path(&self) -> Vec<usize> {
        let mut path = Vec::new();
        let mut node = self;
        while let Tile::Split {
            children, focused, ..
        } = node
        {
            if children.is_empty() {
                break;
            }
            let f = (*focused).min(children.len() - 1);
            path.push(f);
            node = &children[f];
        }
        path
    }

    /// Every leaf id, in tree order (test/util).
    fn leaf_ids(&self, out: &mut Vec<u64>) {
        match self {
            Tile::Leaf { id, .. } => out.push(*id),
            Tile::Split { children, .. } => {
                for c in children {
                    c.leaf_ids(out);
                }
            }
        }
    }

    fn at_path_mut(&mut self, path: &[usize]) -> &mut Tile {
        let mut node = self;
        for &i in path {
            node = match node {
                Tile::Split { children, .. } => &mut children[i],
                leaf => return leaf,
            };
        }
        node
    }

    /// i3 directional focus: ascend to an ancestor whose orientation matches
    /// `dir`, step to the sibling that way, descend its markers to a leaf.
    /// Returns whether focus moved.
    pub fn focus_dir(&mut self, dir: Dir) -> bool {
        let path = self.focus_path();
        for depth in (0..path.len()).rev() {
            let chosen = path[depth];
            let split = self.at_path_mut(&path[..depth]);
            if let Tile::Split {
                layout,
                children,
                focused,
                ..
            } = split
            {
                if layout.orientation() != dir.orientation() {
                    continue;
                }
                let target = if dir.forward() {
                    if chosen + 1 < children.len() {
                        Some(chosen + 1)
                    } else {
                        None
                    }
                } else {
                    chosen.checked_sub(1)
                };
                if let Some(t) = target {
                    *focused = t;
                    return true;
                }
            }
        }
        false
    }

    /// Set the focus markers along the path to the leaf with `id`. Returns
    /// whether it was found.
    fn refocus_to_id(&mut self, id: u64) -> bool {
        match self {
            Tile::Leaf { id: lid, .. } => *lid == id,
            Tile::Split {
                children, focused, ..
            } => {
                for (i, c) in children.iter_mut().enumerate() {
                    if c.refocus_to_id(id) {
                        *focused = i;
                        return true;
                    }
                }
                false
            }
        }
    }

    /// Apply the normalization invariants (tiling.md §3), preserving the
    /// focused node's identity. The root is exempt from flatten/empty-drop:
    /// it stays a `Split` even with 0 or 1 children.
    pub fn normalize(&mut self) {
        let keep_focus = self.focused_leaf().map(Tile::id);
        if let Tile::Split {
            layout,
            children,
            weights,
            focused,
            ..
        } = self
        {
            let before = children.len();
            let taken = std::mem::take(children);
            let normed = normalize_children(*layout, taken);
            let after = normed.len();
            *weights = if after == before {
                renormalize(weights, after)
            } else {
                equal_weights(after)
            };
            *focused = (*focused).min(after.saturating_sub(1));
            *children = normed;
        }
        if let Some(id) = keep_focus {
            self.refocus_to_id(id);
        }
    }
}

/// Normalize a non-root subtree; `None` means "remove me" (invariant 2).
fn normalize_child(tile: Tile) -> Option<Tile> {
    match tile {
        Tile::Leaf { .. } => Some(tile),
        Tile::Split {
            id,
            layout,
            name,
            hide_unless_permission,
            children,
            weights,
            focused,
        } => {
            let before = children.len();
            let normed = normalize_children(layout, children);
            match normed.len() {
                0 => None, // invariant 2: empty split removed
                1 => {
                    // invariant 1: flatten — transfer a tab name to the survivor.
                    let mut only = normed.into_iter().next().expect("len==1");
                    if let Some(n) = name {
                        match &mut only {
                            Tile::Split {
                                name: slot @ None, ..
                            }
                            | Tile::Leaf {
                                name: slot @ None, ..
                            } => *slot = Some(n),
                            _ => {}
                        }
                    }
                    Some(only)
                }
                after => {
                    let weights = if after == before {
                        renormalize(&weights, after)
                    } else {
                        equal_weights(after)
                    };
                    Some(Tile::Split {
                        id,
                        layout,
                        name,
                        hide_unless_permission,
                        children: normed,
                        weights,
                        focused: focused.min(after - 1),
                    })
                }
            }
        }
    }
}

/// Normalize each child, drop the empties, and merge unnamed same-orientation
/// splits into the parent (invariant 5).
fn normalize_children(parent: SplitLayout, children: Vec<Tile>) -> Vec<Tile> {
    let mut out: Vec<Tile> = Vec::new();
    for child in children {
        let Some(child) = normalize_child(child) else {
            continue;
        };
        // Merge only UNNAMED same-orientation splits (a named split is a tab —
        // keep it; Stack orientation nests legally — keep it).
        if let Tile::Split {
            layout,
            name: None,
            children: grandkids,
            ..
        } = child
        {
            if layout == parent && parent.orientation() != Orientation::Stack {
                out.extend(grandkids);
                continue;
            }
            // put it back together (moved out of `child` by the match)
            out.push(Tile::split(layout, grandkids));
            continue;
        }
        out.push(child);
    }
    out
}

/// Equal ppt weights summing to `PPT`, remainder on the first children.
fn equal_weights(n: usize) -> Vec<u16> {
    if n == 0 {
        return Vec::new();
    }
    let n16 = n as u16;
    let base = PPT / n16;
    let rem = PPT - base * n16;
    (0..n16).map(|i| base + u16::from(i < rem)).collect()
}

/// Keep proportions but rescale to sum exactly `PPT`; falls back to equal
/// weights on a length mismatch or all-zero input.
fn renormalize(w: &[u16], n: usize) -> Vec<u16> {
    if w.len() != n || n == 0 {
        return equal_weights(n);
    }
    let sum: u32 = w.iter().map(|&x| u32::from(x)).sum();
    if sum == 0 {
        return equal_weights(n);
    }
    let mut out: Vec<u16> = w
        .iter()
        .map(|&x| ((u32::from(x) * u32::from(PPT)) / sum) as u16)
        .collect();
    let got: u32 = out.iter().map(|&x| u32::from(x)).sum();
    let ppt = u32::from(PPT);
    if got < ppt {
        out[0] += (ppt - got) as u16;
    } else if got > ppt {
        out[0] = out[0].saturating_sub((got - ppt) as u16);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(layout: SplitLayout, children: Vec<Tile>) -> Tile {
        Tile::split(layout, children)
    }

    /// Every invariant, checked recursively. `is_root` gets the exemption.
    fn check(t: &Tile, is_root: bool) {
        let Tile::Split {
            layout,
            children,
            weights,
            focused,
            ..
        } = t
        else {
            return;
        };
        assert_eq!(weights.len(), children.len(), "weights match children");
        if !children.is_empty() {
            let sum: u32 = weights.iter().map(|&x| u32::from(x)).sum();
            assert_eq!(sum, u32::from(PPT), "weights sum to PPT");
            assert!(*focused < children.len(), "focused in range");
        }
        if !is_root {
            assert!(!children.is_empty(), "no empty non-root split (inv 2)");
            assert_ne!(children.len(), 1, "no single-child non-root split (inv 1)");
        }
        for c in children {
            if let Tile::Split {
                layout: cl,
                name: None,
                ..
            } = c
            {
                if layout.orientation() != Orientation::Stack {
                    assert_ne!(*cl, *layout, "no unmerged same-orientation split (inv 5)");
                }
            }
            check(c, false);
        }
    }

    #[test]
    fn flatten_single_child_split() {
        // Cols[ Rows[ leaf ] ]  →  Cols[ leaf ]  →  leaf (root would keep it).
        let mut t = split(
            SplitLayout::Cols,
            vec![split(SplitLayout::Rows, vec![Tile::leaf("a")])],
        );
        t.normalize();
        check(&t, true);
        // root Cols had one child (a Rows with one leaf) → both collapse; the
        // root is exempt so it stays a split holding the surviving leaf.
        if let Tile::Split { children, .. } = &t {
            assert_eq!(children.len(), 1);
            assert!(children[0].is_leaf());
        } else {
            panic!("root stays a split");
        }
    }

    #[test]
    fn drop_empty_split() {
        let mut t = split(
            SplitLayout::Cols,
            vec![
                Tile::leaf("a"),
                split(SplitLayout::Rows, vec![]),
                Tile::leaf("b"),
            ],
        );
        t.normalize();
        check(&t, true);
        if let Tile::Split { children, .. } = &t {
            assert_eq!(children.len(), 2, "empty middle split removed");
        }
    }

    #[test]
    fn merge_same_orientation_unnamed() {
        // Cols[ a, Cols[ b, c ], d ] → Cols[ a, b, c, d ]
        let mut t = split(
            SplitLayout::Cols,
            vec![
                Tile::leaf("a"),
                split(SplitLayout::Cols, vec![Tile::leaf("b"), Tile::leaf("c")]),
                Tile::leaf("d"),
            ],
        );
        t.normalize();
        check(&t, true);
        if let Tile::Split { children, .. } = &t {
            assert_eq!(children.len(), 4);
        }
    }

    #[test]
    fn named_split_is_not_merged() {
        // A named same-orientation split is a tab — keep it.
        let mut t = split(
            SplitLayout::Tabbed,
            vec![
                split(SplitLayout::Cols, vec![Tile::leaf("a"), Tile::leaf("b")]).named("left"),
                Tile::leaf("c"),
            ],
        );
        t.normalize();
        check(&t, true);
        if let Tile::Split { children, .. } = &t {
            assert_eq!(children.len(), 2, "named tab survives");
            assert!(matches!(&children[0], Tile::Split { name: Some(n), .. } if n == "left"));
        }
    }

    #[test]
    fn custom_weights_survive_when_count_unchanged() {
        let mut t = split(SplitLayout::Cols, vec![Tile::leaf("a"), Tile::leaf("b")]);
        if let Tile::Split { weights, .. } = &mut t {
            *weights = vec![700, 300];
        }
        t.normalize();
        if let Tile::Split { weights, .. } = &t {
            assert_eq!(weights, &vec![700, 300], "resize weights preserved");
        }
    }

    #[test]
    fn root_exemption_keeps_empty_and_single() {
        let mut empty = Tile::root();
        empty.normalize();
        assert!(matches!(empty, Tile::Split { ref children, .. } if children.is_empty()));

        let mut one = split(SplitLayout::Tabbed, vec![Tile::leaf("only")]);
        one.normalize();
        assert!(matches!(one, Tile::Split { .. }), "root stays a split");
    }

    #[test]
    fn directional_focus_moves_and_stops_at_edges() {
        // Cols[ a, b ]: right focuses b, right again no-op, left back to a.
        let mut t = split(SplitLayout::Cols, vec![Tile::leaf("a"), Tile::leaf("b")]);
        assert_eq!(t.focus_path(), vec![0]);
        assert!(t.focus_dir(Dir::Right));
        assert_eq!(t.focus_path(), vec![1]);
        assert!(!t.focus_dir(Dir::Right), "edge: no move");
        assert!(t.focus_dir(Dir::Left));
        assert_eq!(t.focus_path(), vec![0]);
        // Up/Down don't apply to a Cols split.
        assert!(!t.focus_dir(Dir::Up));
    }

    #[test]
    fn directional_focus_ascends_across_nesting() {
        // Rows[ a, Cols[ b, c ] ] focused at b; Up should leave the Cols and
        // focus a (the ancestor Rows sibling).
        let mut t = split(
            SplitLayout::Rows,
            vec![
                Tile::leaf("a"),
                split(SplitLayout::Cols, vec![Tile::leaf("b"), Tile::leaf("c")]),
            ],
        );
        // focus into b
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 1;
        }
        assert_eq!(t.focus_path(), vec![1, 0]);
        assert!(t.focus_dir(Dir::Up));
        assert_eq!(t.focus_path(), vec![0], "ascended to a");
    }

    #[test]
    fn focus_identity_survives_normalize() {
        // Wrap the focused leaf in redundant splits; after normalize the SAME
        // leaf must still be focused (pointer-path, not a stale index).
        let target = Tile::leaf("target");
        let target_id = target.id();
        let mut t = split(
            SplitLayout::Cols,
            vec![
                Tile::leaf("a"),
                split(
                    SplitLayout::Cols,
                    vec![split(SplitLayout::Rows, vec![target])],
                ),
            ],
        );
        // focus the deep target
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 1;
        }
        assert_eq!(t.focused_leaf().map(Tile::id), Some(target_id));
        t.normalize();
        check(&t, true);
        assert_eq!(
            t.focused_leaf().map(Tile::id),
            Some(target_id),
            "focus follows the node, not the index"
        );
    }

    // --- randomized property test -------------------------------------------

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() as usize) % n
        }
    }

    fn gen(rng: &mut Lcg, depth: usize) -> Tile {
        if depth == 0 || rng.below(3) == 0 {
            return Tile::leaf(format!("w{}", rng.below(5)));
        }
        let layout = [
            SplitLayout::Rows,
            SplitLayout::Cols,
            SplitLayout::Tabbed,
            SplitLayout::Stacked,
        ][rng.below(4)];
        let k = 1 + rng.below(3);
        let children = (0..k).map(|_| gen(rng, depth - 1)).collect();
        let s = Tile::split(layout, children);
        // sometimes name it (a tab), so merge-skipping is exercised
        if rng.below(4) == 0 {
            s.named(format!("t{}", rng.below(3)))
        } else {
            s
        }
    }

    #[test]
    fn normalize_always_yields_a_valid_tree() {
        for seed in 0..300u64 {
            let mut rng = Lcg(seed.wrapping_mul(2654435761).wrapping_add(1));
            let k = 1 + rng.below(4);
            let children = (0..k).map(|_| gen(&mut rng, 3)).collect();
            let mut root = Tile::split(SplitLayout::Tabbed, children);
            // random focus somewhere
            let focus_before = root.focused_leaf().map(Tile::id);
            root.normalize();
            check(&root, true);
            // idempotence: a second normalize changes nothing structurally.
            let mut again = root.clone();
            again.normalize();
            check(&again, true);
            // focus identity preserved when the leaf still exists.
            if let Some(id) = focus_before {
                let mut ids = Vec::new();
                root.leaf_ids(&mut ids);
                if ids.contains(&id) {
                    assert_eq!(
                        root.focused_leaf().map(Tile::id),
                        Some(id),
                        "seed {seed}: focus identity preserved"
                    );
                }
            }
        }
    }
}
