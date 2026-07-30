//! The tiling tree — i3's container tree, copied. Pure data + algebra only:
//! construction, the five normalization invariants (with the root exemption),
//! per-container focus markers re-derived by node identity, and i3 directional
//! focus. No rendering, no I/O, no widget behaviour — those arrive in later
//! stages.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

/// Monotonic node identity, runtime-only (never serialized). Focus is a
/// *reference to the focused node* (its id), re-derived after any structural
/// mutation — a "pointer path, not a bare index".
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
fn fresh_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Where a floating pane sits, in PPT of the body — never in cells.
///
/// Proportional for the same reason split weights are: a terminal is resized
/// constantly, and a float pinned at cell 40 would sit off-screen the moment the
/// window narrowed, or drift into a corner as it widened. In ppt it keeps the
/// place the operator put it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FloatRect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Default for FloatRect {
    /// A middle-ish box, big enough to be worth floating.
    fn default() -> FloatRect {
        FloatRect {
            x: 150,
            y: 150,
            w: 600,
            h: 550,
        }
    }
}

impl FloatRect {
    /// Keep it on screen and worth drawing.
    ///
    /// Clamped rather than rejected: a float dragged towards an edge should
    /// stop at it, not refuse to move. A float smaller than `MIN_FLOAT_PPT` is
    /// a box nobody can read, and one whose origin has been pushed past the far
    /// edge is a pane the operator can no longer reach to move back.
    pub fn clamp(&mut self) {
        self.w = crate::clamped(self.w, MIN_FLOAT_PPT, PPT);
        self.h = crate::clamped(self.h, MIN_FLOAT_PPT, PPT);
        self.x = self.x.min(PPT.saturating_sub(self.w));
        self.y = self.y.min(PPT.saturating_sub(self.h));
    }

    /// The cells this occupies inside `body`.
    pub fn to_rect(self, body: ratatui::layout::Rect) -> ratatui::layout::Rect {
        let cell = |v: u16, span: u16| ((v as u32 * span as u32) / PPT as u32) as u16;
        // Both EDGES are converted, and the span derived from them — never the
        // origin and the size converted separately. `cell(y) + cell(h)` is not
        // `cell(y + h)`, so converting them apart lets the far edge land a row
        // off, and a float being resized from one corner appears to drag the
        // anchored corner along with it.
        let x0 = cell(self.x, body.width);
        let x1 = cell(self.x.saturating_add(self.w), body.width).min(body.width);
        let y0 = cell(self.y, body.height);
        let y1 = cell(self.y.saturating_add(self.h), body.height).min(body.height);
        let w = x1.saturating_sub(x0).max(1).min(body.width);
        let h = y1.saturating_sub(y0).max(1).min(body.height);
        ratatui::layout::Rect {
            x: body.x + x0.min(body.width.saturating_sub(w)),
            y: body.y + y0.min(body.height.saturating_sub(h)),
            width: w,
            height: h,
        }
    }
}

/// Smallest a float may shrink to, in ppt of each axis.
pub const MIN_FLOAT_PPT: u16 = 150;

/// Total ppt weight a split's children sum to (i3 percents ×10).
pub const PPT: u16 = 1000;
/// Smallest ppt a pane may shrink to under `resize` before clamping.
pub const MIN_PPT: u16 = 50;

/// How deeply splits may nest.
///
/// Bounded by what the layout file can be READ at: `serde_json`'s default
/// recursion limit is 128, and each level of the tree costs several of those
/// (a node is an object holding an array holding nodes). A tree past this
/// serializes happily and then fails to parse on the next launch — which
/// `load` cannot tell from corruption, so it would set the operator's workspace
/// aside and boot blank. 24 is far beyond any usable layout on a terminal (each
/// level halves a pane) and far inside the limit.
pub const MAX_DEPTH: usize = 24;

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

    /// The axis a DIRECTION key travels along in this container.
    ///
    /// **Not the same question as [`orientation`](Self::orientation).** That one
    /// says how children are laid out on screen, and for a tabbed or stacked
    /// container the answer is "on top of each other" — which is why it is
    /// `Stack` and why the renderer and the breadcrumb must keep asking it.
    ///
    /// But a tabbed container still has an AXIS: its titles run across the top,
    /// so left and right are what "the next one" means. A stacked container's
    /// run down the side, so up and down are. i3 does exactly this, and it is
    /// the reason `focus right` walks a tab bar there.
    ///
    /// Before this, `Stack` matched no direction at all: the ascent in
    /// [`focus_dir`](Tile::focus_dir) walked straight past every tabbed
    /// container, so NO direction key reached a sibling tab at any depth and
    /// `g t` was the only way in. That was recorded as an open question rather
    /// than a decision; this is the decision, and it is i3's.
    pub fn nav_orientation(self) -> Orientation {
        match self {
            SplitLayout::Cols | SplitLayout::Tabbed => Orientation::Horizontal,
            SplitLayout::Rows | SplitLayout::Stacked => Orientation::Vertical,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SplitLayout::Rows => "rows",
            SplitLayout::Cols => "cols",
            SplitLayout::Stacked => "stacked",
            SplitLayout::Tabbed => "tabbed",
        }
    }

    /// One glyph for the status bar, showing how this container divides.
    ///
    /// The DIVIDERS, not the panes: `▥` has a vertical line through it and means
    /// side-by-side, `▤` has a horizontal one and means stacked. Reading it as
    /// "which way is the split" is the same question `A-e` toggles, and the same
    /// one the operator is asking when they look.
    ///
    /// Tabbed and stacking get the two remaining fills of the same family, so
    /// the four read as one set rather than three shapes and a letter.
    pub fn glyph(self) -> &'static str {
        match self {
            SplitLayout::Cols => "▥",
            SplitLayout::Rows => "▤",
            SplitLayout::Tabbed => "▦",
            SplitLayout::Stacked => "▧",
        }
    }

    pub fn parse(s: &str) -> Option<SplitLayout> {
        Some(match s {
            "rows" => SplitLayout::Rows,
            "cols" => SplitLayout::Cols,
            "stacked" => SplitLayout::Stacked,
            "tabbed" => SplitLayout::Tabbed,
            _ => return None,
        })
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

    /// The split layout a move in this direction needs.
    fn layout(self) -> SplitLayout {
        match self.orientation() {
            Orientation::Horizontal => SplitLayout::Cols,
            _ => SplitLayout::Rows,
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

/// A container's persisted parts, as one value.
///
/// `split_full` took them positionally until the list reached eight — four of
/// them optional-or-scalar and adjacent, which is one transposition away from a
/// layout that loads wrong and says nothing. Named fields at the call site cost
/// a struct and remove the whole failure mode.
pub(crate) struct SplitParts {
    pub layout: SplitLayout,
    pub name: Option<String>,
    pub hide_unless_permission: Option<String>,
    pub fixed: bool,
    pub config: BTreeMap<String, Value>,
    pub children: Vec<Tile>,
    pub weights: Vec<u16>,
    pub focused: usize,
}

/// The tree. `Split` is an i3 container; `Leaf` holds one widget. Both may be
/// named (tabs are named children of the root `Tabbed` split).
#[derive(Debug, Clone)]
pub enum Tile {
    Split {
        id: u64,
        layout: SplitLayout,
        name: Option<String>,
        /// Display hint only, never authorization.
        hide_unless_permission: Option<String>,
        /// FIXED containers refuse layout changes; DYNAMIC ones allow them.
        ///
        /// A frame the operator built on purpose should not be one keystroke
        /// from becoming something else. The workspace container is the case
        /// that forced it — workspaces are presented as numbered tabs, and a
        /// stray `alt-e` turning that strip into a column split would rearrange
        /// the whole console rather than the pane the operator was looking at.
        ///
        /// Default DYNAMIC: a container the operator made by splitting is
        /// theirs to keep changing, and having to unlock every new split would
        /// make the flag a tax rather than a guarantee.
        fixed: bool,
        /// This container's own config, overriding what it inherits from its
        /// parent and inherited in turn by everything under it.
        ///
        /// Same shape as a leaf's `WidgetSpec::config` on purpose — one
        /// persisted representation and one merge rule rather than two that
        /// drift. The key the renderer reads is `theme`, holding a partial
        /// [`super::super::paint::theme::Overlay`]: a container that names `accent` re-tints
        /// its whole subtree and nothing outside it.
        config: BTreeMap<String, Value>,
        /// This Split's children are WORKSPACES — true of exactly one node in
        /// the console, the tiling tree's root.
        ///
        /// It changes what [`Tile::normalize`] guarantees, which is why it is a
        /// property of the node and not of the caller. A workspace is a
        /// container: never flattened into its one pane, and a bare leaf up here
        /// is wrapped back into one, because its number, its theme override and
        /// its `fixed` flag have nowhere else to live.
        ///
        /// Every OTHER root wants the ordinary invariants, and the float layer
        /// is a root — `add_widget`, `move_focused` and the rest run on whichever
        /// layer has focus. While this was unconditional, a two-pane float
        /// normalized to `Cols[Cols[a], Cols[b]]`: each pane sealed in a wrapper
        /// `normalize` could not undo, so `Ctrl-w H` swapped the panes and put
        /// them straight back, returning `true` while changing nothing, and
        /// `container_path` addressed the invisible wrapper instead of the float.
        ///
        /// NOT persisted. It is a property of WHERE a tree is, not of what is in
        /// it, so it is set from the position on load — see [`super::persist`] —
        /// rather than read from a file that could disagree.
        workspaces: bool,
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

    /// Reconstruct a leaf from persisted parts (fresh runtime id).
    pub(crate) fn leaf_named(name: Option<String>, widget: WidgetSpec) -> Tile {
        Tile::Leaf {
            id: fresh_id(),
            name,
            widget,
        }
    }

    /// Reconstruct a split from persisted parts (fresh runtime id). Weights /
    /// focus are taken as-is; call `normalize` afterwards to enforce invariants
    /// on a possibly hand-edited file.
    pub(crate) fn split_full(parts: SplitParts) -> Tile {
        let SplitParts {
            layout,
            name,
            hide_unless_permission,
            fixed,
            config,
            children,
            weights,
            focused,
        } = parts;
        Tile::Split {
            id: fresh_id(),
            layout,
            name,
            hide_unless_permission,
            fixed,
            config,
            // Never, from here. `split_full` rebuilds an ORDINARY container —
            // the strip is marked by `App::new` and by `persist`, from position.
            workspaces: false,
            children,
            weights,
            focused,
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
            fixed: false,
            config: BTreeMap::new(),
            workspaces: false,
            children,
            weights,
            focused: 0,
        }
    }

    /// The blank-start root — the WORKSPACE container.
    ///
    /// FIXED and `Tabbed`, always. Workspaces are presented as numbered tabs,
    /// and that presentation is the thing being addressed by `Alt+1`..`Alt+9`:
    /// turning the strip into a column split would rearrange the whole console
    /// out from under an operator who meant to rearrange one pane.
    pub fn root() -> Tile {
        let mut t = Tile::split(SplitLayout::Tabbed, Vec::new());
        t.make_workspace_root();
        t
    }

    /// Make this tree THE WORKSPACE STRIP — the whole of what that means, in
    /// one call, for every place a tree is installed as the tiling layer.
    ///
    /// Three properties, and a leaf can hold none of them: `set_fixed`,
    /// `set_layout_here` and `set_workspace_root` each answer `false` on a
    /// `Tile::Leaf` and were each called for their effect, so a bare leaf
    /// arriving here became a root that was neither the strip nor fixed — with
    /// nothing returning an error and nothing on screen saying so. What follows
    /// from that is not subtle: [`Tile::normalize`] stops wrapping top-level
    /// panes into workspaces (it wraps only under `is_workspace_root`), the
    /// promotion guard in [`Tile::move_focused`] (`parent.is_empty() &&
    /// self.is_fixed()`) is off so a pane can be pushed out to sit BESIDE the
    /// workspaces, and the first `add_widget` takes the `is_leaf_root` path and
    /// replaces the root with a plain `Cols` split — `workspaces: false,
    /// fixed: false` — permanently.
    ///
    /// A layout file holding a bare leaf as its tree is the way that happens
    /// (`{"version":1,"tree":{"widget":"health"}}` parses fine, so nothing
    /// recovers to a default), which is why this WRAPS rather than refuses:
    /// see `d03070b` — an operator's arrangement is not ours to throw away over
    /// a shape we can repair.
    pub fn make_workspace_root(&mut self) {
        if matches!(self, Tile::Leaf { .. }) {
            // The pane becomes the strip's first workspace; `normalize` then
            // wraps it in a workspace container the way it does for any bare
            // leaf up here.
            let taken = std::mem::replace(self, Tile::leaf("__tmp"));
            *self = Tile::split(SplitLayout::Tabbed, vec![taken]);
        }
        self.set_fixed(true);
        self.set_layout_here(SplitLayout::Tabbed);
        self.set_workspace_root(true);
    }

    /// Whether this node's children are workspaces — see the field.
    pub fn is_workspace_root(&self) -> bool {
        matches!(
            self,
            Tile::Split {
                workspaces: true,
                ..
            }
        )
    }

    /// Mark (or unmark) this node as the workspace strip.
    ///
    /// The MARK alone — installing a tree as the tiling layer means
    /// [`Tile::make_workspace_root`], which is this plus the two properties
    /// that travel with it and works on a leaf. This one answers `false` there
    /// and is called for its effect, so reaching for it directly is how the
    /// strip came to be unmarked; unmarking a float is what it is left for.
    pub fn set_workspace_root(&mut self, on: bool) -> bool {
        match self {
            Tile::Split { workspaces, .. } => {
                *workspaces = on;
                true
            }
            Tile::Leaf { .. } => false,
        }
    }

    /// Whether this container refuses layout changes.
    pub fn is_fixed(&self) -> bool {
        matches!(self, Tile::Split { fixed: true, .. })
    }

    /// Mark a container fixed or dynamic. A leaf has no layout to fix.
    pub fn set_fixed(&mut self, on: bool) -> bool {
        match self {
            Tile::Split { fixed, .. } => {
                *fixed = on;
                true
            }
            Tile::Leaf { .. } => false,
        }
    }

    /// The path of the container a command acts on.
    ///
    /// `selected` is the operator's `focus parent` selection, by id. It wins
    /// when it is still an ANCESTOR of the focused pane — which is how the
    /// selection expires without anything having to remember to clear it: move
    /// focus to another pane and the id is no longer on the path, so the answer
    /// falls back to the pane's own parent. i3 drops the selection the same way.
    ///
    /// One resolver, six verbs. Pin, unpin, theme, layout, toggle-split and
    /// "which container is this" each computed the parent themselves, so
    /// teaching one of them about a selection would have taught five of them
    /// nothing and left the console disagreeing with itself about what "this
    /// container" meant.
    pub fn container_path(&self, selected: Option<u64>) -> Vec<usize> {
        let path = self.focus_path();
        if let Some(want) = selected {
            let mut node = self;
            for depth in 0..path.len() {
                if node.id() == want {
                    return path[..depth].to_vec();
                }
                match node {
                    Tile::Split { children, .. } => match children.get(path[depth]) {
                        Some(next) => node = next,
                        None => break,
                    },
                    Tile::Leaf { .. } => break,
                }
            }
        }
        path[..path.len().saturating_sub(1)].to_vec()
    }

    /// The container `container_path` names, for reading.
    pub fn container_at(&self, selected: Option<u64>) -> Option<&Tile> {
        let path = self.container_path(selected);
        if path.is_empty() {
            Some(self)
        } else {
            self.at_path(&path)
        }
    }

    /// The container `container_path` names, for writing.
    fn container_at_mut(&mut self, selected: Option<u64>) -> &mut Tile {
        let path = self.container_path(selected);
        if path.is_empty() {
            &mut *self
        } else {
            self.at_path_mut(&path)
        }
    }

    /// This container's own config overrides, if it is a container.
    pub fn container_config(&self) -> Option<&BTreeMap<String, Value>> {
        match self {
            Tile::Split { config, .. } => Some(config),
            Tile::Leaf { .. } => None,
        }
    }

    /// Edit the acting container's config.
    pub fn with_container_config(
        &mut self,
        selected: Option<u64>,
        f: impl FnOnce(&mut BTreeMap<String, Value>),
    ) -> bool {
        match self.container_at_mut(selected) {
            Tile::Split { config, .. } => {
                f(config);
                true
            }
            Tile::Leaf { .. } => false,
        }
    }

    /// The acting container's config, for reading.
    pub fn acting_config(&self, selected: Option<u64>) -> Option<&BTreeMap<String, Value>> {
        self.container_at(selected)?.container_config()
    }

    /// Set THIS container's layout, ignoring the fixed flag. The refusal lives
    /// in `set_parent_layout`, which is what an operator key reaches; this is
    /// for the code that establishes the invariant in the first place.
    pub fn set_layout_here(&mut self, to: SplitLayout) -> bool {
        match self {
            Tile::Split { layout, .. } => {
                *layout = to;
                true
            }
            Tile::Leaf { .. } => false,
        }
    }

    /// Attach a name (fluent, for tabs / the default layout / test construction).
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

    #[cfg(test)]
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

    /// Make the leaf with `id` the focused leaf, setting every container's
    /// `focused` index along the path to it. Returns whether it was found.
    pub fn focus_leaf(&mut self, id: u64) -> bool {
        match self {
            Tile::Leaf { id: lid, .. } => *lid == id,
            Tile::Split {
                children, focused, ..
            } => {
                for (i, child) in children.iter_mut().enumerate() {
                    if child.focus_leaf(id) {
                        *focused = i;
                        return true;
                    }
                }
                false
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

    /// Put focus back inside the container with this id, on whatever pane it
    /// holds. False when that container is gone.
    pub fn focus_container(&mut self, id: u64) -> bool {
        fn first_leaf(t: &Tile) -> Option<u64> {
            match t {
                Tile::Leaf { id, .. } => Some(*id),
                Tile::Split {
                    children, focused, ..
                } => children
                    .get(*focused)
                    .or_else(|| children.first())
                    .and_then(first_leaf),
            }
        }
        fn find(t: &Tile, want: u64) -> Option<&Tile> {
            if t.id() == want {
                return Some(t);
            }
            match t {
                Tile::Split { children, .. } => children.iter().find_map(|c| find(c, want)),
                Tile::Leaf { .. } => None,
            }
        }
        let Some(leaf) = find(self, id).and_then(first_leaf) else {
            return false;
        };
        self.focus_leaf(leaf)
    }

    /// How many panes this subtree holds.
    pub fn pane_count(&self) -> usize {
        match self {
            Tile::Leaf { .. } => 1,
            Tile::Split { children, .. } => children.iter().map(Tile::pane_count).sum(),
        }
    }

    /// Step the container that HOLDS `id` to its next/previous child, and focus
    /// it. False when no container holds it.
    ///
    /// By id, so a wheel over a strip cycles THAT strip. Cycling the root
    /// regardless was right only while the root's was the sole clickable strip.
    pub fn cycle_container_of(&mut self, id: u64, delta: i32) -> bool {
        fn walk(t: &mut Tile, id: u64, delta: i32) -> Option<u64> {
            if let Tile::Split {
                children, focused, ..
            } = t
            {
                if children.iter().any(|c| c.id() == id) {
                    let n = children.len() as i32;
                    if n > 0 {
                        // From the container's CURRENT selection, not from the
                        // child that identified it. The id says which strip the
                        // pointer is over; scrolling a strip advances the
                        // selection from where it is, the way every tab bar does
                        // — cycling from the hovered tab made a wheel-up after a
                        // wheel-down land somewhere else entirely.
                        *focused = ((*focused as i32 + delta).rem_euclid(n)) as usize;
                        return children.get(*focused).map(Tile::id);
                    }
                }
                for c in children.iter_mut() {
                    if let Some(next) = walk(c, id, delta) {
                        return Some(next);
                    }
                }
            }
            None
        }
        match walk(self, id, delta) {
            Some(next) => {
                self.focus_container(next);
                true
            }
            None => false,
        }
    }

    /// Does this subtree hold the pane `id`?
    ///
    /// Which LAYER a click landed in: the tiling tree and each float are
    /// separate roots, and a hit-box only carries the pane's id.
    pub fn has_leaf(&self, id: u64) -> bool {
        match self {
            Tile::Leaf { id: mine, .. } => *mine == id,
            Tile::Split { children, .. } => children.iter().any(|c| c.has_leaf(id)),
        }
    }

    /// Every leaf id, in tree order.
    ///
    /// The one leaf walk. Callers that want "which pane is new after an
    /// insert" take it before and after and diff, rather than each writing
    /// their own recursion — three copies of this walk had already drifted
    /// into asking `self.tree` when they meant the focused LAYER.
    pub(crate) fn leaf_ids(&self, out: &mut Vec<u64>) {
        match self {
            Tile::Leaf { id, .. } => out.push(*id),
            Tile::Split { children, .. } => {
                for c in children {
                    c.leaf_ids(out);
                }
            }
        }
    }

    /// The node at `path`, read-only — the mirror of [`at_path_mut`], which
    /// stops short at a leaf the same way rather than indexing past it.
    pub(crate) fn at_path(&self, path: &[usize]) -> Option<&Tile> {
        let mut node = self;
        for &i in path {
            node = match node {
                Tile::Split { children, .. } => children.get(i)?,
                leaf => return Some(leaf),
            };
        }
        Some(node)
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
                // **THE WORKSPACE STRIP IS NOT SPATIAL.** The root's children
                // are the workspaces, and it is a stack; the moment tabbed
                // containers became navigable by direction, `l` from the
                // rightmost pane of workspace 1 walked into workspace 2. A
                // focus key that silently changes workspace is not a focus key.
                //
                // Only a stack AT THE ROOT is exempt, because only that one
                // holds workspaces — a tabbed container nested anywhere else is
                // an ordinary container whose tabs `l` should reach. A root that
                // is `Cols` keeps working exactly as it did.
                //
                // This held by accident before: `Stack` matched no direction, so
                // the ascent skipped every tabbed container including this one.
                // Making tabs navigable is what turned it into something that
                // has to be said.
                if depth == 0 && layout.orientation() == Orientation::Stack {
                    continue;
                }
                // NAV orientation, not layout orientation: a tabbed container
                // stacks its children on screen but still runs left-to-right,
                // so `l` reaches the next tab. See `nav_orientation`.
                if layout.nav_orientation() != dir.orientation() {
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

    /// Apply the normalization invariants, preserving the
    /// focused node's identity. Any root is exempt from flatten/empty-drop: it
    /// stays a `Split` even with 0 or 1 children.
    ///
    /// The WORKSPACE strip gets one more guarantee, and only it: its children
    /// are containers, kept as containers. See the `workspaces` field for what
    /// applying that to a float root did.
    pub fn normalize(&mut self) {
        let keep_focus = self.focused_leaf().map(Tile::id);
        let strip = self.is_workspace_root();
        if let Tile::Split {
            children,
            weights,
            focused,
            ..
        } = self
        {
            let before = children.len();
            let taken = std::mem::take(children);
            // The strip's children are WORKSPACES, and a workspace is a
            // container: not flattened away when it holds one pane, and wrapped
            // back into one if a file or an `add` left a bare leaf up here.
            // Everything that hangs on a container — a number for a title, a
            // theme override, `fixed` — needs a container to hang on.
            //
            // Any other root — a float — wants the ordinary invariants, so it
            // dissolves and does not wrap.
            let normed: Vec<Tile> = normalize_children(taken, !strip)
                .into_iter()
                .map(|c| if strip { as_workspace(c) } else { c })
                .collect();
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

    // --- mutation verbs (TileCmd) — each acts on the focused node, then
    //     normalizes; every one keeps the tree valid ---------------------

    /// Add a widget beside the focused leaf (or as the root's first child on a
    /// blank start); focus the new leaf.
    pub fn add_widget(&mut self, selected: Option<u64>, spec: WidgetSpec) {
        let new = leaf_of(spec);
        let new_id = new.id();
        // Into the container the operator SELECTED, like every other container
        // verb — `container_path` is the one resolver, and `add` was the verb
        // that did not use it. `focus parent` then `add` put the new pane beside
        // the focused one in ITS parent, not in the container that was selected,
        // so selecting a container and setting its layout before adding did not
        // do what it says: the layout that applied was the inner container's.
        //
        // With no selection this is the focused pane's parent, which is exactly
        // what it did before — the fallback `container_path` already has.
        let container = self.container_path(selected);
        let focus = self.focus_path();
        // Where the new pane goes INSIDE that container: after the child the
        // focus is in, so it lands next to what the operator was looking at
        // rather than at the end of a list they may not be able to see.
        let at = focus.get(container.len()).copied();
        let path = if container.is_empty() {
            Vec::new()
        } else {
            container
        };
        if path.is_empty() && at.is_none() {
            // A LEAF root becomes a split holding both. The tiling tree's root
            // is always a split, but a FLOAT's root is the pane it was made
            // from — and a float that could never hold a second pane was a
            // window manager missing half its job. Silently doing nothing was
            // the previous answer.
            if self.is_leaf_root() {
                self.split_root_with(SplitLayout::Cols, new);
                self.normalize();
                self.refocus_to_id(new_id);
                return;
            }
            if let Tile::Split {
                children,
                weights,
                focused,
                ..
            } = self
            {
                children.push(new);
                *weights = equal_weights(children.len());
                *focused = children.len() - 1;
            }
        } else {
            let parent = self.at_path_mut(&path);
            if let Tile::Split {
                children,
                weights,
                focused,
                ..
            } = parent
            {
                let idx = match at {
                    Some(i) => (i + 1).min(children.len()),
                    None => children.len(),
                };
                children.insert(idx, new);
                *weights = equal_weights(children.len());
                *focused = idx;
            }
        }
        self.normalize();
        self.refocus_to_id(new_id);
    }

    /// Wrap the focused leaf in a new split of `layout` = [focused, new];
    /// focus the new leaf. On a blank root this just adds the widget.
    pub fn wrap_split(&mut self, selected: Option<u64>, layout: SplitLayout, spec: WidgetSpec) {
        // The node the operator is ADDRESSING: the selected container, or the
        // focused pane when nothing is selected. `moving_path` already answers
        // exactly that question for `move`, and a split asks the same one — this
        // is i3's `focus parent` then `split`, which splits the parent.
        //
        // Not `container_path`, which falls back to the focused pane's PARENT.
        // With nothing selected that would wrap the parent instead of the pane,
        // which is not what splitting a window means.
        let path = self.moving_path(selected);
        if path.is_empty() {
            // Same as `add_widget` at a leaf root, but honouring the layout the
            // operator asked for — splitting a one-pane float rows-wise should
            // give rows.
            if self.is_leaf_root() {
                let new = leaf_of(spec);
                let new_id = new.id();
                self.split_root_with(layout, new);
                self.normalize();
                self.refocus_to_id(new_id);
                return;
            }
            self.add_widget(None, spec);
            return;
        }
        // Never nest deeper than the layout file can be read back at. A tree
        // past `MAX_DEPTH` serializes fine and then fails `serde_json`'s
        // recursion limit on load — where an unreadable file is indistinguishable
        // from a corrupt one, so the console would set the operator's workspace
        // aside as `tree.json.bad-<n>` and boot blank. Refusing the split keeps
        // the console unable to write a file it cannot read.
        if path.len() >= MAX_DEPTH {
            return;
        }
        let new = leaf_of(spec);
        let new_id = new.id();
        let slot = self.at_path_mut(&path);
        let taken = std::mem::replace(slot, Tile::leaf("__tmp"));
        *slot = Tile::split(layout, vec![taken, new]);
        if let Tile::Split { focused, .. } = slot {
            *focused = 1;
        }
        self.normalize();
        self.refocus_to_id(new_id);
    }

    /// Is this whole layer a single pane? True only for a float made from one
    /// pane — the tiling tree's root is always a split.
    fn is_leaf_root(&self) -> bool {
        matches!(self, Tile::Leaf { .. })
    }

    /// Replace a leaf root with a split holding it and `new`.
    fn split_root_with(&mut self, layout: SplitLayout, new: Tile) {
        let taken = std::mem::replace(self, Tile::leaf("__tmp"));
        *self = Tile::split(layout, vec![taken, new]);
        if let Tile::Split { focused, .. } = self {
            *focused = 1;
        }
    }

    /// Close the focused leaf; normalize collapses the hole and focus lands on
    /// the nearest survivor. Returns false on a blank root (nothing to close).
    pub fn close_focused(&mut self) -> bool {
        let path = self.focus_path();
        if path.is_empty() {
            return false;
        }
        let idx = *path.last().expect("non-empty path");
        let parent = self.at_path_mut(&path[..path.len() - 1]);
        if let Tile::Split {
            children,
            weights,
            focused,
            ..
        } = parent
        {
            children.remove(idx);
            *weights = equal_weights(children.len());
            *focused = idx.min(children.len().saturating_sub(1));
        }
        self.normalize();
        true
    }

    /// Take the focused node OUT of the tree and hand it back.
    ///
    /// The extraction half of floating: a pane leaves the tiling layer and the
    /// caller owns it. Same bookkeeping as [`close_focused`](Self::close_focused)
    /// — weights re-equalised, focus moved to a surviving sibling — except the
    /// node is returned rather than dropped, so the widget it names keeps its
    /// identity and its instance survives the move.
    ///
    /// `None` at the root: the root split is the tiling layer itself, and
    /// floating it would leave nothing to float over.
    pub fn take_focused(&mut self, selected: Option<u64>) -> Option<Tile> {
        // The node the operator is ADDRESSING — the selected container, or the
        // focused pane when nothing is selected. `moving_path` is the same
        // resolver `move` and `split` use.
        //
        // It used to be `focus_path`, which is always a LEAF. So `focus parent`
        // then `float` took one pane OUT of the container that was selected and
        // floated that, leaving the container behind with a hole in it — and
        // toggling back put a pane, not the container, somewhere else again.
        // i3 floats whatever is focused, container included.
        let path = self.moving_path(selected);
        if path.is_empty() {
            return None;
        }
        let idx = *path.last().expect("non-empty path");
        let parent = self.at_path_mut(&path[..path.len() - 1]);
        let taken = if let Tile::Split {
            children,
            weights,
            focused,
            ..
        } = parent
        {
            if idx >= children.len() {
                return None;
            }
            let taken = children.remove(idx);
            *weights = equal_weights(children.len());
            *focused = idx.min(children.len().saturating_sub(1));
            taken
        } else {
            return None;
        };
        self.normalize();
        Some(taken)
    }

    /// Put a node back into the tiling layer, beside the focused pane.
    ///
    /// The return half. It lands where a new widget would — the operator's
    /// attention is already there, and a pane that reappeared somewhere else in
    /// the layout would have to be hunted for.
    /// Put `node` back into container `id` at `index`, or hand it back if that
    /// container is gone.
    ///
    /// Returns `None` on success and `Some(node)` when there was nowhere to put
    /// it — the caller still owns the tile and must place it somewhere, which is
    /// what makes "the container closed while it was floating" impossible to
    /// silently drop.
    ///
    /// The index is CLAMPED rather than refused: a container that lost panes
    /// while this one was away still has a last position, and "as close to where
    /// it was as still exists" is what an operator means.
    pub fn insert_into(&mut self, id: u64, index: usize, node: Tile) -> Option<Tile> {
        let Some(path) = self.path_of(id) else {
            return Some(node);
        };
        let target = self.at_path_mut(&path);
        let Tile::Split {
            children,
            weights,
            focused,
            ..
        } = target
        else {
            return Some(node);
        };
        let at = index.min(children.len());
        children.insert(at, node);
        *weights = equal_weights(children.len());
        *focused = at;
        self.normalize();
        None
    }

    /// The container a float would come OUT of, and the index it sits at.
    ///
    /// The same node `take_focused` will take — `moving_path` — so the position
    /// recorded is the position vacated. Asking any other way is how a restore
    /// puts a pane back somewhere it never was.
    pub(crate) fn home_of(&self, selected: Option<u64>) -> Option<super::tiling::Home> {
        let path = self.moving_path(selected);
        let index = *path.last()?;
        let parent = self.at_path(&path[..path.len() - 1])?;
        let Tile::Split { children, .. } = parent else {
            return None;
        };
        // The pane BEFORE it, or the one after when it is first. Either is a
        // node that outlives the container: flattening promotes a survivor and
        // it keeps its id.
        let (sibling, after) = match index.checked_sub(1) {
            Some(prev) => (children.get(prev).map(Tile::id), true),
            None => (children.get(index + 1).map(Tile::id), false),
        };
        Some(super::tiling::Home {
            sibling,
            after,
            container: parent.id(),
            index,
        })
    }

    /// Put `node` immediately after (or before) the node with id `sibling`.
    ///
    /// Returns `Some(node)` when that sibling is no longer in the tree, so the
    /// caller still owns it — see [`insert_into`](Self::insert_into).
    pub fn insert_next_to(&mut self, sibling: u64, after: bool, node: Tile) -> Option<Tile> {
        let Some(path) = self.path_of(sibling) else {
            return Some(node);
        };
        let Some(&idx) = path.last() else {
            return Some(node); // the sibling IS the root
        };
        let parent = self.at_path_mut(&path[..path.len() - 1]);
        let Tile::Split {
            children,
            weights,
            focused,
            ..
        } = parent
        else {
            return Some(node);
        };
        let at = if after { idx + 1 } else { idx };
        let at = at.min(children.len());
        children.insert(at, node);
        *weights = equal_weights(children.len());
        *focused = at;
        self.normalize();
        None
    }

    /// The path of the node with this id, if it is still in the tree.
    pub fn path_of(&self, id: u64) -> Option<Vec<usize>> {
        fn walk(t: &Tile, id: u64, at: &mut Vec<usize>) -> bool {
            if t.id() == id {
                return true;
            }
            if let Tile::Split { children, .. } = t {
                for (i, c) in children.iter().enumerate() {
                    at.push(i);
                    if walk(c, id, at) {
                        return true;
                    }
                    at.pop();
                }
            }
            false
        }
        let mut at = Vec::new();
        walk(self, id, &mut at).then_some(at)
    }

    /// Append `node` to the container the focus is in.
    ///
    /// NOT "beside" — it pushes, and the name has been lying since it was
    /// written. Kept as the FALLBACK for a float whose home is gone; anything
    /// that means "next to the focused pane" wants `add_widget`, which inserts
    /// after it.
    pub fn insert_beside_focus(&mut self, node: Tile) {
        let path = self.focus_path();
        let target = if path.is_empty() {
            &mut *self
        } else {
            self.at_path_mut(&path[..path.len() - 1])
        };
        if let Tile::Split {
            children,
            weights,
            focused,
            ..
        } = target
        {
            children.push(node);
            *weights = equal_weights(children.len());
            *focused = children.len() - 1;
        }
        self.normalize();
    }

    /// Grow (`delta > 0`) or shrink the focused pane along `dir`, taking from a
    /// neighbour, clamped so no sibling underflows `MIN_PPT`.
    pub fn resize_focused(&mut self, dir: Dir, delta: i16) -> bool {
        let path = self.focus_path();
        for depth in (0..path.len()).rev() {
            let chosen = path[depth];
            let split = self.at_path_mut(&path[..depth]);
            if let Tile::Split {
                layout,
                children,
                weights,
                ..
            } = split
            {
                if layout.orientation() != dir.orientation() || children.len() < 2 {
                    continue;
                }
                let n = children.len();
                let floor = i32::from(MIN_PPT);
                let cur = i32::from(weights[chosen]);
                let others: Vec<usize> = (0..n).filter(|i| *i != chosen).collect();

                // EVERY sibling gives way, not just the next one along.
                //
                // The weight used to come out of ONE neighbour, which made a
                // resize depend on which side of the split you happened to be
                // on: growing the first of three panes shrank only the second,
                // and the third never moved however far you pushed. It also put
                // a hard ceiling on the gesture at whatever that single
                // neighbour could spare, so a pane beside a small one could not
                // grow past it even with room elsewhere in the row.
                //
                // Budgeting against ALL of them is what broke before: the
                // ceiling was computed over every sibling while the weight was
                // taken from one, so the pair's sum exceeded PPT, `.max(floor)`
                // broke the total, and `renormalize` scaled the row down past
                // MIN_PPT. The fix is not to budget narrowly — it is to take
                // from everyone you budgeted against, which is what happens
                // below. The sum is preserved exactly because the shares are
                // distributed by largest remainder rather than rounded
                // independently.
                let spare: i32 = others
                    .iter()
                    .map(|&i| (i32::from(weights[i]) - floor).max(0))
                    .sum();

                // The low bound is `floor` OR `cur`, whichever is smaller.
                //
                // `Ord::clamp` PANICS when its min exceeds its max, and it did:
                // `equal_weights(21)` gives every child 47, below `MIN_PPT`, so
                // a row with nothing to spare made the ceiling `cur` — 47 —
                // against a floor of 50, and one `alt-l` on a 21-pane split
                // took the whole console down. A loaded layout with a skewed
                // weight vector (`[990, 5, 5]`) did it with three panes.
                //
                // Taking the smaller also gets the SEMANTICS right for a pane
                // already under the floor: it may still grow into what the rest
                // can spare, but shrinking it further is refused rather than
                // snapping it UP to 50.
                let low = floor.min(cur);
                let want = crate::clamped(cur + i32::from(delta), low, cur + spare);
                let diff = want - cur;
                if diff == 0 {
                    return true;
                }
                weights[chosen] = want as u16;

                // GROWING takes from each sibling in proportion to what it can
                // spare, so a pane already at the floor gives nothing and one
                // with room gives most. SHRINKING hands the weight back in
                // proportion to what each already has, which keeps the rest of
                // the row's relative shape intact.
                let basis: Vec<i32> = others
                    .iter()
                    .map(|&i| {
                        if diff > 0 {
                            (i32::from(weights[i]) - floor).max(0)
                        } else {
                            i32::from(weights[i]).max(1)
                        }
                    })
                    .collect();
                let total: i32 = basis.iter().sum();
                let mag = diff.abs();
                let mut shares = vec![0i32; others.len()];
                if total > 0 {
                    let mut dealt = 0;
                    for (k, b) in basis.iter().enumerate() {
                        shares[k] = mag * b / total;
                        dealt += shares[k];
                    }
                    // LARGEST REMAINDER for what integer division dropped.
                    // Rounding each share on its own is what lets a row stop
                    // summing to PPT — a pixel here is a column of terminal
                    // that belongs to somebody.
                    let mut order: Vec<usize> = (0..others.len()).collect();
                    order.sort_by_key(|&k| std::cmp::Reverse(mag * basis[k] % total));
                    let mut left = mag - dealt;
                    for &k in &order {
                        if left == 0 {
                            break;
                        }
                        shares[k] += 1;
                        left -= 1;
                    }
                }
                let sign = if diff > 0 { 1 } else { -1 };
                for (k, &i) in others.iter().enumerate() {
                    weights[i] = (i32::from(weights[i]) - sign * shares[k]) as u16;
                }
                return true;
            }
        }
        false
    }

    /// Reset the focused pane's parent split to equal weights.
    pub fn equalize_focused(&mut self) -> bool {
        let path = self.focus_path();
        if path.is_empty() {
            return false;
        }
        let parent = self.at_path_mut(&path[..path.len() - 1]);
        if let Tile::Split {
            children, weights, ..
        } = parent
        {
            *weights = equal_weights(children.len());
            return true;
        }
        false
    }

    /// The layout of the container a layout command acts on.
    pub fn parent_layout(&self, selected: Option<u64>) -> Option<SplitLayout> {
        match self.container_at(selected)? {
            Tile::Split { layout, .. } => Some(*layout),
            Tile::Leaf { .. } => None,
        }
    }

    /// The id of the container a command acts on.
    pub fn parent_container_id(&self, selected: Option<u64>) -> Option<u64> {
        match self.container_at(selected)? {
            Tile::Split { id, .. } => Some(*id),
            Tile::Leaf { .. } => None,
        }
    }

    /// Pin or unpin the focused node's CONTAINER — its parent split.
    ///
    /// Here rather than in the app for the same reason `set_parent_layout` is:
    /// the path arithmetic that finds a node's parent belongs in one place, and
    /// a second copy is how the two come to disagree about which container is
    /// "this" one.
    pub fn set_parent_fixed(&mut self, selected: Option<u64>, on: bool) -> bool {
        self.container_at_mut(selected).set_fixed(on)
    }

    /// Whether the acting container refuses layout changes.
    pub fn parent_is_fixed(&self, selected: Option<u64>) -> bool {
        self.container_at(selected).is_some_and(Tile::is_fixed)
    }

    /// Toggle the focused node's parent between the two SPLIT orientations —
    /// i3's `layout toggle split`.
    ///
    /// Rows becomes Cols and back. From a TABBED or STACKED parent it lands on
    /// Cols, which is i3's behaviour and the useful one: the command's job is to
    /// get you into a split, and a key that silently did nothing on a tabbed
    /// container would read as broken. `Ctrl-w b` gets you back.
    pub fn toggle_parent_split(&mut self, selected: Option<u64>) -> bool {
        if self.parent_is_fixed(selected) {
            return false;
        }
        match self.parent_layout(selected) {
            Some(SplitLayout::Rows) => self.set_parent_layout(selected, SplitLayout::Cols),
            Some(SplitLayout::Cols) => self.set_parent_layout(selected, SplitLayout::Rows),
            Some(SplitLayout::Tabbed | SplitLayout::Stacked) => {
                self.set_parent_layout(selected, SplitLayout::Cols)
            }
            None => false,
        }
    }

    /// Change the focused pane's parent split layout (Rows↔Cols↔Tabbed↔Stacked).
    pub fn set_parent_layout(&mut self, selected: Option<u64>, layout: SplitLayout) -> bool {
        let changed = {
            let target = self.container_at_mut(selected);
            // A FIXED container refuses. The workspace strip is the case that
            // matters: it is always tabs, and a stray layout key turning it
            // into a column split would rearrange the whole console rather
            // than the pane the operator was looking at.
            if target.is_fixed() {
                return false;
            }
            if let Tile::Split { layout: l, .. } = target {
                *l = layout;
                true
            } else {
                false
            }
        };
        if changed {
            self.normalize();
        }
        changed
    }

    /// The path of the node a MOVE acts on: the selected container, or the
    /// focused pane when there is no selection.
    ///
    /// Not `container_path`, which answers a different question — it falls back
    /// to the pane's PARENT, because that is the container a layout command
    /// acts on. A move with nothing selected moves the pane itself.
    fn moving_path(&self, selected: Option<u64>) -> Vec<usize> {
        if selected.is_some() {
            let c = self.container_path(selected);
            if self.at_path(&c).map(Tile::id) == selected {
                return c;
            }
        }
        self.focus_path()
    }

    /// Move the selected node one step in `dir` — i3's `move <direction>`.
    ///
    /// Walk up to the nearest ancestor whose orientation matches the direction,
    /// then look at the sibling that way:
    ///
    /// * a PANE — swap with it, staying at this depth;
    /// * a CONTAINER — go INTO it, one level deeper, landing at the near edge;
    /// * nothing (we are at the edge) — come OUT of this ancestor, one level
    ///   shallower, landing beside it in its own parent.
    ///
    /// The last two are what let a layout be rearranged at all. Swapping alone
    /// could only ever permute a container's children, so a pane could never
    /// join the column beside it or leave the one it was in — the only way out
    /// was to close the pane and add it again somewhere else, losing whatever
    /// state the widget held.
    ///
    /// Promotion stops at the layer's root: a pane pushed past the edge of a
    /// workspace would become a sibling of the workspaces, which is not a place
    /// a pane can be.
    pub fn move_focused(&mut self, selected: Option<u64>, dir: Dir) -> bool {
        let node_path = self.moving_path(selected);
        if node_path.is_empty() {
            return false;
        }
        // Follow the MOVED node afterwards, by the pane inside it — a container
        // that arrived somewhere the operator cannot see is a container they
        // have lost.
        let keep = self
            .at_path(&node_path)
            .and_then(Tile::focused_leaf)
            .map(Tile::id);

        for depth in (0..node_path.len()).rev() {
            let idx = node_path[depth];
            let ancestor = node_path[..depth].to_vec();
            let (matches, len) = match self.at_path(&ancestor) {
                Some(Tile::Split {
                    layout, children, ..
                }) => (layout.orientation() == dir.orientation(), children.len()),
                _ => continue,
            };
            // An ancestor with ONE child is walked past even when its
            // orientation matches, as i3 does: it has no sibling to move
            // relative to, so stopping there would consume the move on a step
            // that rearranged nothing.
            //
            // DEFENSIVE, not a fix — no test bites it, and that is worth
            // saying rather than leaving a reader to assume it is load-bearing.
            // `normalize` dissolves every single-child container except a
            // workspace, and promoting out of a workspace is already refused
            // because the strip above it is fixed. So both paths reach the same
            // place today. It is here because it is what the direction MEANS,
            // and the two reasons it is currently unreachable are somebody
            // else's invariants rather than this function's.
            if !matches || len < 2 {
                continue;
            }
            let neighbour = if dir.forward() {
                (idx + 1 < len).then_some(idx + 1)
            } else {
                idx.checked_sub(1)
            };
            // Is this ancestor the node's OWN parent? If it is higher up, the
            // node is inside one of its children rather than beside them, and
            // i3's answer is to bring the node OUT to this level, beside the
            // subtree it was in — not to drag that whole subtree along. Moving
            // right out of a column should take the pane, not the column.
            if depth + 1 != node_path.len() {
                let at = if dir.forward() { idx + 1 } else { idx };
                let last = node_path.len() - 1;
                let parent = node_path[..last].to_vec();
                let Some(node) = self.take_child(&parent, node_path[last]) else {
                    return false;
                };
                // The ancestor's own children are untouched by that removal —
                // the node came from deeper, and nothing has normalized yet —
                // so `idx` still names the subtree it came out of.
                self.put_child(&ancestor, at, node);
                self.settle(keep);
                return true;
            }
            match neighbour {
                Some(n) => {
                    let into = matches!(self.at_path(&ancestor), Some(Tile::Split { children, .. })
                        if matches!(children[n], Tile::Split { .. }));
                    let node = self.take_child(&ancestor, idx);
                    let Some(node) = node else { return false };
                    if into {
                        // Descend. After removing `idx`, a neighbour that was
                        // ahead of it has shifted back by one.
                        let n = if n > idx { n - 1 } else { n };
                        let mut target = ancestor.clone();
                        target.push(n);
                        // The NEAR edge: coming from the left you arrive at the
                        // container's left end.
                        let at = if dir.forward() {
                            0
                        } else {
                            self.child_count(&target)
                        };
                        self.put_child(&target, at, node);
                    } else {
                        let at = if dir.forward() { idx + 1 } else { idx - 1 };
                        self.put_child(&ancestor, at, node);
                    }
                    self.settle(keep);
                    return true;
                }
                None => {
                    // At the edge. Come out one level — unless this ancestor IS
                    // the layer's root, which has no outside.
                    if depth == 0 {
                        continue;
                    }
                    let parent = node_path[..depth - 1].to_vec();
                    // Nor into a FIXED root. In the tiling layer that is the
                    // workspace strip, whose children are workspaces: a pane
                    // pushed past the edge of its workspace would land beside
                    // them as a top-level pane, which is not a place a pane can
                    // be. A float's own root is not fixed, so a pane can still
                    // come out to the top of the float it is in.
                    if parent.is_empty() && self.is_fixed() {
                        continue;
                    }
                    let a_idx = node_path[depth - 1];
                    let Some(node) = self.take_child(&ancestor, idx) else {
                        return false;
                    };
                    let at = if dir.forward() { a_idx + 1 } else { a_idx };
                    self.put_child(&parent, at, node);
                    self.settle(keep);
                    return true;
                }
            }
        }
        // NOTHING above matches the direction: every ancestor is the wrong
        // orientation, so there is no existing container this move could
        // happen in. i3 makes one — moving `up` in a workspace that is all
        // columns turns the workspace vertical and puts the container on top —
        // and refusing instead left `move up` doing nothing at all in the most
        // ordinary layout there is.
        self.reorient(node_path, dir, keep)
    }

    /// Re-orient the outermost container the node may restructure, and move the
    /// node to the near end of it.
    ///
    /// The old arrangement is wrapped in a split of its OWN layout first, so
    /// the panes that were beside each other stay beside each other — only the
    /// moved one comes out. `normalize` drops that wrapper when nothing is left
    /// in it, which is what makes the one-pane case collapse to a plain
    /// re-orientation rather than a split holding a single child.
    ///
    /// The target is the shallowest ancestor that is NOT fixed: the workspace
    /// in the tiling layer, whose strip above it is pinned and not the
    /// operator's to re-orient, and the root itself inside a float.
    fn reorient(&mut self, node_path: Vec<usize>, dir: Dir, keep: Option<u64>) -> bool {
        let target: Vec<usize> = if self.is_fixed() {
            match node_path.first() {
                Some(i) => vec![*i],
                None => return false,
            }
        } else {
            Vec::new()
        };
        // The node must be strictly inside the target, or there is nothing to
        // take it out of.
        if node_path.len() <= target.len() {
            return false;
        }
        let Some(Tile::Split { layout, fixed, .. }) = self.at_path(&target) else {
            return false;
        };
        // A PINNED container refuses, like every other layout change. Only the
        // root's flag was tested — enough to protect the strip, and the doc
        // above claimed the target was "the shallowest ancestor that is NOT
        // fixed" while nothing checked the target's own flag. So `:fixed` on a
        // workspace refused `alt-e` and `layout tabbed` and then let `move
        // down` rewrite the same container to rows, silently.
        if *fixed {
            return false;
        }
        let was = *layout;
        if was == dir.layout() {
            // Already this orientation — the walk would have found it. Refuse
            // rather than wrap a container in a copy of itself.
            return false;
        }

        let last = node_path.len() - 1;
        let Some(node) = self.take_child(&node_path[..last], node_path[last]) else {
            return false;
        };
        let Some(Tile::Split {
            layout,
            children,
            weights,
            focused,
            ..
        }) = self.at_path_mut(&target).into()
        else {
            return false;
        };
        let rest = std::mem::take(children);
        let keeper = Tile::split(was, rest);
        *layout = dir.layout();
        // The near end: moving down puts it at the bottom, up at the top.
        *children = if dir.forward() {
            vec![keeper, node]
        } else {
            vec![node, keeper]
        };
        *weights = equal_weights(children.len());
        *focused = usize::from(dir.forward());
        self.settle(keep);
        true
    }

    /// Take child `idx` out of the split at `path`, re-equalising what is left.
    fn take_child(&mut self, path: &[usize], idx: usize) -> Option<Tile> {
        let Tile::Split {
            children,
            weights,
            focused,
            ..
        } = self.at_path_mut(path)
        else {
            return None;
        };
        if idx >= children.len() {
            return None;
        }
        let out = children.remove(idx);
        *weights = equal_weights(children.len());
        *focused = idx.min(children.len().saturating_sub(1));
        Some(out)
    }

    /// Put `node` into the split at `path` at `at`, focusing it there.
    fn put_child(&mut self, path: &[usize], at: usize, node: Tile) {
        let Tile::Split {
            children,
            weights,
            focused,
            ..
        } = self.at_path_mut(path)
        else {
            return;
        };
        let at = at.min(children.len());
        children.insert(at, node);
        *weights = equal_weights(children.len());
        *focused = at;
    }

    /// How many children the split at `path` has.
    fn child_count(&self, path: &[usize]) -> usize {
        match self.at_path(path) {
            Some(Tile::Split { children, .. }) => children.len(),
            _ => 0,
        }
    }

    /// Normalize and put the focus back on the pane that moved.
    fn settle(&mut self, keep: Option<u64>) {
        self.normalize();
        if let Some(id) = keep {
            self.focus_leaf(id);
        }
    }
}

fn leaf_of(spec: WidgetSpec) -> Tile {
    Tile::Leaf {
        id: fresh_id(),
        name: None,
        widget: spec,
    }
}

/// Hand a departing container's config down to a node that was inheriting it.
///
/// Called wherever normalize DELETES a container — the flatten arm and the
/// merge arm. Both used to drop everything the container carried except its
/// name, which was fine while a container carried nothing else; now it carries
/// an override its children were already rendering with.
///
/// The heir's own keys win: it was overriding its parent before, and a parent
/// disappearing should not promote the parent's opinion over the child's.
fn bequeath(config: &BTreeMap<String, Value>, heir: &mut Tile) {
    if config.is_empty() {
        return;
    }
    let slot = match heir {
        Tile::Split { config, .. } => config,
        // A leaf's config is its WIDGET's — different keyspace entirely, and
        // merging a container's `theme` into it would hand the widget a key it
        // has no idea what to do with. A leaf under a vanishing container just
        // inherits from whatever the container's parent was.
        Tile::Leaf { .. } => return,
    };
    for (k, v) in config {
        slot.entry(k.clone()).or_insert_with(|| v.clone());
    }
}

/// Normalize a non-root subtree; `None` means "remove me" (invariant 2).
///
/// `dissolve` is false for the ROOT's children — the workspaces. A workspace
/// with one pane left in it is still a workspace: dissolving it would replace
/// the container with that pane, and with it goes everything the container
/// carried that the pane cannot hold — its theme override, its `fixed` flag,
/// and its identity as the thing `Alt+3` reaches. An EMPTY workspace is still
/// removed; that is a different invariant and it still holds.
fn normalize_child(tile: Tile, dissolve: bool) -> Option<Tile> {
    match tile {
        Tile::Leaf { .. } => Some(tile),
        Tile::Split {
            id,
            layout,
            name,
            hide_unless_permission,
            fixed,
            config,
            // A CHILD of a strip is a workspace, never a strip itself, so this
            // is false here — but it is carried rather than assumed, because
            // rebuilding a node with a field dropped is how `fixed` once got
            // silently reset on every normalize.
            workspaces,
            children,
            weights,
            focused,
        } => {
            let before = children.len();
            let normed = normalize_children(children, true);
            match normed.len() {
                0 => None, // invariant 2: empty split removed
                1 if dissolve => {
                    // invariant 1: flatten — transfer a tab name to the survivor.
                    let mut only = normed.into_iter().next().expect("len==1");
                    // And its CONFIG, which the survivor was inheriting a
                    // moment ago. Dropping it would make a container's theme
                    // vanish the instant its second pane closed — an override
                    // that survives only while you keep the layout you had is
                    // not one you can rely on. The survivor's own keys win.
                    bequeath(&config, &mut only);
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
                        fixed,
                        config,
                        workspaces,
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
fn normalize_children(children: Vec<Tile>, dissolve: bool) -> Vec<Tile> {
    let mut out: Vec<Tile> = Vec::new();
    for child in children {
        let Some(child) = normalize_child(child, dissolve) else {
            continue;
        };
        // Merge only UNNAMED same-orientation splits (a named split is a tab —
        // keep it; Stack orientation nests legally — keep it).
        if let Tile::Split {
            id,
            layout,
            name: None,
            hide_unless_permission,
            fixed,
            config,
            workspaces,
            children: grandkids,
            weights,
            focused,
        } = child
        {
            // A same-orientation split is NOT merged into its parent.
            //
            // It used to be, as a tidy-up: a nested `Cols` inside a `Cols` adds
            // a level that changes nothing about how the panes are laid out. But
            // it made `mod-s`/`mod-v` do something other than what they say.
            // Setting a container's layout to match its parent's DESTROYED the
            // container — `Cols[a Rows[b c]]` with the inner one set to columns
            // became `Cols[a b c]`, so the container the operator was addressing
            // was gone, along with its identity, its theme override, its `fixed`
            // flag and its weights, and its two panes were redistributed across
            // the whole row. A layout key that dissolves the thing it is aimed
            // at is not a layout key.
            //
            // i3 does not merge either: a container is removed when it has one
            // child or none, and that is what `normalize_child` still does. An
            // extra level the operator built on purpose is theirs to keep.
            // Put it back together from the pieces the match moved out —
            // NOT with `Tile::split`, which builds a FRESH split: equal
            // weights, focus 0, a new id and no permission hint. The child
            // was already normalized (weights renormalized, focus clamped)
            // and then thrown away, so every nested resize was lost on the
            // next add/close/set-layout and again on every restart.
            out.push(Tile::Split {
                id,
                layout,
                name: None,
                hide_unless_permission,
                fixed,
                config,
                workspaces,
                children: grandkids,
                weights,
                focused,
            });
            continue;
        }
        out.push(child);
    }
    out
}

/// A root child, as a container.
///
/// A workspace's title is its number and its name defaults to EMPTY, so the
/// wrapper takes no name from the pane it wraps: a pane called `monitor` sitting
/// at the top level used to make workspace 1 read "1 MONITOR", which named the
/// workspace after whatever happened to be in it.
fn as_workspace(t: Tile) -> Tile {
    match t {
        Tile::Split { .. } => t,
        leaf => Tile::split(SplitLayout::Cols, vec![leaf]),
    }
}

/// Equal ppt weights summing to `PPT`, remainder on the first children.
pub(crate) fn equal_weights(n: usize) -> Vec<u16> {
    if n == 0 {
        return Vec::new();
    }
    // In usize, not u16: a split with 65536 children made `n as u16` wrap to
    // zero and this divided by it — a panic inside `load`, before the console
    // could draw anything, on a file only hand-editing could produce but which
    // nothing then set aside. Past PPT children the base is 0 and the first PPT
    // of them carry the whole width; the sum still comes to PPT, which is all
    // the layout requires.
    let base = (usize::from(PPT) / n) as u16;
    let rem = usize::from(PPT) - usize::from(base) * n;
    (0..n).map(|i| base + u16::from(i < rem)).collect()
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

    /// A split with more children than `u16` can count does not panic.
    ///
    /// Regression: `n as u16` wrapped to zero at 65536 and the divide went with
    /// it — a panic inside `load`, before the console could draw anything, on a
    /// file nothing would then set aside. Only hand-editing or a generator
    /// produces such a tree, but the failure was total.
    #[test]
    fn weights_survive_a_child_count_past_u16() {
        for n in [1usize, 3, 1000, 1001, 65535, 65536, 70000] {
            let w = equal_weights(n);
            assert_eq!(w.len(), n, "one weight per child at n={n}");
            let sum: u32 = w.iter().map(|x| u32::from(*x)).sum();
            assert_eq!(sum, u32::from(PPT), "they still sum to PPT at n={n}");
        }
    }
    use super::*;

    fn split(layout: SplitLayout, children: Vec<Tile>) -> Tile {
        Tile::split(layout, children)
    }

    /// A root holding `inner` as its one workspace.
    ///
    /// `normalize` is defined as "call me on the root", and the root is the
    /// WORKSPACE strip: its children are exempt from being dissolved, because a
    /// workspace has to stay a container. So a test about how normalize treats
    /// an ordinary subtree has to put that subtree one level down — the same
    /// shape the console has.
    fn rooted(inner: Tile) -> Tile {
        // PINNED, as `App::new` pins it. The strip being fixed is what stops a
        // pane being promoted out of its workspace, so a helper that left it
        // dynamic would be a different shape from the console in the one way
        // these tests care about.
        let mut t = Tile::split(SplitLayout::Tabbed, vec![inner]);
        t.set_fixed(true);
        // And MARKED as the strip, as `App::new` marks it. This is what makes
        // its children workspaces; without it these tests would be exercising a
        // float layer's invariants while claiming to be about workspaces.
        t.set_workspace_root(true);
        t
    }

    /// The one workspace of a `rooted` tree.
    fn workspace_of(t: &Tile) -> &Tile {
        match t {
            Tile::Split { children, .. } => &children[0],
            _ => panic!("a split"),
        }
    }

    /// Every invariant, checked recursively, by DEPTH — the exemptions differ.
    ///
    /// 0 is the workspace container: it stays a split with no children at all.
    /// 1 is a workspace: still dropped when empty ("empty containers are
    /// removed if not used"), but never flattened into its one pane — a
    /// workspace is a container, and its number, its theme override and its
    /// `fixed` flag have nowhere else to live.
    /// 2 and below: both invariants in full.
    fn check(t: &Tile, depth: usize) {
        let Tile::Split {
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
        if depth >= 1 {
            assert!(!children.is_empty(), "no empty non-root split (inv 2)");
        }
        if depth >= 2 {
            assert_ne!(
                children.len(),
                1,
                "no single-child split below a workspace (inv 1)"
            );
        }
        // Invariant 5 (no unmerged same-orientation split) is RETIRED: a
        // container whose layout matches its parent's is kept, because merging
        // it away made `mod-s`/`mod-v` dissolve the container they were aimed at
        // rather than set its layout. i3 does not merge either.
        for c in children {
            check(c, depth + 1);
        }
    }

    /// A top-level pane is WRAPPED into a workspace, and a workspace holding
    /// one pane is not dissolved back into it.
    ///
    /// Both halves matter. The wrap is the migration path — every layout file
    /// written before workspaces existed has bare panes at the top level, and
    /// they have to become containers or they cannot be numbered, themed or
    /// pinned. The exemption is what stops normalize from immediately undoing
    /// the wrap, which is what invariant 1 would otherwise do.
    /// Moving INTO a neighbouring container — i3's `move` when the sibling in
    /// that direction is a split rather than a window.
    #[test]
    fn moving_into_a_neighbouring_container_descends() {
        // ws[ Cols[ a, Rows[ b, c ] ] ] — push `a` right, into the Rows.
        let rows = split(SplitLayout::Rows, vec![Tile::leaf("b"), Tile::leaf("c")]);
        let mut t = rooted(split(SplitLayout::Cols, vec![Tile::leaf("a"), rows]));
        t.normalize();
        let a = match workspace_of(&t) {
            Tile::Split { children, .. } => children[0].id(),
            _ => unreachable!(),
        };
        t.focus_leaf(a);

        assert!(t.move_focused(None, Dir::Right), "it moved");
        // The Cols is left holding one child and is the workspace, so it stays;
        // `a` is now the FIRST child of the Rows — the near edge, since it
        // arrived from the left.
        let inner = match workspace_of(&t) {
            Tile::Split { children, .. } => &children[0],
            _ => unreachable!(),
        };
        match inner {
            Tile::Split {
                layout: SplitLayout::Rows,
                children,
                ..
            } => {
                assert_eq!(children.len(), 3, "it joined them: {children:?}");
                assert_eq!(children[0].id(), a, "at the near edge");
            }
            other => panic!("descended into the Rows: {other:?}"),
        }
        assert_eq!(
            t.focused_leaf().map(Tile::id),
            Some(a),
            "and the focus went with it"
        );
    }

    /// Moving OUT at the edge — i3's `move` when there is no sibling that way.
    #[test]
    fn moving_past_the_edge_promotes_one_level() {
        // ws[ Cols[ a, Rows[ b, c ] ] ] — push `b` up, out of the Rows.
        let rows = split(SplitLayout::Rows, vec![Tile::leaf("b"), Tile::leaf("c")]);
        let mut t = rooted(split(SplitLayout::Cols, vec![Tile::leaf("a"), rows]));
        t.normalize();
        let b = match workspace_of(&t) {
            Tile::Split { children, .. } => match &children[1] {
                Tile::Split { children, .. } => children[0].id(),
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };
        t.focus_leaf(b);

        assert!(t.move_focused(None, Dir::Up), "it moved");
        // Out of the Rows and into the Cols, ahead of it. The Rows is left with
        // one child and collapses, so the workspace is three columns.
        match workspace_of(&t) {
            Tile::Split {
                layout: SplitLayout::Cols,
                children,
                ..
            } => {
                assert_eq!(children.len(), 3, "promoted: {children:?}");
                assert_eq!(children[1].id(), b, "landing beside the container it left");
                assert!(children.iter().all(Tile::is_leaf));
            }
            other => panic!("still a Cols workspace: {other:?}"),
        }
        assert_eq!(t.focused_leaf().map(Tile::id), Some(b), "focus followed");
    }

    /// A pane cannot be pushed out of its WORKSPACE — past that edge it would
    /// become a sibling of the workspaces, which is not a place a pane can be.
    #[test]
    fn a_pane_cannot_be_promoted_out_of_its_workspace() {
        let mut t = rooted(split(
            SplitLayout::Cols,
            vec![Tile::leaf("a"), Tile::leaf("b")],
        ));
        t.normalize();
        let before = format!("{t:?}");
        // `a` is at the left edge of the workspace, and the workspace is the
        // outermost thing a pane can be in.
        assert!(!t.move_focused(None, Dir::Left), "refused");
        assert_eq!(format!("{t:?}"), before, "and nothing moved");
    }

    /// When the matching ancestor is NOT the node's own parent, the node comes
    /// OUT to that level beside the subtree it was in — it does not drag the
    /// subtree along.
    ///
    /// Moving right out of a column should take the pane, not the column. The
    /// old move swapped at the ancestor, so `move right` from inside a column
    /// picked up the whole column and put it down on the other side of its
    /// neighbour — every pane in it went somewhere the operator did not ask.
    #[test]
    fn a_pane_leaves_its_own_container_rather_than_dragging_it() {
        // ws[ Cols[ Rows[a, b], c ] ] — `a` moves right, out of the Rows.
        let rows = split(SplitLayout::Rows, vec![Tile::leaf("a"), Tile::leaf("b")]);
        let mut t = rooted(split(SplitLayout::Cols, vec![rows, Tile::leaf("c")]));
        t.normalize();
        let ((a, b_id), c) = match workspace_of(&t) {
            Tile::Split { children, .. } => (
                match &children[0] {
                    Tile::Split { children, .. } => (children[0].id(), children[1].id()),
                    _ => unreachable!(),
                },
                children[1].id(),
            ),
            _ => unreachable!(),
        };
        t.focus_leaf(a);

        assert!(t.move_focused(None, Dir::Right), "it moved");
        // `a` came out beside the Rows it was in; the Rows was left holding `b`
        // alone and collapsed into it.
        match workspace_of(&t) {
            Tile::Split { children, .. } => {
                let ids: Vec<u64> = children.iter().map(Tile::id).collect();
                assert_eq!(ids, vec![b_id, a, c], "b, a, c across: {children:?}");
            }
            other => panic!("a Cols workspace: {other:?}"),
        }
        assert_eq!(t.focused_leaf().map(Tile::id), Some(a), "focus followed");
    }

    /// With a container SELECTED, the move acts on the CONTAINER — which is a
    /// different move from the one the pane inside it would make.
    #[test]
    fn a_selected_container_moves_as_one() {
        // ws[ Cols[ Rows[a, b], c ] ], focus on `a`.
        let build = || {
            let rows = split(SplitLayout::Rows, vec![Tile::leaf("a"), Tile::leaf("b")]);
            let mut t = rooted(split(SplitLayout::Cols, vec![rows, Tile::leaf("c")]));
            t.normalize();
            let (rows_id, a) = match workspace_of(&t) {
                Tile::Split { children, .. } => (
                    children[0].id(),
                    match &children[0] {
                        Tile::Split { children, .. } => children[0].id(),
                        _ => unreachable!(),
                    },
                ),
                _ => unreachable!(),
            };
            t.focus_leaf(a);
            (t, rows_id, a)
        };

        // No selection: the PANE leaves the Rows (see the test above).
        let (mut pane_move, _, _) = build();
        assert!(pane_move.move_focused(None, Dir::Right));
        assert_eq!(
            workspace_of(&pane_move).pane_count(),
            3,
            "still three panes"
        );
        let flat = matches!(workspace_of(&pane_move), Tile::Split { children, .. }
            if children.iter().all(Tile::is_leaf));
        assert!(flat, "the Rows collapsed behind it");

        // Rows SELECTED: the container swaps with `c`, whole, and stays a
        // container.
        let (mut container_move, rows_id, _) = build();
        assert!(container_move.move_focused(Some(rows_id), Dir::Right));
        match workspace_of(&container_move) {
            Tile::Split { children, .. } => {
                assert_eq!(children.len(), 2, "two columns: {children:?}");
                assert_eq!(children[1].id(), rows_id, "the container moved past `c`");
                assert_eq!(children[1].pane_count(), 2, "carrying both its panes");
            }
            other => panic!("a split: {other:?}"),
        }
    }

    #[test]
    fn a_top_level_pane_becomes_a_workspace_and_stays_one() {
        // Built like `App::new` builds it: the STRIP, whose children are
        // workspaces. An unmarked root is a float layer, and a float does not
        // wrap its panes in anything.
        let mut t = split(
            SplitLayout::Tabbed,
            vec![Tile::leaf("a").named("mine"), Tile::leaf("b")],
        );
        t.set_workspace_root(true);
        t.normalize();
        let Tile::Split { children, .. } = &t else {
            panic!("a split")
        };
        assert_eq!(children.len(), 2, "still two workspaces");
        for (i, c) in children.iter().enumerate() {
            match c {
                Tile::Split { name, children, .. } => {
                    assert_eq!(
                        *name, None,
                        "workspace {i} is unnamed — its title is its number"
                    );
                    assert_eq!(children.len(), 1, "holding the pane it wrapped");
                    assert!(children[0].is_leaf());
                }
                other => panic!("workspace {i} is a container: {other:?}"),
            }
        }
        // The pane's own name is untouched — it was the PANE's, not the
        // workspace's, and moving it up would have named the workspace after
        // whatever happened to be in it.
        let inner = match &children[0] {
            Tile::Split { children, .. } => &children[0],
            _ => unreachable!(),
        };
        assert!(matches!(inner, Tile::Leaf { name: Some(n), .. } if n == "mine"));

        // Idempotent: a second pass neither wraps again nor unwraps.
        let before = format!("{t:?}");
        t.normalize();
        let after = format!("{t:?}");
        assert_eq!(before, after, "normalize settled");
    }

    /// An EMPTY workspace is still removed — the exemption is from being
    /// dissolved, not from being dropped.
    #[test]
    fn an_empty_workspace_is_removed() {
        let mut t = split(
            SplitLayout::Tabbed,
            vec![
                split(SplitLayout::Cols, vec![Tile::leaf("a")]),
                split(SplitLayout::Cols, vec![]),
                split(SplitLayout::Cols, vec![Tile::leaf("b")]),
            ],
        );
        t.normalize();
        let Tile::Split { children, .. } = &t else {
            panic!("a split")
        };
        assert_eq!(children.len(), 2, "the empty one is gone: {children:?}");
    }

    #[test]
    fn flatten_single_child_split() {
        // ws[ Cols[ Rows[ leaf ] ] ] → the workspace keeps its container, the
        // two single-child splits inside it collapse into the leaf.
        let mut t = rooted(split(
            SplitLayout::Cols,
            vec![split(SplitLayout::Rows, vec![Tile::leaf("a")])],
        ));
        t.normalize();
        check(&t, 0);
        match workspace_of(&t) {
            Tile::Split { children, .. } => {
                assert_eq!(children.len(), 1);
                assert!(children[0].is_leaf(), "both inner splits collapsed");
            }
            other => panic!("the workspace stays a container: {other:?}"),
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
        check(&t, 0);
        if let Tile::Split { children, .. } = &t {
            assert_eq!(children.len(), 2, "empty middle split removed");
        }
    }

    #[test]
    /// A same-orientation container is KEPT, not merged into its parent.
    ///
    /// It used to be merged, as a tidy-up: `Cols[a Cols[b c] d]` collapsed to
    /// `Cols[a b c d]`, which lays the panes out identically. But it made
    /// `mod-s`/`mod-v` do something other than what they say — setting a
    /// container's layout to match its parent's DESTROYED the container the
    /// operator was addressing, along with its identity, its theme override, its
    /// `fixed` flag and its weights, and redistributed its panes across the whole
    /// row. i3 does not merge either; a container goes away when it has one child
    /// or none, which `normalize_child` still does.
    fn a_same_orientation_container_is_not_merged_away() {
        let t = split(
            SplitLayout::Cols,
            vec![
                Tile::leaf("a"),
                split(SplitLayout::Cols, vec![Tile::leaf("b"), Tile::leaf("c")]),
                Tile::leaf("d"),
            ],
        );
        let mut t = rooted(t);
        t.normalize();
        check(&t, 0);
        let Tile::Split { children, .. } = workspace_of(&t) else {
            panic!("a split")
        };
        assert_eq!(children.len(), 3, "a, the container, d: {children:?}");
        assert!(!children[1].is_leaf(), "and it is still a container");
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
        check(&t, 0);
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
        check(&t, 0);
        assert_eq!(
            t.focused_leaf().map(Tile::id),
            Some(target_id),
            "focus follows the node, not the index"
        );
    }

    // --- mutation verbs ------------------------------------------------------

    fn kinds(t: &Tile) -> Vec<String> {
        match t {
            Tile::Leaf { widget, .. } => vec![widget.kind.clone()],
            Tile::Split { children, .. } => children.iter().flat_map(kinds).collect(),
        }
    }

    #[test]
    fn add_widget_on_blank_root_then_beside() {
        let mut t = Tile::root(); // empty Tabbed
        t.add_widget(None, WidgetSpec::new("bots"));
        check(&t, 0);
        assert_eq!(t.focused_leaf().map(focused_kind), Some("bots".to_string()));
        t.add_widget(None, WidgetSpec::new("flow"));
        check(&t, 0);
        assert_eq!(kinds(&t), vec!["bots", "flow"]);
        assert_eq!(t.focused_leaf().map(focused_kind), Some("flow".to_string()));
    }

    fn focused_kind(t: &Tile) -> String {
        match t {
            Tile::Leaf { widget, .. } => widget.kind.clone(),
            _ => String::new(),
        }
    }

    #[test]
    fn wrap_split_creates_a_split_and_focuses_new() {
        let mut t = split(SplitLayout::Tabbed, vec![Tile::leaf("bots")]);
        t.wrap_split(None, SplitLayout::Cols, WidgetSpec::new("runs"));
        check(&t, 0);
        assert_eq!(t.focused_leaf().map(focused_kind), Some("runs".to_string()));
        // the tab now holds a Cols split of [bots, runs]
        assert_eq!(kinds(&t), vec!["bots", "runs"]);
    }

    #[test]
    fn close_focused_removes_and_refocuses_survivor() {
        let mut t = split(
            SplitLayout::Cols,
            vec![Tile::leaf("a"), Tile::leaf("b"), Tile::leaf("c")],
        );
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 1; // focus b
        }
        assert!(t.close_focused());
        check(&t, 0);
        assert_eq!(kinds(&t), vec!["a", "c"]);
        // focus stays at index 1 → now 'c' (nearest survivor)
        assert_eq!(t.focused_leaf().map(focused_kind), Some("c".to_string()));
        // closing down to one leaf: root exemption keeps the split.
        assert!(t.close_focused());
        assert!(t.close_focused());
        assert!(!t.close_focused(), "blank root: nothing to close");
        check(&t, 0);
    }

    #[test]
    fn resize_shifts_weight_and_keeps_sum() {
        let mut t = split(SplitLayout::Cols, vec![Tile::leaf("a"), Tile::leaf("b")]);
        assert!(t.resize_focused(Dir::Right, 200)); // grow focused 'a'
        if let Tile::Split { weights, .. } = &t {
            assert_eq!(weights.iter().map(|&x| u32::from(x)).sum::<u32>(), 1000);
            assert!(weights[0] > weights[1], "focused pane grew");
        }
        // clamp: a huge shrink cannot underflow MIN_PPT.
        assert!(t.resize_focused(Dir::Right, -5000));
        if let Tile::Split { weights, .. } = &t {
            assert!(weights[0] >= MIN_PPT && weights[1] >= MIN_PPT);
            assert_eq!(weights.iter().map(|&x| u32::from(x)).sum::<u32>(), 1000);
        }
        // vertical resize is a no-op in a Cols split.
        assert!(!t.resize_focused(Dir::Down, 100));
    }

    /// A resize never inverts its own bounds — `clamp` panics when it does.
    ///
    /// Regression: with more than `PPT / MIN_PPT` children, `equal_weights`
    /// hands every one of them a weight BELOW the floor, so the ceiling (what
    /// the one neighbour can spare, which is nothing) sat under the floor and
    /// `Ord::clamp` asserted. One keypress on a busy workspace killed the
    /// console.
    #[test]
    fn a_resize_below_the_floor_refuses_rather_than_panicking() {
        for n in [3usize, 20, 21, 40] {
            let kids: Vec<Tile> = (0..n).map(|i| Tile::leaf(format!("w{i}"))).collect();
            let mut t = Tile::split(SplitLayout::Cols, kids);
            for chosen in [0usize, n / 2, n - 1] {
                for delta in [-40i16, -1, 1, 40] {
                    for dir in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
                        if let Tile::Split { focused, .. } = &mut t {
                            *focused = chosen;
                        }
                        // The assertion is that this RETURNS.
                        let _ = t.resize_focused(dir, delta);
                        check(&t, 0); // and the weights still sum to PPT
                        let _ = (n, chosen, delta);
                    }
                }
            }
        }

        // And a hand-edited layout with a skewed vector does it with three.
        let mut t = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("a"), Tile::leaf("b"), Tile::leaf("c")],
        );
        if let Tile::Split {
            weights, focused, ..
        } = &mut t
        {
            *weights = vec![990, 5, 5];
            *focused = 1;
        }
        // Under the floor, a shrink is REFUSED rather than snapping the pane up
        // to the floor — which is what clamping to a floor above `cur` would
        // have done, had it not panicked first.
        let _ = t.resize_focused(Dir::Left, -20);
        if let Tile::Split { weights, .. } = &t {
            assert_eq!(weights[1], 5, "not snapped up to MIN_PPT");
            assert_eq!(weights[0], 990, "and nothing taken from the neighbour");
        }
    }

    /// **A resize moves EVERY sibling, in proportion to what each can spare.**
    ///
    /// It used to take the whole amount from one neighbour, which made the
    /// gesture depend on which side of the split you were on — growing the
    /// first of three panes shrank only the second, and the third never moved —
    /// and capped it at whatever that one neighbour had, however much room lay
    /// further along the row.
    ///
    /// The invariants are the part that broke last time this was attempted:
    /// budgeting against all siblings while taking from one let the pair's sum
    /// exceed PPT, and `renormalize` then scaled the row past MIN_PPT. So the
    /// sum and the floor are asserted here, not just the new behaviour.
    #[test]
    fn resize_spreads_across_every_sibling() {
        let mut t = split(
            SplitLayout::Cols,
            vec![Tile::leaf("a"), Tile::leaf("b"), Tile::leaf("c")],
        );
        // Squeeze the middle one down against its right neighbour first.
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 1;
        }
        assert!(t.resize_focused(Dir::Right, -250));
        // Now grow the FIRST one by more than its neighbour (b) can give.
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 0;
        }
        assert!(t.resize_focused(Dir::Right, 300));
        let Tile::Split { weights, .. } = &t else {
            panic!("a split")
        };
        assert_eq!(
            weights.iter().map(|&x| u32::from(x)).sum::<u32>(),
            u32::from(PPT),
            "the weights still sum to PPT: {weights:?}"
        );
        assert!(
            weights.iter().all(|&w| w >= MIN_PPT),
            "no sibling is squeezed below the floor: {weights:?}"
        );
        // BOTH siblings gave way, and the one with room to spare gave most:
        // `b` was squeezed near the floor and can only contribute a little.
        assert!(
            weights[1] < 83 && weights[2] < 583,
            "every sibling contributed, not just the neighbour: {weights:?}"
        );
        assert!(
            583 - u32::from(weights[2]) > 83 - u32::from(weights[1]),
            "and the one with more room gave more: {weights:?}"
        );
        // The grow DELIVERED in full — the old rule capped it at what the one
        // neighbour could spare, so asking for 300 next to a squeezed pane got
        // you a fraction of it with room going begging further along the row.
        assert_eq!(
            u32::from(weights[0]),
            759,
            "the full 300 landed, taken from the row rather than one pane: {weights:?}"
        );
    }

    #[test]
    fn equalize_resets_weights() {
        let mut t = split(SplitLayout::Cols, vec![Tile::leaf("a"), Tile::leaf("b")]);
        t.resize_focused(Dir::Right, 300);
        assert!(t.equalize_focused());
        if let Tile::Split { weights, .. } = &t {
            assert_eq!(weights, &vec![500, 500]);
        }
    }

    /// `Ctrl-w e` — i3's `layout toggle split`. The orientation swaps and swaps
    /// back, and it is never a dead key: from a tabbed or stacked container it
    /// lands in a split, which is what the command is for.
    #[test]
    fn toggling_the_split_swaps_orientation_and_always_lands_in_one() {
        // Inside a workspace: the container a pane's keys reach is the one it
        // is IN, which is the workspace or a split within it — never the strip.
        let mut t = rooted(split(
            SplitLayout::Cols,
            vec![Tile::leaf("a"), Tile::leaf("b")],
        ));
        t.normalize();
        assert_eq!(t.parent_layout(None), Some(SplitLayout::Cols));

        assert!(t.toggle_parent_split(None));
        assert_eq!(
            t.parent_layout(None),
            Some(SplitLayout::Rows),
            "cols → rows"
        );
        assert!(t.toggle_parent_split(None));
        assert_eq!(t.parent_layout(None), Some(SplitLayout::Cols), "and back");

        // Not a dead key on a tabbed or stacked container: the point of the
        // command is to get INTO a split, and one that silently did nothing
        // there would read as broken.
        for from in [SplitLayout::Tabbed, SplitLayout::Stacked] {
            let mut t = rooted(split(from, vec![Tile::leaf("a"), Tile::leaf("b")]));
            t.normalize();
            assert!(t.toggle_parent_split(None), "{from:?} toggles");
            assert_eq!(
                t.parent_layout(None),
                Some(SplitLayout::Cols),
                "from {from:?}"
            );
        }

        // The children are untouched — this changes how they are ARRANGED, not
        // what they are.
        let mut t = rooted(split(
            SplitLayout::Cols,
            vec![Tile::leaf("a"), Tile::leaf("b"), Tile::leaf("c")],
        ));
        t.normalize();
        t.toggle_parent_split(None);
        if let Tile::Split { children, .. } = workspace_of(&t) {
            assert_eq!(children.len(), 3);
        } else {
            panic!("still a split");
        }
    }

    #[test]
    fn set_parent_layout_changes_orientation() {
        let mut t = split(SplitLayout::Cols, vec![Tile::leaf("a"), Tile::leaf("b")]);
        assert!(t.set_parent_layout(None, SplitLayout::Rows));
        assert!(matches!(
            t,
            Tile::Split {
                layout: SplitLayout::Rows,
                ..
            }
        ));
        check(&t, 0);
    }

    #[test]
    fn move_focused_swaps_siblings() {
        let mut t = split(
            SplitLayout::Cols,
            vec![Tile::leaf("a"), Tile::leaf("b"), Tile::leaf("c")],
        );
        // focus 'a', move right → [b, a, c], focus follows to index 1
        assert!(t.move_focused(None, Dir::Right));
        check(&t, 0);
        assert_eq!(kinds(&t), vec!["b", "a", "c"]);
        assert_eq!(t.focused_leaf().map(focused_kind), Some("a".to_string()));
        // Up, in a Cols with nothing vertical above it, RE-ORIENTS rather than
        // doing nothing — see `a_move_with_no_matching_ancestor_reorients`.
        assert!(t.move_focused(None, Dir::Up));
        assert!(matches!(
            &t,
            Tile::Split {
                layout: SplitLayout::Rows,
                ..
            }
        ));
    }

    /// When no ancestor has the direction's orientation, the move RE-ORIENTS
    /// the outermost container it may restructure and lands at the near end.
    ///
    /// i3 does this, and refusing instead left `move up` doing nothing at all
    /// in the most ordinary layout there is — a workspace that is all columns.
    #[test]
    fn a_move_with_no_matching_ancestor_reorients() {
        // ws[ Cols[a, b, c] ] — `a` moves DOWN, so the workspace becomes rows
        // with `a` at the bottom and the other two still beside each other.
        let mut t = rooted(split(
            SplitLayout::Cols,
            vec![Tile::leaf("a"), Tile::leaf("b"), Tile::leaf("c")],
        ));
        t.normalize();
        let a = match workspace_of(&t) {
            Tile::Split { children, .. } => children[0].id(),
            _ => unreachable!(),
        };
        t.focus_leaf(a);

        assert!(t.move_focused(None, Dir::Down), "it moved");
        match workspace_of(&t) {
            Tile::Split {
                layout: SplitLayout::Rows,
                children,
                ..
            } => {
                assert_eq!(children.len(), 2, "the rest stayed together: {children:?}");
                assert_eq!(children[1].id(), a, "and `a` is at the bottom");
                // `b` and `c` are still side by side — only the moved pane came
                // out, the layout it left is intact.
                match &children[0] {
                    Tile::Split {
                        layout: SplitLayout::Cols,
                        children,
                        ..
                    } => assert_eq!(children.len(), 2),
                    other => panic!("the others kept their columns: {other:?}"),
                }
            }
            other => panic!("the workspace turned vertical: {other:?}"),
        }
        assert_eq!(t.focused_leaf().map(Tile::id), Some(a), "focus followed");
    }

    /// A move finds the level where the direction MEANS something, walking
    /// past the containers where it does not.
    ///
    /// Here the workspace holds a single child, so it has no sibling to offer;
    /// the Rows inside it is where `down` has a neighbour. (This passes with or
    /// without the explicit single-child guard in `move_focused` — the guard is
    /// documented there as defensive for exactly that reason.)
    #[test]
    fn a_single_child_ancestor_is_not_where_a_move_stops() {
        // ws[ Cols[ Rows[a, b] ] ] — the workspace holds ONE child. `a` moves
        // down: the Rows is the level where down means something.
        let inner = split(SplitLayout::Rows, vec![Tile::leaf("a"), Tile::leaf("b")]);
        let mut t = rooted(split(SplitLayout::Cols, vec![inner]));
        t.normalize();
        // The workspace is a Cols holding exactly ONE child, the Rows.
        let rows_of = |t: &Tile| match workspace_of(t) {
            Tile::Split {
                layout: SplitLayout::Cols,
                children,
                ..
            } => {
                assert_eq!(children.len(), 1, "the workspace has one child");
                match &children[0] {
                    Tile::Split {
                        layout: SplitLayout::Rows,
                        children,
                        ..
                    } => children.iter().map(Tile::id).collect::<Vec<u64>>(),
                    other => panic!("a Rows inside it: {other:?}"),
                }
            }
            other => panic!("a Cols workspace: {other:?}"),
        };
        let ids = rows_of(&t);
        let (a, b) = (ids[0], ids[1]);
        t.focus_leaf(a);

        assert!(t.move_focused(None, Dir::Down), "it moved");
        // Swapped WITHIN the rows — the Cols above has no sibling to offer, so
        // it is walked past rather than promoted out of or re-oriented.
        assert_eq!(rows_of(&t), vec![b, a], "swapped with its sibling");
    }

    /// With ONE pane there is nothing to keep together, so the wrapper collapses
    /// and the container is simply re-oriented.
    #[test]
    fn reorienting_a_single_pane_does_not_leave_a_wrapper() {
        let mut t = rooted(split(SplitLayout::Cols, vec![Tile::leaf("a")]));
        t.normalize();
        assert!(t.move_focused(None, Dir::Up), "it moved");
        match workspace_of(&t) {
            Tile::Split {
                layout: SplitLayout::Rows,
                children,
                ..
            } => {
                assert_eq!(children.len(), 1, "no empty wrapper left: {children:?}");
                assert!(children[0].is_leaf());
            }
            other => panic!("re-oriented, not wrapped: {other:?}"),
        }
    }

    /// A PINNED container refuses to be re-oriented, like every other layout
    /// change `:fixed` refuses.
    #[test]
    fn reorienting_refuses_a_fixed_container() {
        let mut t = rooted(split(
            SplitLayout::Cols,
            vec![Tile::leaf("a"), Tile::leaf("b")],
        ));
        t.normalize();
        assert!(t.set_parent_fixed(None, true), "pin the workspace");
        let before = format!("{t:?}");
        assert!(!t.move_focused(None, Dir::Down), "refused");
        assert_eq!(format!("{t:?}"), before, "and nothing was rewritten");

        // Unpinned, the same move works — so the refusal is the flag, not the
        // shape.
        assert!(t.set_parent_fixed(None, false));
        assert!(t.move_focused(None, Dir::Down));
    }

    /// The WORKSPACE STRIP is never re-oriented. It is pinned, and turning it
    /// into a column split would rearrange every workspace rather than the pane
    /// the operator was moving.
    #[test]
    fn reorienting_stops_below_the_workspace_strip() {
        let mut t = rooted(split(
            SplitLayout::Cols,
            vec![Tile::leaf("a"), Tile::leaf("b")],
        ));
        t.normalize();
        let strip = match &t {
            Tile::Split { layout, .. } => *layout,
            _ => unreachable!(),
        };
        assert!(t.move_focused(None, Dir::Down), "the workspace re-oriented");
        assert!(
            matches!(&t, Tile::Split { layout, .. } if *layout == strip),
            "and the strip did not"
        );
        assert!(t.is_fixed(), "still pinned");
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

    /// The tree cannot be nested deeper than the layout file can be read back.
    ///
    /// Past `serde_json`'s recursion limit the file writes fine and then fails
    /// to parse on the next launch, which `load` cannot tell from corruption —
    /// so an operator who kept splitting would find their workspace set aside
    /// as `tree.json.bad-1` and the console booted blank.
    #[test]
    fn splitting_stops_before_the_layout_file_becomes_unreadable() {
        let mut t = Tile::split(SplitLayout::Tabbed, vec![Tile::leaf("bots")]);
        // Alternate orientations so nothing merges — the deepest possible tree.
        for i in 0..(MAX_DEPTH * 2) {
            let layout = if i % 2 == 0 {
                SplitLayout::Cols
            } else {
                SplitLayout::Rows
            };
            t.wrap_split(None, layout, WidgetSpec::new("runs"));
        }
        let depth = t.focus_path().len();
        assert!(depth <= MAX_DEPTH, "nesting stopped at {depth}");
        // And what it wrote, it can read.
        let json = super::super::persist::to_json(&t);
        assert!(
            super::super::persist::from_json(&json).is_ok(),
            "the deepest tree the console can build still loads"
        );
    }

    /// A nested split keeps its weights, its active child and its permission
    /// hint through a normalize it does not merge.
    ///
    /// `normalize_children` used to reassemble the child with `Tile::split`,
    /// which builds a FRESH split — equal weights, focus 0, no hint — throwing
    /// away the one it had just normalized. So every nested resize was lost on
    /// the next add/close/set-layout AND on every restart (load normalizes),
    /// and the tab an unnamed nested Tabbed split was on reset to the first.
    /// A container that normalize DELETES hands its config to whoever inherits
    /// its place.
    ///
    /// Both deletion paths: the flatten (one child left) and the merge (an
    /// unnamed same-orientation split absorbed into its parent). Either used to
    /// drop everything but the name, so a workspace's tint vanished the moment
    /// its second pane closed.
    #[test]
    fn a_vanishing_container_hands_its_config_down() {
        let tint = || serde_json::json!({"accent": "#ff00ff"});

        // FLATTEN: an inner container with one child is replaced by that child.
        let mut inner = Tile::split(
            SplitLayout::Rows,
            vec![Tile::split(
                SplitLayout::Cols,
                vec![Tile::leaf("a"), Tile::leaf("b")],
            )],
        );
        if let Tile::Split { config, .. } = &mut inner {
            config.insert("theme".into(), tint());
        }
        let mut root = rooted(Tile::split(
            SplitLayout::Tabbed,
            vec![inner, Tile::leaf("z")],
        ));
        root.normalize();
        let heir = match workspace_of(&root) {
            Tile::Split { children, .. } => &children[0],
            other => panic!("a split: {other:?}"),
        };
        assert_eq!(
            heir.container_config().and_then(|c| c.get("theme")),
            Some(&tint()),
            "the survivor carries what it was already rendering with"
        );

        // A container that is NOT dissolved keeps its own tint, and its
        // children go on inheriting it. Merging same-orientation splits used to
        // be the other way a container vanished; it is retired, so this is the
        // shape that matters now.
        let mut kept = Tile::split(
            SplitLayout::Cols,
            vec![
                Tile::split(SplitLayout::Rows, vec![Tile::leaf("a"), Tile::leaf("b")]),
                Tile::split(SplitLayout::Rows, vec![Tile::leaf("c"), Tile::leaf("d")]),
            ],
        );
        if let Tile::Split { config, .. } = &mut kept {
            config.insert("theme".into(), tint());
        }
        let mut root = rooted(Tile::split(SplitLayout::Cols, vec![kept, Tile::leaf("z")]));
        root.normalize();
        let kids = match workspace_of(&root) {
            Tile::Split { children, .. } => children,
            other => panic!("a split: {other:?}"),
        };
        assert_eq!(
            kids[0].container_config().and_then(|c| c.get("theme")),
            Some(&tint()),
            "the container is still there, still tinted: {kids:?}"
        );
    }

    /// An heir's OWN config wins over the one it inherits — it was overriding
    /// its parent a moment ago, and the parent going away is not a promotion.
    #[test]
    fn an_heir_keeps_its_own_keys() {
        let mut child = Tile::split(SplitLayout::Cols, vec![Tile::leaf("a"), Tile::leaf("b")]);
        if let Tile::Split { config, .. } = &mut child {
            config.insert("theme".into(), serde_json::json!({"accent": "#00ff00"}));
        }
        let mut parent = Tile::split(SplitLayout::Rows, vec![child]);
        if let Tile::Split { config, .. } = &mut parent {
            config.insert("theme".into(), serde_json::json!({"accent": "#ff00ff"}));
            config.insert("other".into(), serde_json::json!(1));
        }
        let mut root = rooted(Tile::split(
            SplitLayout::Tabbed,
            vec![parent, Tile::leaf("z")],
        ));
        root.normalize();
        let heir = match workspace_of(&root) {
            Tile::Split { children, .. } => &children[0],
            other => panic!("a split: {other:?}"),
        };
        let cfg = heir.container_config().expect("a container");
        assert_eq!(
            cfg.get("theme"),
            Some(&serde_json::json!({"accent": "#00ff00"})),
            "its own key held"
        );
        assert_eq!(
            cfg.get("other"),
            Some(&serde_json::json!(1)),
            "and a key it did not have was inherited"
        );
    }

    #[test]
    fn normalize_keeps_a_nested_split_it_does_not_merge() {
        let inner = Tile::split_full(SplitParts {
            layout: SplitLayout::Rows,
            name: None,
            hide_unless_permission: Some("admin".into()),
            fixed: false,
            config: BTreeMap::new(),
            children: vec![Tile::leaf("a"), Tile::leaf("b")],
            weights: vec![800, 200],
            focused: 1,
        });
        let inner_leaf = match &inner {
            Tile::Split { children, .. } => children[1].id(),
            _ => unreachable!(),
        };
        // Cols over [leaf, Rows[..]] — different orientation, so no merge.
        let mut root = rooted(Tile::split(SplitLayout::Cols, vec![Tile::leaf("x"), inner]));
        root.focus_leaf(inner_leaf);
        root.normalize();

        let Tile::Split { children, .. } = workspace_of(&root) else {
            panic!("a split")
        };
        match &children[1] {
            Tile::Split {
                weights,
                focused,
                hide_unless_permission,
                ..
            } => {
                assert_eq!(weights, &vec![800, 200], "the operator's resize survives");
                assert_eq!(*focused, 1, "the active child survives");
                assert_eq!(hide_unless_permission.as_deref(), Some("admin"));
            }
            other => panic!("the nested split survives as a split: {other:?}"),
        }
        // And a SAME-orientation unnamed split is kept too. It used to be
        // merged into its parent as a tidy-up, which is what made `mod-v` on a
        // `Rows` inside a `Cols` destroy the container instead of setting its
        // layout.
        let mut same = rooted(Tile::split(
            SplitLayout::Cols,
            vec![
                Tile::leaf("x"),
                Tile::split(SplitLayout::Cols, vec![Tile::leaf("a"), Tile::leaf("b")]),
            ],
        ));
        same.normalize();
        let Tile::Split { children, .. } = workspace_of(&same) else {
            panic!("a split")
        };
        assert_eq!(children.len(), 2, "the container survives: {children:?}");
        assert!(!children[1].is_leaf(), "as a split: {children:?}");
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
            check(&root, 0);
            // idempotence: a second normalize changes nothing structurally.
            let mut again = root.clone();
            again.normalize();
            check(&again, 0);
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
