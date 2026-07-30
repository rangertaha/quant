//! Rendering the Tile tree — a pure function of the tree.
//!
//! Walk the tree each frame: `Rows`/`Cols` divide the Rect by ppt weights;
//! `Tabbed` draws a one-line strip of titles and `Stacked` one title per row,
//! both giving the body to the focused child; leaves draw a bordered box
//! (accent border when focused). A Rect below a pane's minimum shows a "too
//! small" cell instead of corrupting content. Pane *content* is still to come —
//! the data layer that fed it was deleted, so a leaf renders its kind and
//! [`kind::no_data_layer`](super::super::widget::kind::no_data_layer) as a placeholder. No
//! mutation, no I/O.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use ratatui::Frame;

use super::super::paint::row::{Align, Cell, DataMode, Row, Tone};
use super::super::paint::theme::{Severity, Theme};
use super::tile::{SplitLayout, Tile, PPT};

/// Below this the content can't render usefully — show a marker instead.
const MIN_W: u16 = 8;
const MIN_H: u16 = 3;

/// What a rename in progress is renaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameTarget {
    /// A tab, by the id of the CHILD it titles.
    ///
    /// By id, not by index. It was an index into the ROOT split — the workspace
    /// strip — and every `Tabbed`/`Stacked` split at any depth matched it
    /// against its own local child index. So renaming workspace 1 also drew the
    /// edit cursor on the first tab of any nested tabbed container, two titles
    /// appeared to be under edit at once, and Enter renamed only the root one so
    /// the nested title silently reverted. An index is unique to one container;
    /// an id is unique to the tree, which is what identifying a node requires.
    Tab(u64),
    /// A pane, by leaf id.
    Pane(u64),
}

/// A rename in progress: which node, and the text typed so far.
///
/// Passed into the render walk so the name is edited **where it is drawn** — on
/// the tab strip, or on the pane's own border — rather than on a prompt line
/// somewhere else. The operator is renaming a thing they are looking at, so the
/// edit belongs on the thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rename {
    pub target: RenameTarget,
    pub buf: String,
}

impl Rename {
    /// The label to draw while editing: the buffer with a block cursor after it,
    /// the same cursor the `:` line uses, so an edit reads as an edit wherever
    /// it appears.
    fn label(&self) -> String {
        format!("{}█", self.buf)
    }

    /// The in-progress label for `target`, if that is what is being renamed.
    fn label_for(this: Option<&Rename>, target: RenameTarget) -> Option<String> {
        this.filter(|r| r.target == target).map(Rename::label)
    }
}

/// The label a leaf draws on its border: an explicit name wins; otherwise the
/// widget's subject — the entity type for `table`/`records`, else the kind.
///
/// One definition, because renaming has to match what the operator SEES. A
/// second copy of this rule anywhere else would let a pane be listed under one
/// name and drawn under another.
pub(crate) fn leaf_label(name: Option<&str>, widget: &super::tile::WidgetSpec) -> String {
    match name {
        Some(n) => n.to_string(),
        None => match widget.kind.as_str() {
            "table" | "records" => widget
                .config
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or(&widget.kind)
                .to_string(),
            other => other.to_string(),
        },
    }
}

/// The mode a widget's config declares, if it declares one.
fn declared_mode(widget: &super::tile::WidgetSpec) -> Option<DataMode> {
    match widget.config.get("mode").and_then(|v| v.as_str())? {
        // TRAIN and TEST are both "no broker" as far as the frame is concerned;
        // the DETAIL tab keeps them apart, the border does not need to.
        "TRAIN" | "TEST" => Some(DataMode::Testing),
        "PAPER" => Some(DataMode::Paper),
        "LIVE" => Some(DataMode::Live),
        _ => None,
    }
}

/// How alarming a mode is. The ONE ordering, so "louder, never calmer" means the
/// same thing everywhere it is asked.
fn danger(m: DataMode) -> u8 {
    match m {
        DataMode::Other => 0,
        DataMode::Testing => 1,
        DataMode::Paper => 2,
        DataMode::Live => 3,
    }
}

/// A rendered leaf's click target: its outer box (focus) and inner content area
/// (widget clicks), plus the leaf id. Collected each frame for mouse hit-tests.
#[derive(Clone, Copy)]
pub(crate) struct LeafHit {
    pub outer: Rect,
    pub inner: Rect,
    pub id: u64,
    /// The area the pane's DATA was drawn into, for the panes that draw a grid.
    ///
    /// Collected on the walk, like the tab hit boxes above it, because it is
    /// the walk that knows: the body is the pane's inner rect minus whatever
    /// chrome this pane happened to draw. The app cannot recompute it without
    /// keeping a second copy of that arithmetic in step with this one.
    ///
    /// The grid the walk measures is a CLONE, so without this the stored grid
    /// — the one every key acts on — never learned how tall its pane was. Its
    /// `body_h()` stayed 1: `Ctrl-d` paged by a single row and the vertical
    /// window was a one-row slot that the cursor always sat at the bottom of.
    pub body: Option<Rect>,
}

/// The render walk's shared inputs — theme + data (read) and the widget store +
/// click-hitbox sink (written) — bundled so the recursive fns stay small.
pub(crate) struct Ctx<'a> {
    /// The theme IN FORCE here — carried by value, not borrowed, because a
    /// container may override tokens for its subtree and the walk has to be
    /// able to hand its children a different one. `Theme` is `Copy`.
    theme: Theme,
    hits: &'a mut Vec<LeafHit>,
    /// A rename in progress, drawn in place of the name it is replacing.
    rename: Option<&'a Rename>,
    /// Where every tab strip's titles sit, pushed as they are DRAWN.
    ///
    /// Collected on the walk rather than recomputed by the app afterwards. The
    /// app used to call `tab_hit_boxes` itself on the root's children — one
    /// geometry computed in two places, kept in step by a comment — and because
    /// it only ever asked about the ROOT, a nested `Tabbed` container's titles
    /// were drawn and were not clickable at all.
    tabs: Option<&'a mut Vec<(u16, u16, u16, u64)>>,
    /// The container selected with `focus parent`, drawn around its whole area.
    ///
    /// A selection that changes what the next key does and shows nothing is a
    /// mode you cannot see.
    selected: Option<u64>,
    /// Scroll offset per leaf, for widgets that have no [`Grid`] to hold one.
    ///
    /// A grid windows its own rows. Everything else — account, flow, detail,
    /// plugins — returned a flat `Vec<Row>` that the renderer TRUNCATED to the
    /// pane height, so a long list was silently cut with no scrollbar and no way
    /// to reach the rest. The wheel did nothing over those panes because there
    /// was nothing for it to move.
    scroll: Option<&'a std::collections::BTreeMap<u64, usize>>,
    /// The live bus, for the frame being drawn.
    ///
    /// Borrowed for the whole walk from ONE lock taken in `App::render`, rather
    /// than locked per pane: eight panes would otherwise take and drop the lock
    /// eight times a frame, and two of them could draw different instants of the
    /// same feed — a total that did not match the rows above it.
    feed: Option<&'a crate::node::bus::Bus>,
    /// Which COLUMN each pane's cursor is on — what `dd` would delete.
    col: Option<&'a std::collections::BTreeMap<u64, usize>>,
    menu: Option<&'a super::super::widget::rowmenu::RowMenu>,
    /// The topic picker, and the pane it belongs to.
    pick: Option<&'a (u64, super::super::paint::ui::Menu)>,
    /// Whether the focused pane is really where the keyboard is. A cursor drawn
    /// in a pane an overlay has taken the keys from says the arrows will move
    /// it, and they will not.
    menu_live: bool,
    /// Which pane the operator has stepped INTO, if any.
    entered: Option<u64>,
    /// The VIEW for each feed pane — cursor, filters, search, highlights.
    grids: Option<
        &'a std::collections::BTreeMap<u64, (serde_json::Value, super::super::widget::grid::Grid)>,
    >,
}

impl<'a> Ctx<'a> {
    pub(crate) fn new(theme: Theme, hits: &'a mut Vec<LeafHit>) -> Ctx<'a> {
        Ctx {
            theme,
            hits,
            rename: None,
            scroll: None,
            selected: None,
            tabs: None,
            feed: None,
            col: None,
            menu: None,
            pick: None,
            menu_live: false,
            entered: None,
            grids: None,
        }
    }

    /// Draw row cursors from `cursor`, and `menu` if one is open.
    pub(crate) fn rows_of(
        mut self,
        col: &'a std::collections::BTreeMap<u64, usize>,
        menu: Option<&'a super::super::widget::rowmenu::RowMenu>,
        pick: Option<&'a (u64, super::super::paint::ui::Menu)>,
        entered: Option<u64>,
        grids: &'a std::collections::BTreeMap<
            u64,
            (serde_json::Value, super::super::widget::grid::Grid),
        >,
        live: bool,
    ) -> Ctx<'a> {
        self.col = Some(col);
        self.menu = menu;
        self.pick = pick;
        self.entered = entered;
        self.grids = Some(grids);
        self.menu_live = live;
        self
    }

    /// Draw panes from `bus` this frame.
    pub(crate) fn feeding(mut self, bus: &'a crate::node::bus::Bus) -> Ctx<'a> {
        self.feed = Some(bus);
        self
    }

    /// Collect tab hit boxes into `into` as the strips are drawn.
    pub(crate) fn tabbing(mut self, into: &'a mut Vec<(u16, u16, u16, u64)>) -> Ctx<'a> {
        self.tabs = Some(into);
        self
    }

    // REMOVED: `measuring`, which handed the renderer a `&mut Perf` to record
    // per-widget draw cost into. The recording CALLS were inside the widget
    // renderers and went with them, so the handle was stored and never used —
    // a seam with nothing on either side of it.
    //
    // `perf::Perf`'s keyed half (`widget`/`by_widget`) survives for the same
    // reason it was written: a slow frame should NAME what was slow instead of
    // leaving every pane on screen under suspicion. When a `View` draws real
    // content, time it here and key it by PANE rather than by widget kind —
    // two panes of one kind on different subscriptions cost differently, and
    // keying by kind would average exactly the case worth finding.

    /// Mark the container an operator selected with `focus parent`.
    pub(crate) fn selecting(mut self, id: Option<u64>) -> Ctx<'a> {
        self.selected = id;
        self
    }

    /// Hand in the per-pane scroll offsets. A builder for the same reason
    /// `renaming` is one: most callers have none.
    pub(crate) fn scrolled(mut self, s: &'a std::collections::BTreeMap<u64, usize>) -> Ctx<'a> {
        self.scroll = Some(s);
        self
    }

    /// Draw a rename in progress on the node it names. A builder rather than a
    /// fifth argument: every existing caller renames nothing.
    pub(crate) fn renaming(mut self, r: Option<&'a Rename>) -> Ctx<'a> {
        self.rename = r;
        self
    }
}

/// Render `tile` into `area`. `on_focus` = this node is on the root→leaf focus
/// path (so a leaf with `on_focus` is THE focused leaf).
///
/// A container's `theme` override is applied HERE, on the way in, and undone on
/// the way out — so it reaches the container's own frame and tab strip as well
/// as everything under it, and reaches nothing beside it. Applying it in
/// `render_leaf` instead would have themed the panes but not the chrome that
/// holds them, which is the half of a container an operator is looking at when
/// they tint it.
pub(crate) fn render_tree(f: &mut Frame, area: Rect, tile: &Tile, on_focus: bool, cx: &mut Ctx) {
    let inherited = cx.theme;
    cx.theme = subtree_theme(inherited, tile);
    render_tree_inner(f, area, tile, on_focus, cx);
    // The selection frame goes on LAST, over the subtree it encloses: a
    // container has no chrome of its own to hang it on, and drawing it first
    // would have the children paint over it.
    if cx.selected == Some(tile.id()) && matches!(tile, Tile::Split { .. }) {
        f.render_widget(
            Block::default()
                // ALL, not `theme.edges` — this is a transient MODE indicator,
                // not the pane lattice the operator styled. `edges` answers
                // `Borders::NONE` on a borderless theme, and a container has no
                // chrome of its own to hang the selection on, so `borders =
                // "none"` made `focus parent` draw nothing whatsoever: exactly
                // "a mode you cannot see", which is the thing this frame exists
                // to prevent (see `Ctx::selected`). An operator's taste in pane
                // edges is not a request to hide which container the next key
                // will act on.
                .borders(Borders::ALL)
                .border_type(BorderType::Double)
                .border_style(cx.theme.focus()),
            area,
        );
    }
    cx.theme = inherited;
}

/// `base` with this node's container override applied, if it has one.
fn subtree_theme(base: Theme, tile: &Tile) -> Theme {
    let Some(config) = tile.container_config() else {
        return base;
    };
    let Some(spec) = config.get("theme") else {
        return base;
    };
    // A `theme` that will not parse leaves the subtree with what it inherited,
    // silently — this runs every frame, and the place that REPORTS the problem
    // is `App::check_container_themes`, once, where the operator can read it.
    match serde_json::from_value::<super::super::paint::theme::Overlay>(spec.clone()) {
        Ok(over) => over.apply(base),
        Err(_) => base,
    }
}

fn render_tree_inner(f: &mut Frame, area: Rect, tile: &Tile, on_focus: bool, cx: &mut Ctx) {
    if area.width < MIN_W || area.height < MIN_H {
        f.render_widget(Paragraph::new("▢").style(cx.theme.muted()), area);
        // Drawn, so clickable. Returning without a hit box left cells painted by
        // this tile answering for whatever is UNDERNEATH them: a float is drawn
        // over a tiled pane whose hit box still covers those cells, and clicks
        // are resolved from the end of a list the float never joined. On a 50
        // column terminal the narrowest float is 7 columns — below `MIN_W` — so
        // clicking the float the operator can see focused, and dispatched to,
        // the pane it was covering. Anything this function paints registers.
        // Through `focused_leaf`, not a `Tile::Leaf` match: a float can hold a
        // SPLIT (`alt-v` inside one splits it), and a split root matched
        // nothing, so the whole case this guard exists for came back for any
        // float the operator had split. The focused leaf is the pane a click on
        // an unreadably small tile should land on.
        if let Some(leaf) = tile.focused_leaf() {
            cx.hits.push(LeafHit {
                outer: area,
                inner: area,
                id: leaf.id(),
                body: None,
            });
        }
        return;
    }
    match tile {
        Tile::Leaf { .. } => render_leaf(f, area, tile, on_focus, cx),
        Tile::Split {
            layout,
            children,
            weights,
            focused,
            ..
        } => {
            if children.is_empty() {
                render_splash(f, area, &cx.theme);
                return;
            }
            match layout {
                SplitLayout::Rows | SplitLayout::Cols => {
                    let axis = Axis {
                        layout: *layout,
                        children,
                        weights,
                        focused: *focused,
                        on_focus,
                    };
                    render_axis(f, area, &axis, cx);
                }
                SplitLayout::Tabbed | SplitLayout::Stacked => {
                    let t = Tabbed {
                        children,
                        focused: *focused,
                        on_focus,
                    };
                    // The two are DIFFERENT layouts, drawn differently — one
                    // row of titles side by side, or one title per row stacked
                    // down. Sharing a renderer meant choosing Stacked changed
                    // the tree, persisted, and looked identical to Tabbed, so
                    // the layout appeared not to have changed at all.
                    if *layout == SplitLayout::Stacked {
                        render_stacked(f, area, &t, cx);
                    } else {
                        render_tabbed(f, area, &t, cx);
                    }
                }
            }
        }
    }
}

fn render_leaf(f: &mut Frame, area: Rect, tile: &Tile, on_focus: bool, cx: &mut Ctx) {
    let Tile::Leaf { id, widget, .. } = tile else {
        return;
    };
    let theme = cx.theme;
    let renaming = Rename::label_for(cx.rename, RenameTarget::Pane(*id));
    // The trading mode of the pane's data drives its border tint: LIVE reads
    // red (money at risk), TESTING amber, paper/other plain. With the data
    // layer gone, only what the pane's own config DECLARES is left — which is
    // the half that can only ever make the frame louder, never calmer.
    let dmode = DataMode::Other;
    // A widget may DECLARE its mode on the config's DETAIL tab. It can only ever
    // make the frame louder, never calmer: the border is the signal that real
    // money is at risk, and a label typed into a config must not be able to
    // paint over what the broker state actually says.
    let dmode = match declared_mode(widget) {
        Some(d) if danger(d) > danger(dmode) => d,
        _ => dmode,
    };
    // Only LIVE earns a word on the frame.
    //
    // TEST used to be tagged beside it, and it was on nearly every pane on
    // nearly every screen: with no broker attached every money-path widget
    // reports Testing, so the tag was a header that said the same thing about
    // everything and drew the eye for no event. A badge that is always on is
    // not a signal — and it made LIVE, the one tag that matters, read as just
    // another word in the same slot.
    //
    // The amber TINT stays. It costs no header row, and the frame's colour is
    // still the answer to "what kind of data am I looking at".
    let dtag = match dmode {
        DataMode::Live => "LIVE",
        _ => "",
    };

    // Neither the pane's NAME nor its interaction mode is drawn on the border. It is already on the tab
    // strip and in the config editor, and repeating it here spent a line of
    // frame on something the operator picked and is looking straight at — while
    // pushing the parts that are NOT redundant (the data-mode tag, the
    // interaction mode) further from the eye.
    //
    // Two things still put text there, and both are exceptions on purpose:
    // a rename in progress, because the operator is editing a name and has to
    // see what they are typing where they are typing it; and the LIVE/TEST tag,
    // which is the money-at-risk signal and never optional.
    // Built from parts and joined, rather than formatted with a separator baked
    // into each piece: with the name gone, a `" · LIVE"` written that way leaves
    // the border reading `┌ · LIVE`, a separator with nothing on its left.
    //
    // The interaction mode is not here either. It changes on a keystroke, and a
    // border that redraws its own title as you move is noise around the content
    // you are actually reading; the status bar carries the mode, in one fixed
    // place that does not move.
    let parts: Vec<&str> = [renaming.as_deref().unwrap_or(""), dtag]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect();
    let title = if parts.is_empty() {
        String::new()
    } else {
        format!(" {} ", parts.join(" · "))
    };
    let (border_style, title_style) = match dmode {
        DataMode::Live => {
            let mut s = Style::default().fg(theme.danger);
            if on_focus {
                s = s.add_modifier(Modifier::BOLD);
            }
            (s, s)
        }
        DataMode::Testing => {
            let s = Style::default().fg(theme.warn);
            (
                s,
                if on_focus {
                    theme.focus()
                } else {
                    theme.title()
                },
            )
        }
        _ => (
            theme.border(on_focus),
            if on_focus {
                theme.focus()
            } else {
                theme.title()
            },
        ),
    };
    // The frame's edges and its line weight are the operator's (theme.json).
    // `Block::inner` accounts for `Borders::NONE`, so a borderless theme gives
    // the widget the cells the frame would have taken rather than leaving a gap.
    let mut block = Block::default()
        .borders(theme.edges(on_focus))
        .border_type(theme.border_type)
        .border_style(border_style);
    // Only when there IS one. `Block::inner` reserves the top row for a title
    // whether or not that title has any text in it, so setting an empty one
    // unconditionally would cost every untagged pane a row on a borderless
    // theme — a blank line where the frame used to be, which is the gap the
    // comment above says this arrangement exists to avoid.
    if !title.is_empty() {
        block = block.title(title).title_style(title_style);
    }
    // GEOMETRY FIRST, and the same either way. The border cells are reserved
    // whether or not the lines are drawn, so a widget keeps the same content
    // area as focus moves — a frame that appeared and disappeared while also
    // resizing what it surrounds would reflow every grid on screen on every
    // `Ctrl-w` press, which is a worse distraction than the lattice.
    //
    // Measured against the FOCUSED edge set, which is the widest one: a partial
    // `borders` draws fewer lines when the pane is quiet, and measuring what is
    // drawn would have moved the content by a cell in each direction every time
    // the focus arrived — the same reflow, reintroduced through the back door.
    //
    // Measured from the block that is actually DRAWN, widened only in its edge
    // set. It used to be measured from a second, TITLE-LESS block — and
    // `Block::inner` reserves the top row for a top border *or* a top title
    // (ratatui `block.rs`, `has_title_at_position`). With `borders = "none"`
    // the two disagreed: the drawn block still put its title on row 0, the
    // measured one reserved nothing, and the body was rendered straight over
    // the title. On that theme a `LIVE` pane's money-at-risk tag and a rename
    // in progress were both painted and then immediately covered, so the
    // operator typed a new name and saw nothing at all. One block, so the
    // geometry cannot disagree with the drawing about what is on row 0.
    let inner = block.clone().borders(theme.edges(true)).inner(area);
    // Only the focused pane wears its frame: once the panes are placed, the
    // frame's remaining job is to say which one has the keyboard, and one
    // drawn frame says that better than a grid of them with one tinted
    // differently.
    //
    // TWO panes keep it regardless, and both are things drawn ON the border
    // line that must not be missed. A LIVE pane, because the red frame is the
    // money-at-risk signal and it is not conditional on where the operator
    // happens to be standing. And a rename in progress, because the operator is
    // typing into that border.
    //
    // TEST is not one of them. It is the CALM state — the amber tag says no
    // money is at risk — and with no broker attached every money-path widget
    // reports it, so honouring it here would have kept a frame around nearly
    // every pane and left this setting doing nothing on the machine it matters
    // most on.
    let must_frame = renaming.is_some() || dmode == DataMode::Live;
    if on_focus || must_frame || !theme.border_focus_only {
        f.render_widget(block, area);
    }
    cx.hits.push(LeafHit {
        outer: area,
        inner,
        id: *id,
        // Filled in below IF this pane draws a grid — see `LeafHit::body`.
        body: None,
    });
    // THE PANE HAS NO CONTENT YET.
    //
    // The widget layer that filled this was deleted rather than migrated (see
    // `docs/planning/console-plugins.md`): a pane will be a subscription to a
    // topic plus a view over the materialised table, and neither exists. Until
    // then a leaf draws its frame and says what it is bound to, which is more
    // than the blank box the operator would otherwise be looking at.
    //
    // A kind this build does not KNOW is a different thing from one that is
    // merely unfed, and it says so in the console's error colour. A layout file
    // outlives the build that wrote it: it can name a pane whose node is not
    // installed here, or one removed since. That pane keeps its place in the
    // tree — silently dropping it would rearrange a layout the operator
    // arranged on purpose — but it must not sit there looking like every other
    // pane, or a missing node reads as a quiet one.
    // A FEED, if this pane is bound to one and it has rows.
    //
    // Checked before the placeholder rather than instead of it: a pane whose
    // node is not running, or which names a topic nothing declared, still falls
    // through to a line that says which of those it is. Silence would make "no
    // node" and "a node producing nothing" identical on screen, and telling
    // those two apart is most of what an operator does with this pane.
    if let Some(bus) = cx
        .feed
        .filter(|_| super::super::widget::kind::takes_a_feed(&widget.kind))
    {
        use super::super::widget::feed;
        let config = serde_json::Value::Object(widget.config.clone().into_iter().collect());
        let bound = feed::bind(bus, &config);
        match bound.topic().and_then(|t| bus.topic(t).map(|top| (t, top))) {
            Some((name, topic)) => {
                // WHICH VISUALIZATION. Only the grid is drawn today; the rest
                // are what the node's manifest says its data COULD be shown as,
                // and a pane set to one of them says so rather than quietly
                // drawing a table instead.
                match feed::view_of(&config, topic) {
                    Ok(v) if !v.is_drawn() => {
                        f.render_widget(
                            Paragraph::new(Line::styled(
                                format!("{} — {} is not drawn yet", widget.kind, v.as_str()),
                                theme.muted(),
                            )),
                            inner,
                        );
                        return;
                    }
                    Err(why) => {
                        f.render_widget(
                            Paragraph::new(Line::styled(
                                format!("{} — {why}", widget.kind),
                                theme.muted(),
                            )),
                            inner,
                        );
                        return;
                    }
                    Ok(_) => {}
                }
                let cols = feed::columns(topic, &config);
                // **THROUGH THE GRID.** It owns the cursor, the filters, the
                // highlights, the alerts, the search and the column window —
                // and until feed panes drew through it, live data could use
                // none of that while the console slowly re-grew the parts of it
                // that were easiest to notice missing.
                //
                // A pane with no grid yet draws with a default one rather than
                // nothing: the view is built on the next key or frame, and an
                // empty pane for one tick is not worth a branch that could
                // disagree with the real path.
                let (columns, grid_rows) = feed::table(topic, &cols);
                // A pane with no view YET draws through an empty one rather
                // than not at all: it is built on the next key or frame, and
                // one blank tick is not worth a second draw path that could
                // disagree with the real one.
                let fallback = super::super::widget::grid::Grid::from_config(&Default::default());
                let grid = cx
                    .grids
                    .and_then(|g| g.get(id))
                    .map(|(_, g)| g)
                    .unwrap_or(&fallback);

                let mut head_text = String::new();
                if matches!(bound, feed::Bound::OnlyOne(_)) {
                    head_text.push_str(&format!("{name} — the only feed running"));
                }
                // **HOW TO GET IN.** PANE is a resting level, so bare keys move
                // the FOCUS and not the cursor — invisible until someone
                // presses `j` and watches the focus leave.
                if on_focus && cx.entered != Some(*id) {
                    if !head_text.is_empty() {
                        head_text.push_str(" · ");
                    }
                    head_text.push_str(&feed::enter_hint());
                }
                let body_area = if !head_text.is_empty() && inner.height > 1 {
                    f.render_widget(
                        Paragraph::new(Line::styled(head_text, theme.muted())),
                        Rect::new(inner.x, inner.y, inner.width, 1),
                    );
                    Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1)
                } else {
                    inner
                };

                // **THE GRID RENDERS ITSELF**, including its own header, cursor
                // bar, filtering and column window. It is handed the area so its
                // vertical window matches what is on screen.
                // MEASURED HERE, WHERE THE BODY IS KNOWN — the stored grid is
                // given this area before the next key reaches it. See
                // `LeafHit::body`.
                if let Some(h) = cx.hits.last_mut().filter(|h| h.id == *id) {
                    h.body = Some(body_area);
                }
                let mut g = grid.clone();
                g.set_area(body_area.width, body_area.height);
                let rows = g.render(&columns, &grid_rows);
                // WHERE THE CURSOR ROW IS DRAWN, not its index in the list. The
                // two are the same number only until the pane scrolls: anchored
                // on the index, a menu opened 30 rows into a 12-row pane was
                // placed 30 lines below the header — off the pane entirely, so
                // it owned the keyboard with nothing on screen to dismiss.
                //
                // Asked of the CLONE, because that is the copy that has just
                // been told how tall the pane is.
                let at = g.cursor_screen_row(&columns, &grid_rows);
                render_rows(f, body_area, &rows, &theme, 0, on_focus);

                // THE ROW MENU, hanging off the cursor row at its RIGHT edge,
                // and the form it may have opened. Drawn last, over the rows,
                // because that is what a dropped-down list is.
                if let Some(menu) = cx.menu.filter(|m| m.pane == *id) {
                    // `+ 1` for the grid's own header row.
                    let row_y = body_area.y + (at as u16).saturating_add(1);
                    render_row_menu(f, &theme, body_area, row_y, menu, cx.menu_live);
                }
                return;
            }
            // The pane ASKED for a topic and did not get it. Said, because the
            // operator chose that binding and is owed the reason it did not
            // work. An UNBOUND pane says nothing here and falls through to the
            // placeholder below — it never asked for anything.
            None => {
                let lines: Vec<Line> = match &bound {
                    // WHY, and then the way out. The reason alone left the
                    // operator with a pane that had named a topic, lost it, and
                    // offered nothing — while other feeds were running and one
                    // key would have re-pointed it. The offer is made only when
                    // the bus has something to offer, because `open_topic_pick`
                    // refuses an empty one and a hint the handler will not
                    // honour is the defect this whole pass is about.
                    feed::Bound::Missing(why) => {
                        let mut v = vec![Line::styled(
                            format!("{} — {why}", widget.kind),
                            theme.muted(),
                        )];
                        if bus.topics().next().is_some() {
                            v.push(Line::styled(
                                format!("  {}", feed::attach_hint()),
                                theme.muted(),
                            ));
                        }
                        v
                    }
                    // NOTHING IS RUNNING. There is no gesture for this — a pane
                    // cannot start a service — so this names the command that
                    // can, rather than a key that would do nothing. It used to
                    // fall through to `no data layer`, which described the state
                    // of the CODEBASE at a moment that has passed: the data
                    // layer is here, and what is missing is a registered node.
                    feed::Bound::Unbound => vec![
                        Line::styled(
                            format!("{} — no feed is running", widget.kind),
                            theme.muted(),
                        ),
                        Line::from(""),
                        Line::styled(
                            "  quantui service add <script>   register one",
                            theme.muted(),
                        ),
                        Line::styled(
                            "  quantui service list           what is registered",
                            theme.muted(),
                        ),
                    ],
                    // Feeds ARE running; the console is declining to guess
                    // which. ONE PER LINE, because with four running the
                    // comma-separated form ran off the pane edge and the
                    // operator could not read the very choices they were being
                    // asked to make. A list you cannot finish reading is not an
                    // instruction.
                    feed::Bound::Ambiguous(names) => {
                        let mut v = vec![Line::styled(
                            format!("{} — several feeds are running:", widget.kind),
                            theme.muted(),
                        )];
                        v.extend(names.iter().map(|n| {
                            Line::from(vec![
                                Span::styled("  ", theme.muted()),
                                Span::styled(n.clone(), Style::default().fg(theme.accent)),
                            ])
                        }));
                        // **The GESTURE, not the config key.** This line said
                        // "set `topic` to one of these" — a config-file
                        // instruction, for a pane that has answered a one-key
                        // picker since the picker was built. An operator who
                        // read it went looking for a file, and the one thing
                        // that would have taken them two presses was the one
                        // thing the pane never mentioned. Rendered from
                        // `feed::KEYS` so it says whatever that handler answers.
                        v.push(Line::styled(
                            format!("  {}", feed::attach_hint()),
                            theme.muted(),
                        ));
                        v
                    }
                    _ => Vec::new(),
                };
                if !lines.is_empty() {
                    f.render_widget(Paragraph::new(lines), inner);
                    // THE PICKER, over the list it is choosing from. Drawn
                    // after, because it is what the operator is now driving.
                    if let Some((_, m)) = cx.pick.filter(|(p, _)| p == id) {
                        let w = m.width().min(inner.width);
                        let h = m.height().min(inner.height);
                        m.draw(f, &theme, Rect::new(inner.x, inner.y, w, h));
                    }
                    return;
                }
            }
        }
    }

    let (text, style) = if super::super::widget::kind::is_known(&widget.kind) {
        (
            super::super::widget::kind::no_data_layer(&widget.kind),
            theme.muted(),
        )
    } else {
        (
            format!("{} — no such widget in this build", widget.kind),
            Style::default().fg(theme.danger),
        )
    };
    let body = Paragraph::new(Line::styled(text, style));
    f.render_widget(body, inner);
}

#[cfg(test)]
mod width_tests {
    use super::super::super::paint::row::{Cell, Row};
    use super::*;

    fn drawn(rows: Vec<Row>, w: u16, h: u16) -> String {
        let theme = super::super::super::paint::theme::Theme::dark();
        let mut t =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).expect("terminal");
        t.draw(|f| render_rows(f, Rect::new(0, 0, w, h), &rows, &theme, 0, true))
            .expect("draw");
        let b = t.backend().buffer().clone();
        (0..b.area.height)
            .map(|y| {
                (0..b.area.width)
                    .map(|x| b[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// **One enormous cell must not starve every other column.**
    ///
    /// A column is as wide as its widest visible cell, which is right until one
    /// cell is a 59-character Kalshi ticker: the table then drew one column of
    /// identifiers and pushed every price off the pane. Capped at a share of
    /// the width, and MARKED where it cuts.
    #[test]
    fn a_very_wide_column_is_capped_so_the_others_still_draw() {
        let huge = "KXMVESPORTSMULTIGAMEEXTENDED-S20260445AFCF5D1-22C35EEC916";
        let rows = vec![
            Row {
                key: "h".into(),
                cells: vec![Cell::text("TICKER"), Cell::text("BID"), Cell::text("ASK")],
            },
            Row {
                key: "a".into(),
                cells: vec![Cell::text(huge), Cell::num("0.42"), Cell::num("0.44")],
            },
        ];
        let out = drawn(rows, 60, 4);
        assert!(
            out.contains("0.42") && out.contains("0.44"),
            "the price columns were starved by the ticker:\n{out}"
        );
        assert!(
            out.contains('\u{2026}'),
            "the cut was not marked, so the value reads as complete:\n{out}"
        );
        assert!(
            !out.contains(huge),
            "the whole ticker drew anyway, so nothing was capped:\n{out}"
        );
    }

    /// A cell that fits is untouched — the cap is a ceiling, not a width.
    #[test]
    fn a_column_that_fits_is_not_cut() {
        let rows = vec![Row {
            key: "a".into(),
            cells: vec![Cell::text("AAPL"), Cell::num("184.90")],
        }];
        let out = drawn(rows, 60, 3);
        assert!(out.contains("AAPL") && out.contains("184.90"), "{out}");
        assert!(!out.contains('\u{2026}'), "nothing needed cutting:\n{out}");
    }
}

/// Map a semantic cell tone to a concrete style.
///
/// `live` is whether this pane holds the keyboard, and it changes exactly one
/// tone: [`Tone::Focus`], the cursor row. A widget emits tones and never a
/// style, so this is the ONE place that knows what "the row you are on" looks
/// like — and therefore the only place that can know it looks different in a
/// pane you are not driving.
///
/// It did not, for a long time. Every pane painted its cursor at full accent,
/// so a four-pane layout showed four cursor bars with nothing saying which one
/// the arrows reached; the frame said it, quietly, in a border tint. See
/// [`Theme::cursor_on`].
///
/// The other tones are MEANING — ok, warn, danger — and meaning does not dim
/// because you are looking elsewhere. A breach is a breach in an unfocused
/// pane.
///
/// Reached only from [`render_rows`], which is itself retained rather than
/// called — see its note. `super::super::paint::row` and `docs/architecture.md` both name
/// this function as the ONE place a tone becomes a style, so it goes when the
/// row vocabulary does and not before.
fn tone_style(theme: &Theme, tone: Tone, live: bool) -> Style {
    match tone {
        Tone::Text => Style::default(),
        Tone::Muted => theme.muted(),
        Tone::Ok => theme.status(Severity::Ok),
        Tone::Warn => theme.status(Severity::Warn),
        Tone::Danger => theme.status(Severity::Error),
        Tone::Focus => theme.cursor_on(live),
        Tone::Selected => theme.selected(),
    }
}

/// A row whose cells all share one non-`Text` tone renders as a continuous bar
/// (gutters and trailing padding toned too) — used for the cursor/selected row.
///
/// Reached only from [`render_rows`], and retained with it — see its note.
fn bar_tone(cells: &[Cell]) -> Option<Tone> {
    let first = cells.first()?.tone;
    if first != Tone::Text && cells.iter().all(|c| c.tone == first) {
        Some(first)
    } else {
        None
    }
}

/// Draw `rows` into `area`, windowed at `top`, with a scrollbar whenever there
/// is more than fits: a content-fit table — columns exactly as wide as their
/// widest VISIBLE cell, single-space gutters — of which only the rows on screen
/// are ever built (viewport windowing, the perf requirement).
///
/// The window and the bar are here rather than in each widget: this is the ONE
/// row renderer, so every producer that has no grid of its own inherits
/// scrolling by construction. Before this it clipped with `.take(area.height)` —
/// a list of forty showed twelve and said nothing, which reads as a list of
/// twelve.
///
/// # No caller today. Deliberately kept.
///
/// It is the drawing half of the pane content layer, and only the *producing*
/// half was deleted (`fc57b33`, "delete the data layer, keep the window
/// manager"). It is shaped around [`Row`] — the semantic row vocabulary in
/// [`super::super::paint::row`], which `grid`, `render` and `table` all still speak — and not
/// around the widget trait that was removed: it takes a slice of rows, a theme
/// and a scroll offset, and knows nothing about where they came from. The
/// `View` of `docs/planning/console-plugins.md` §6 renders a materialised table
/// for a pane, and this is what it draws with; re-deriving it later would mean
/// re-deriving the two defects the tests below pin — column widths measured in
/// characters rather than columns, and widths measured over rows below the fold
/// so the table jumped sideways as the wheel moved.
///
/// Both of those tests call this directly and would have to go with it, and
/// with them the record of the bugs. Kept, tested, and named here so the next
/// dead-code sweep reads this instead of guessing.
///
/// **It has a production caller again** — `render_leaf`, once a pane is bound to
/// a bus topic. The producing half it was waiting for is the service manager.
/// The row-action menu: a dropdown ON the cursor row, and the form it opened.
///
/// **Anchored at the row's RIGHT edge**, where the cursor is and where there is
/// least data to cover. It hangs BELOW the row when there is room and above it
/// when there is not, so a menu opened on the last visible row is not drawn off
/// the bottom of the pane.
///
/// The list itself is `ui::dropdown` — the one positioned list in the console,
/// shared with the config editor's source picker. This function is only the
/// anchoring, because only the caller knows what it is anchored to.
fn render_row_menu(
    f: &mut Frame,
    theme: &Theme,
    body: Rect,
    row_y: u16,
    menu: &super::super::widget::rowmenu::RowMenu,
    live: bool,
) {
    let list = &menu.menu;
    // Wide enough for the longest label and its source, and never more than
    // half the pane: a menu that covered the rows it was opened from would hide
    // the row the operator is acting on.
    // What the list needs to show every option IN FULL, worked out by the list
    // itself rather than guessed at here.
    let widest = list.width();
    // Through the shared clamp: `Ord::clamp` panics when the bounds cross, and
    // a pane narrower than the floor makes them cross.
    let w = crate::clamped(widest, 12, body.width.saturating_sub(2).max(12)).min(body.width);
    let x = body.x + body.width.saturating_sub(w);

    // BELOW the row, or ABOVE it when there is not room below — a menu opened
    // on the last visible row must not be drawn off the bottom of the pane.
    // `want` counts the frame's two rows, because that is what has to fit.
    let want = list.height();
    let below = (body.y + body.height).saturating_sub(row_y + 1);
    let (y, h) = if below >= want.min(5) {
        (row_y + 1, want.min(below))
    } else {
        let above = row_y.saturating_sub(body.y);
        let h = want.min(above);
        (row_y.saturating_sub(h), h)
    };
    if h >= 3 {
        list.draw(f, theme, Rect::new(x, y, w, h));
    }

    // THE FORM, centred in the pane. Centred rather than hung off the row: it
    // is a modal question with several fields, and a form pinned to a row near
    // the pane edge would have nowhere to put them.
    if let Some(form) = &menu.form {
        render_action_form(f, theme, body, menu, form, live);
    }
}

/// The parameter form for a chosen action: its fields, and the keys that act.
fn render_action_form(
    f: &mut Frame,
    theme: &Theme,
    body: Rect,
    menu: &super::super::widget::rowmenu::RowMenu,
    form: &super::super::widget::rowmenu::Form,
    live: bool,
) {
    use super::super::widget::form::Input;
    let title = menu
        .offers
        .get(form.offer)
        .map(|o| o.label.as_str())
        .unwrap_or("action");
    // A row per field, then a blank, the button and the key hints, inside a
    // frame that costs two more. Counted rather than guessed: one short and the
    // footer that names `esc` — the only way out — is the row that falls off.
    let h = (form.fields.len() as u16 + 4).min(body.height);
    let w = 44.min(body.width);
    let area = super::super::paint::ui::centered(body, w, h);
    let inner = super::super::paint::ui::modal_frame(f, theme, area, title);
    if inner.height == 0 {
        return;
    }

    // **A RECESSED WELL per field.** The value used to be text on the modal's
    // own panel colour, so nothing but a caret said it was a field — the same
    // complaint the config editor's query box drew, and the same fix: paint the
    // well in the PAGE ground, which is darker than the surface around it and
    // is how every terminal form marks something you type into.
    //
    // Drawn per field into its own rect rather than as a list of `Line`s,
    // because a background is a property of a RECT and a `Line` cannot say
    // "these columns are inset".
    const LABEL_W: u16 = 13;
    for (i, field) in form.fields.iter().enumerate() {
        let y = inner.y + i as u16;
        if y >= inner.y + inner.height {
            break;
        }
        let on = live && form.focus.focused() == i;
        // The FOCUSED field is marked at the left edge as well as by its caret:
        // a caret alone is one cell, and on a form of four fields the eye has to
        // hunt for it.
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(if on { " \u{25b8} " } else { "   " }, theme.focus()),
                Span::styled(
                    super::super::paint::text::pad(
                        field.label(),
                        LABEL_W.saturating_sub(3) as usize,
                        false,
                    ),
                    if on { theme.focus() } else { theme.title() },
                ),
            ])),
            Rect::new(inner.x, y, LABEL_W.min(inner.width), 1),
        );

        let hint = match &field.input {
            Input::Toggle(_) => " space ",
            Input::Choice(_) => " \u{2190} \u{2192} ",
            Input::Text(_) => "",
        };
        let hint_w = super::super::paint::text::cols(hint) as u16;
        let well_x = inner.x + LABEL_W;
        let well_w = inner
            .width
            .saturating_sub(LABEL_W)
            .saturating_sub(hint_w + 1);
        if well_w == 0 {
            continue;
        }
        let well = Rect::new(well_x, y, well_w, 1);
        // The inset ground, and an accent underline-by-colour when it is live.
        super::super::paint::ui::clear_to(f, well, theme.well());
        let value = if on {
            format!(" {}\u{258c}", field.shown())
        } else {
            format!(" {}", field.shown())
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                super::super::paint::text::truncate(&value, well_w as usize),
                if on {
                    theme.well().fg(theme.accent)
                } else {
                    theme.well()
                },
            ))),
            well,
        );
        if hint_w > 0 {
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(hint.to_string(), theme.muted()))),
                Rect::new(well_x + well_w, y, hint_w.min(inner.width), 1),
            );
        }
    }

    // No submit BUTTON: `Enter` is it. The footer names every key that acts,
    // which is the whole affordance a terminal form needs — a button row was
    // one more thing to Tab past to do the only thing the form is for.
    let foot = inner.y + inner.height.saturating_sub(1);
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            " tab move \u{b7} enter submit \u{b7} esc cancel",
            theme.muted(),
        ))),
        Rect::new(inner.x, foot, inner.width, 1),
    );
}

fn render_rows(f: &mut Frame, area: Rect, rows: &[Row], theme: &Theme, top: usize, live: bool) {
    if rows.is_empty() {
        f.render_widget(Paragraph::new(Line::styled("no data", theme.muted())), area);
        return;
    }
    let visible = area.height as usize;
    let scrolls = rows.len() > visible;
    // Clamped here, so an offset left over from a longer list snaps to the end
    // rather than showing an empty pane.
    let top = if scrolls {
        top.min(rows.len() - visible)
    } else {
        0
    };
    let rows_all = rows;
    // ONE slice, measured and drawn. The widths used to be taken over every row
    // from `top` to the END of the list while only `visible` of them were drawn,
    // so a wide value thirty rows below the fold padded the first column of every
    // row on screen and pushed the later columns off the pane — and scrolling
    // changed which rows were in the measurement, so the table jumped sideways as
    // the wheel moved. A column's width is a property of what is on screen.
    let rows: &[Row] = &rows[top.min(rows.len())..];
    let rows: &[Row] = &rows[..visible.min(rows.len())];
    let ncols = rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
    // **NO COLUMN MAY STARVE THE REST.** A column is as wide as its widest
    // visible cell, which is right until one cell is enormous: a Kalshi ticker
    // runs to 59 characters and pushed every price off the pane, so the table
    // drew one column of identifiers and nothing an operator was looking for.
    //
    // A share of the pane rather than a fixed number, because the right cap on
    // a 200-column monitor is not the right cap in a split — and never less
    // than 8, or a narrow pane would truncate everything to nothing.
    let cap = ((area.width as usize) / 3).max(8);
    let widths: Vec<usize> = (0..ncols)
        .map(|c| {
            rows.iter()
                .filter_map(|r| r.cells.get(c))
                .map(|cell| super::super::paint::text::cols(&cell.text))
                .max()
                .unwrap_or(0)
                .min(cap)
        })
        .collect();
    let mut lines = Vec::new();
    // The track takes the last column when it is drawn, so the text gets one
    // less — reserved only when there IS a track, or an unscrollable pane would
    // give up a column for nothing.
    let text_w = area.width.saturating_sub(u16::from(scrolls));
    for row in rows.iter() {
        // A uniformly-toned row (cursor/selected) paints as one continuous bar.
        let bar = bar_tone(&row.cells);
        let gutter = bar.map(|t| tone_style(theme, t, live)).unwrap_or_default();
        let mut spans = Vec::new();
        let mut used = 0usize;
        for (c, cell) in row.cells.iter().enumerate() {
            if c > 0 {
                spans.push(Span::styled(" ", gutter));
                used += 1;
            }
            let w = widths[c];
            // Cut to the column's width before padding, and MARKED when cut —
            // `pad` only ever widens, so a cell longer than its column would
            // otherwise draw straight through the one beside it.
            let text = super::super::paint::text::truncate(&cell.text, w);
            // Padded by COLUMNS. `{:>w$}` pads by characters, so a wide cell
            // was given its own width back and then drew past it — every
            // column to the right of a CJK one shifted.
            let text = super::super::paint::text::pad(&text, w, cell.align == Align::Right);
            used += super::super::paint::text::cols(&text);
            spans.push(Span::styled(text, tone_style(theme, cell.tone, live)));
        }
        // Extend the bar to the full width so it reads as one row.
        if let Some(t) = bar {
            let pad = (text_w as usize).saturating_sub(used);
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), tone_style(theme, t, live)));
            }
        }
        lines.push(Line::from(spans));
    }
    f.render_widget(
        Paragraph::new(lines),
        Rect::new(area.x, area.y, text_w, area.height),
    );
    if scrolls {
        // A dim track with a bright thumb over the visible slice — the same
        // picture the config editor's bodies use, so "there is more" looks the
        // same everywhere.
        let total = rows_all.len();
        let size = ((visible * visible) / total.max(1)).max(1);
        let span = visible.saturating_sub(size);
        let start = if total > visible {
            (top * span) / (total - visible)
        } else {
            0
        }
        .min(span);
        for r in 0..visible.min(area.height as usize) {
            let on = r >= start && r < start + size;
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    if on { "█" } else { "│" },
                    if on { theme.focus() } else { theme.muted() },
                ))),
                Rect::new(area.x + text_w, area.y + r as u16, 1, 1),
            );
        }
    }
}

/// A Rows/Cols split's render inputs.
struct Axis<'a> {
    layout: SplitLayout,
    children: &'a [Tile],
    weights: &'a [u16],
    focused: usize,
    on_focus: bool,
}

fn render_axis(f: &mut Frame, area: Rect, axis: &Axis, cx: &mut Ctx) {
    let constraints: Vec<Constraint> = axis
        .weights
        .iter()
        .map(|&w| Constraint::Ratio(u32::from(w), u32::from(PPT)))
        .collect();
    let rects = if axis.layout == SplitLayout::Cols {
        Layout::horizontal(constraints).split(area)
    } else {
        Layout::vertical(constraints).split(area)
    };
    for (i, (rect, child)) in rects.iter().zip(axis.children).enumerate() {
        render_tree(f, *rect, child, axis.on_focus && i == axis.focused, cx);
    }
}

struct Tabbed<'a> {
    children: &'a [Tile],
    focused: usize,
    on_focus: bool,
}

/// Where each child's title sits in a `Tabbed`/`Stacked` split:
/// `(x0, x1, y, child id)`, absolute, so a click can be matched against it.
///
/// The payload is the child's ID, not its index. Every other hit map in the
/// console carries an id (`LeafHit`), and `RenameTarget::Tab` was an index until
/// it drew a rename cursor on two strips at once — an index is unique to one
/// container, and a hit map is consumed far from the container that built it.
/// With an id the click can be resolved by finding the child, which also makes a
/// NESTED tabbed strip clickable rather than only the root's.
///
/// ONE definition, used by the renderer and by the app's click map. They were
/// two separate calculations of the same geometry, which is how a strip comes
/// to look right and click one tab to the left — and the copy in the click map
/// measured labels in CHARACTERS while the strip drew them in COLUMNS, so a
/// tab named in any wide script (CJK, emoji) put every hit box after it out of
/// step with what was on screen.
pub(crate) fn tab_hit_boxes(
    children: &[Tile],
    area: Rect,
    stacked: bool,
) -> Vec<(u16, u16, u16, u64)> {
    let mut out = Vec::new();
    if stacked {
        // A full-width bar per child, top-down.
        for i in 0..stacked_rows(children.len(), area.height) {
            let Some(child) = children.get(i) else { break };
            out.push((
                area.x,
                area.x + area.width.saturating_sub(1),
                area.y + i as u16,
                child.id(),
            ));
        }
    } else {
        // ` label ` then a one-column gap, left to right — exactly what
        // `render_tabbed` pushes.
        let mut x = area.x;
        let right = area.x.saturating_add(area.width);
        for (i, child) in children.iter().enumerate() {
            // CLIPPED to the strip. A label that overflows is truncated on
            // screen, so a hit box running past the edge claims cells the strip
            // does not own — and with strips now collected at every depth, a
            // narrow column's tabs stole clicks from the pane to its right.
            if x >= right {
                break;
            }
            let w = super::super::paint::text::cols(&tab_label(child, i)) as u16 + 2;
            let x1 = (x + w.saturating_sub(1)).min(right.saturating_sub(1));
            out.push((x, x1, area.y, child.id()));
            x += w + 1;
        }
    }
    out
}

/// How many title rows a stacked split draws: one per child, but never so many
/// that the focused child has nowhere to be — a stack of titles with no body is
/// a menu, not a layout.
fn stacked_rows(children: usize, height: u16) -> usize {
    children.min(height.saturating_sub(1) as usize)
}

/// STACKED: one title per row, the focused child's body underneath.
///
/// i3's stacking layout, and named after it. `Tabbed` puts the titles side by
/// side on one row; `Stacked` puts each on its own row down the top of the
/// pane, which is what makes it worth having — a stack shows every child's
/// name at once where a strip has to truncate them.
fn render_stacked(f: &mut Frame, area: Rect, t: &Tabbed, cx: &mut Ctx) {
    let (children, focused, on_focus) = (t.children, t.focused, t.on_focus);
    let rows = stacked_rows(children.len(), area.height);
    let [strip, body] =
        Layout::vertical([Constraint::Length(rows as u16), Constraint::Fill(1)]).areas(area);
    if let Some(hits) = cx.tabs.as_deref_mut() {
        // The FULL area, not the strip. `tab_hit_boxes` re-derives the row count
        // with `stacked_rows`, which subtracts the body row — handed the strip,
        // it subtracted that row a SECOND time and returned one box fewer than
        // was drawn, so the last title of every stacked container was dead to the
        // mouse. `strip.y == area.y`, so the positions are identical.
        hits.extend(tab_hit_boxes(children, area, true));
    }

    for (i, child) in children.iter().enumerate().take(rows) {
        let active = i == focused;
        // A rename in progress replaces this title, in place — the same rule
        // the strip follows, because it is the same name.
        let editing = Rename::label_for(cx.rename, RenameTarget::Tab(child.id()));
        let label = editing.clone().unwrap_or_else(|| tab_label(child, i));
        let style = match (editing.is_some(), active) {
            // A rename in progress is a live text cursor wherever it is — the
            // operator is typing into it, so this strip HAS the keyboard.
            (true, _) => cx.theme.cursor(),
            (false, true) if on_focus => cx.theme.focus(),
            // The open title of a stack the operator is not driving. It still
            // has to read as the open one; it must not read as the live one.
            (false, true) => cx.theme.title(),
            (false, false) => cx.theme.muted(),
        };
        // Padded the full width so each title reads as a BAR rather than as a
        // floating word — that band is what distinguishes a stack on sight.
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                super::super::paint::text::pad(&format!(" {label}"), strip.width as usize, false),
                style,
            ))),
            Rect::new(strip.x, strip.y + i as u16, strip.width, 1),
        );
    }

    if let Some(child) = children.get(focused) {
        render_tree(f, body, child, on_focus, cx);
    }
}

fn render_tabbed(f: &mut Frame, area: Rect, t: &Tabbed, cx: &mut Ctx) {
    let (children, focused, on_focus) = (t.children, t.focused, t.on_focus);
    let [strip, body] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
    // The hit boxes for the strip about to be drawn, from the same function the
    // spans below are measured with.
    if let Some(hits) = cx.tabs.as_deref_mut() {
        hits.extend(tab_hit_boxes(children, strip, false));
    }

    let mut spans: Vec<Span> = Vec::new();
    for (i, child) in children.iter().enumerate() {
        let active = i == focused;
        // A rename in progress replaces this tab's name, in place. The strip is
        // where a tab's name lives, so it is where it is edited.
        let editing = Rename::label_for(cx.rename, RenameTarget::Tab(child.id()));
        spans.push(Span::styled(
            format!(
                " {} ",
                editing.clone().unwrap_or_else(|| tab_label(child, i))
            ),
            match (editing.is_some(), active) {
                // See `render_stacked`: a rename is live wherever it is.
                (true, _) => cx.theme.cursor(),
                (false, true) if on_focus => cx.theme.focus(),
                (false, true) => cx.theme.title(),
                (false, false) => cx.theme.muted(),
            },
        ));
        spans.push(Span::raw(" "));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), strip);

    if let Some(child) = children.get(focused) {
        render_tree(f, body, child, on_focus, cx);
    }
}

fn render_splash(f: &mut Frame, area: Rect, theme: &Theme) {
    let lines = vec![
        Line::raw(""),
        Line::styled("  Ctrl-w n  add widget", theme.muted()),
        Line::styled("  :         command / search", theme.muted()),
        Line::styled("  F1        help", theme.muted()),
        Line::styled("  Ctrl-w Q  quit   (or :q)", theme.muted()),
    ];
    f.render_widget(Paragraph::new(lines), area);
}

/// A tab's name as it is STORED and matched: the node's own name, or what it
/// derives from.
///
/// Separate from [`tab_label`] because the strip shouts and the file does not.
/// `:rename` seeds from this; seeding from the label instead retyped a tab
/// called `monitor` as `MONITOR` and quietly persisted the new case.
pub(crate) fn tab_name(t: &Tile, _idx: usize) -> String {
    match t {
        Tile::Split { name: Some(n), .. } | Tile::Leaf { name: Some(n), .. } => n.clone(),
        Tile::Leaf { widget, .. } => widget.kind.clone(),
        // An unnamed workspace is just its number, which `tab_label` already
        // puts in front — so it says nothing twice.
        Tile::Split { .. } => String::new(),
    }
}

/// A tab's label as DRAWN: uppercase, matching the grid's uppercase headers.
/// The width measurement (tiling::render_leaf hit-testing) uses this same value,
/// so the hitboxes stay aligned; `:tab <name>` still matches the raw name.
pub(crate) fn tab_label(t: &Tile, idx: usize) -> String {
    // A workspace's title is its NUMBER. The number is how it is reached —
    // `Alt+3` goes to workspace 3 — so it is the only label that always answers
    // the question the strip is asked, and a strip of names made the operator
    // count along it to work out which digit to press.
    //
    // A name, when there is one, follows the number rather than replacing it:
    // an operator who named a workspace still has to be able to reach it.
    //
    // One definition, and the click map measures with it — see
    // `tab_hit_boxes` — so a name cannot widen the label without the hit box
    // widening too.
    let n = idx + 1;
    match tab_name(t, idx) {
        name if name.is_empty() => n.to_string(),
        name => format!("{n} {}", name.to_uppercase()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::layout::tile::SplitLayout;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;
    use ratatui::widgets::Borders;
    use ratatui::Terminal;

    fn draw(tile: &Tile, w: u16, h: u16) -> String {
        draw_themed(tile, w, h, Theme::dark())
    }

    /// The hit boxes a draw produced, for asking "is what was painted also
    /// clickable" without going through the whole app.
    fn hits_of(tile: &Tile, w: u16, h: u16) -> Vec<LeafHit> {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut hits = Vec::new();
        let mut cx = Ctx::new(Theme::dark(), &mut hits);
        term.draw(|f| render_tree(f, f.area(), tile, true, &mut cx))
            .unwrap();
        hits
    }

    fn draw_themed(tile: &Tile, w: u16, h: u16, theme: Theme) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut hits = Vec::new();
        let mut cx = Ctx::new(theme, &mut hits);
        term.draw(|f| render_tree(f, f.area(), tile, true, &mut cx))
            .unwrap();
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    /// What a leaf draws where its widget's content used to be.
    ///
    /// TEMPORARY — see `render_leaf`. The widget layer was deleted rather than
    /// migrated, so a pane's only content is this placeholder naming the kind
    /// it is bound to. Tests that need to say "this pane drew, that one did
    /// not" identify a pane by this string, because it is the one thing a body
    /// still puts on screen and it differs per kind. When the plugin data layer
    /// lands, these assertions move back onto real widget content (column
    /// headers, rows) and this helper goes away.
    fn placeholder(kind: &str) -> String {
        // The SAME function `render_leaf` calls, not a second copy of the
        // string: a test that spells the placeholder itself passes while the
        // screen says something else.
        super::super::super::widget::kind::no_data_layer(kind)
    }

    /// **`focus parent` shows the container it selected, on every theme.**
    ///
    /// The selection frame was drawn with `theme.edges(true)`, which answers
    /// `Borders::NONE` on a borderless theme. A container has no chrome of its
    /// own to carry the mark instead, so `borders = "none"` left `focus parent`
    /// changing what the next key does and showing nothing — the precise thing
    /// `Ctx::selected`'s doc says the frame exists to prevent.
    #[test]
    fn a_selected_container_is_marked_even_on_a_borderless_theme() {
        let tree = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("health"), Tile::leaf("bots")],
        );
        let mut theme = Theme::dark();
        theme.borders = Borders::NONE;

        let mut term = Terminal::new(TestBackend::new(40, 8)).unwrap();
        let mut hits = Vec::new();
        let mut cx = Ctx::new(theme, &mut hits).selecting(Some(tree.id()));
        term.draw(|f| render_tree(f, f.area(), &tree, true, &mut cx))
            .unwrap();
        let buf = term.backend().buffer().clone();
        let screen: String = (0..buf.area.height)
            .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().to_string())
            .collect();

        assert!(
            screen.contains('║') || screen.contains('═'),
            "the selection is drawn: {screen:?}"
        );
    }

    /// **A pane too small for its content is still a pane you can click.**
    ///
    /// Regression: the below-minimum branch drew its `▢` marker and returned
    /// before any hit box was pushed, so the cells it painted still answered
    /// for whatever was underneath them. Inside the tiled layer that only made
    /// the pane unclickable; over a FLOAT it meant clicking the thing on screen
    /// focused the pane it was covering, which the operator cannot see.
    #[test]
    fn a_pane_drawn_too_small_is_still_clickable() {
        let tree = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("health"), Tile::leaf("bots")],
        );
        let ids: Vec<u64> = match &tree {
            Tile::Split { children, .. } => children.iter().map(Tile::id).collect(),
            _ => unreachable!(),
        };
        // 10 columns across two panes: each lands below `MIN_W`, so both draw
        // the marker rather than their content.
        let hits = hits_of(&tree, 10, 6);
        let hit_ids: Vec<u64> = hits.iter().map(|h| h.id).collect();
        for id in ids {
            assert!(
                hit_ids.contains(&id),
                "a drawn pane registered no hit box: {hit_ids:?}"
            );
        }

        // And the same when the too-small tile is a SPLIT rather than a leaf —
        // a float holding two panes is one `alt-v` away, and matching only
        // `Tile::Leaf` brought the whole defect back for exactly that case.
        let split_hits = hits_of(&tree, 6, 6);
        assert!(
            !split_hits.is_empty(),
            "a too-small SPLIT registered nothing, so clicks fall through it"
        );
    }

    /// **A borderless theme still shows the pane's title.**
    ///
    /// Regression: `inner` was measured from a second block built without the
    /// title the drawn one carries, and `Block::inner` reserves the top row for
    /// a top border *or* a top title. With `borders = "none"` — a documented,
    /// parsed setting — the drawn block put the title on row 0 and the measured
    /// one handed row 0 to the body, which was rendered afterwards and covered
    /// it. Nothing was cut and nothing overflowed; the title was simply painted
    /// and then erased, so the theme that removes the frame also removed the
    /// only thing left saying what the pane was.
    #[test]
    fn a_borderless_theme_does_not_paint_the_body_over_the_title() {
        let mut live = crate::console::layout::tile::WidgetSpec::new("health");
        live.config
            .insert("mode".into(), serde_json::Value::String("LIVE".into()));
        let tile = Tile::Leaf {
            id: Tile::leaf("health").id(),
            name: None,
            widget: live,
        };
        let mut theme = Theme::dark();
        theme.borders = Borders::NONE;
        let f = draw_themed(&tile, 40, 6, theme);

        let rows: Vec<&str> = f.lines().collect();
        assert!(rows[0].contains("LIVE"), "the tag holds row 0: {rows:?}");
        // And the body draws BELOW it rather than over it.
        assert!(
            rows[1..].iter().any(|r| r.contains(&placeholder("health"))),
            "the body draws under the tag: {rows:?}"
        );
    }

    /// The other half of the same rule: a pane with NO tag and no rename must
    /// not pay a row for a title it does not have. `Block::inner` reserves the
    /// top row for an empty title just as readily as a real one, so the fix for
    /// the test above is only correct if the title is left unset when blank.
    #[test]
    fn a_borderless_pane_with_no_tag_uses_every_row() {
        let mut theme = Theme::dark();
        theme.borders = Borders::NONE;
        let f = draw_themed(&Tile::leaf("health"), 40, 6, theme);

        let rows: Vec<&str> = f.lines().collect();
        assert!(
            rows[0].contains(&placeholder("health")),
            "no tag, no reserved row: {rows:?}"
        );
    }

    /// **A pane naming a kind this build does not have says so.**
    ///
    /// A layout file outlives the build that wrote it: it can name a pane whose
    /// node is not installed here, or one removed since. Two things must both
    /// hold, and they pull in opposite directions — the pane KEEPS ITS PLACE
    /// (dropping it would silently rearrange a layout the operator arranged on
    /// purpose) and it must NOT look like every other pane, or a missing node
    /// reads as a merely quiet one.
    ///
    /// `kind::is_known` existed with no caller before this: an unknown kind
    /// rendered identically to a known one, so the guard was a guard nobody
    /// asked.
    #[test]
    fn a_pane_of_an_unknown_kind_draws_as_missing_and_keeps_its_place() {
        let known = Tile::leaf("health");
        let unknown = Tile::leaf("nosuchthing");
        let tree = Tile::split(SplitLayout::Cols, vec![known, unknown]);
        let f = draw(&tree, 100, 8);

        // It says what is wrong, naming the kind so the operator can go and
        // install it or fix the layout file.
        assert!(
            f.contains("nosuchthing") && f.contains("no such widget"),
            "the unknown kind is named and called out: {f}"
        );
        // And it is NOT drawn as the ordinary "waiting for data" placeholder,
        // which is the state it would be indistinguishable from.
        assert!(
            !f.contains(&placeholder("nosuchthing")),
            "a missing widget must not read as an unfed one: {f}"
        );
        // The known pane beside it is unaffected — one bad entry does not take
        // the layout with it.
        assert!(
            f.contains(&placeholder("health")),
            "the pane beside it still draws normally: {f}"
        );
    }

    /// A wide cell occupies the columns it draws, so the cell beside it lands
    /// where the header says it does.
    ///
    /// Widths were counted in CHARACTERS and padded with `{:>w$}`, which counts
    /// the same way — so the error did not cancel: `比特币` was measured as 3,
    /// given 3 columns, and drew 6, pushing everything to its right along.
    #[test]
    fn a_wide_cell_does_not_shift_the_column_beside_it() {
        let rows = vec![
            Row {
                key: "a".into(),
                cells: vec![Cell::text("比特币"), Cell::text("X")],
            },
            Row {
                key: "b".into(),
                cells: vec![Cell::text("abc"), Cell::text("Y")],
            },
        ];
        let theme = Theme::dark();
        let mut term = Terminal::new(TestBackend::new(20, 2)).unwrap();
        term.draw(|f| render_rows(f, f.area(), &rows, &theme, 0, true))
            .unwrap();
        let buf = term.backend().buffer().clone();
        let column_of = |y: u16, want: &str| {
            (0..buf.area.width)
                .find(|&x| buf[(x, y)].symbol() == want)
                .unwrap_or_else(|| panic!("{want} is on the frame"))
        };
        assert_eq!(
            column_of(0, "X"),
            column_of(1, "Y"),
            "the second column starts at the same place in both rows"
        );
    }

    #[test]
    fn blank_root_shows_the_splash() {
        let frame = draw(&Tile::root(), 60, 12);
        assert!(frame.contains("add widget"), "{frame}");
        assert!(frame.contains("help"), "{frame}");
    }

    #[test]
    fn tabbed_draws_tab_strip_and_focused_body() {
        let mut t = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::split(
                    SplitLayout::Cols,
                    vec![Tile::leaf("health"), Tile::leaf("health")],
                )
                .named("monitor"),
                // A DIFFERENT kind, so the two tabs are tellable apart by what
                // they draw — the border carries no name, and two panes of one
                // kind cannot show that the inactive one stayed unrendered.
                Tile::leaf("perf").named("risk"),
            ],
        );
        // focus the first tab (monitor)
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 0;
        }
        let frame = draw(&t, 100, 20);
        assert!(
            frame.contains("MONITOR") && frame.contains("RISK"),
            "tab strip (uppercase): {frame}"
        );
        // Panes are identified by the CONTENT they draw, not by a name on the
        // border — the border no longer carries one. That content is currently
        // the per-kind placeholder (see `placeholder`), which still tells the
        // two tabs apart because their kinds differ.
        // The focused tab's two panes both drew…
        assert_eq!(
            frame.matches(&placeholder("health")).count(),
            2,
            "both panes of the focused tab: {frame}"
        );
        // …and the INACTIVE tab's body did not.
        assert!(
            !frame.contains(&placeholder("perf")),
            "the unfocused tab's body is not drawn: {frame}"
        );
    }

    #[test]
    fn split_divides_space_and_marks_focus() {
        let mut t = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("health"), Tile::leaf("health")],
        );
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 1; // focus the right-hand pane
        }
        let frame = draw(&t, 100, 12);
        // BOTH leaves rendered as bordered boxes. The two panes are the same
        // kind, so they are counted rather than named — the body appearing
        // twice is what says the split drew two of them. (That body is the
        // temporary placeholder of the missing data layer; see `placeholder`.)
        assert_eq!(
            frame.matches(&placeholder("health")).count(),
            2,
            "both halves of the split drew: {frame}"
        );
        // And they drew in DIFFERENT halves — the split divided the space
        // rather than stacking both panes on top of each other.
        let body = placeholder("health");
        let bodies: Vec<usize> = frame
            .lines()
            .flat_map(|l| l.match_indices(&body).map(|(x, _)| x))
            .collect();
        assert_eq!(bodies.len(), 2, "one body per half: {frame}");
        assert!(
            bodies[0] < 50 && bodies[1] >= 50,
            "one body in each half of the 100-column frame: {bodies:?}\n{frame}"
        );
        assert!(
            frame.contains('┌') || frame.contains('│'),
            "borders drawn: {frame}"
        );
    }

    /// Draw and hand back the BUFFER, so a test can ask what colour a cell was.
    fn draw_buf(tile: &Tile, theme: Theme, w: u16, h: u16) -> ratatui::buffer::Buffer {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut hits = Vec::new();
        {
            let mut cx = Ctx::new(theme, &mut hits);
            term.draw(|f| render_tree(f, f.area(), tile, true, &mut cx))
                .unwrap();
        }
        term.backend().buffer().clone()
    }

    /// Every foreground colour drawn in a column band, so a test can ask what
    /// palette one side of a split was rendered with.
    fn fg_colors(buf: &ratatui::buffer::Buffer, x0: u16, x1: u16) -> Vec<Color> {
        let mut out = Vec::new();
        for y in 0..buf.area.height {
            for x in x0..x1.min(buf.area.width) {
                let c = &buf[(x, y)];
                if c.symbol().trim().is_empty() {
                    continue;
                }
                if !out.contains(&c.style().fg.unwrap_or(Color::Reset)) {
                    out.push(c.style().fg.unwrap_or(Color::Reset));
                }
            }
        }
        out
    }

    /// A container's theme override reaches everything INSIDE it and nothing
    /// beside it.
    ///
    /// This is the whole point of hanging the override on a container: an
    /// operator tints one workspace, or one column, and the rest of the console
    /// keeps the palette it had.
    #[test]
    fn a_container_theme_override_reaches_its_subtree_and_stops_there() {
        let tinted = Color::Rgb(255, 0, 255);
        let mut left = Tile::split(SplitLayout::Rows, vec![Tile::leaf("health")]);
        if let Tile::Split { config, .. } = &mut left {
            config.insert(
                "theme".into(),
                serde_json::json!({"text": "#ff00ff", "muted": "#ff00ff"}),
            );
        }
        let t = Tile::split(SplitLayout::Cols, vec![left, Tile::leaf("health")]);

        let buf = draw_buf(&t, Theme::dark(), 100, 12);
        let left_colors = fg_colors(&buf, 1, 48);
        let right_colors = fg_colors(&buf, 52, 99);
        assert!(
            left_colors.contains(&tinted),
            "the overriding container drew with its own text colour: {left_colors:?}"
        );
        assert!(
            !right_colors.contains(&tinted),
            "and its sibling did not: {right_colors:?}"
        );
    }

    /// An override on a container nested inside another wins for its own
    /// subtree — the walk MERGES down, it does not restart from the file.
    #[test]
    fn a_nested_override_wins_over_the_one_it_inherits() {
        let outer_tint = Color::Rgb(255, 0, 255);
        let inner_tint = Color::Rgb(0, 255, 0);
        let mut inner = Tile::split(SplitLayout::Rows, vec![Tile::leaf("health")]);
        if let Tile::Split { config, .. } = &mut inner {
            config.insert(
                "theme".into(),
                serde_json::json!({"text": "#00ff00", "muted": "#00ff00"}),
            );
        }
        let mut outer = Tile::split(SplitLayout::Cols, vec![Tile::leaf("health"), inner]);
        if let Tile::Split { config, .. } = &mut outer {
            config.insert(
                "theme".into(),
                serde_json::json!({"text": "#ff00ff", "muted": "#ff00ff"}),
            );
        }

        let buf = draw_buf(&outer, Theme::dark(), 100, 12);
        let left = fg_colors(&buf, 1, 48);
        let right = fg_colors(&buf, 52, 99);
        assert!(
            left.contains(&outer_tint) && !left.contains(&inner_tint),
            "the outer override holds where nothing overrides it: {left:?}"
        );
        assert!(
            right.contains(&inner_tint) && !right.contains(&outer_tint),
            "and the inner one wins inside itself: {right:?}"
        );
    }

    /// A row BELOW THE FOLD does not size the columns on screen.
    ///
    /// Regression: the widths were measured over every row from `top` to the end
    /// of the list while only `visible` were drawn. A wide value far down the
    /// list padded the first column of every visible row and pushed the later
    /// columns off the pane — and scrolling changed the measurement, so the
    /// table jumped sideways as the wheel moved.
    #[test]
    fn an_offscreen_row_does_not_widen_the_columns_on_screen() {
        let theme = Theme::dark();
        // Two columns. Every visible row is narrow; row 30 is very wide.
        let mut rows: Vec<Row> = (0..40)
            .map(|i| Row {
                key: i.to_string(),
                cells: vec![Cell::text("ab"), Cell::text("SECOND")],
            })
            .collect();
        rows[30].cells[0] = Cell::text("W".repeat(60));

        let draw = |top: usize| {
            let mut term = Terminal::new(TestBackend::new(40, 6)).unwrap();
            term.draw(|f| render_rows(f, f.area(), &rows, &theme, top, true))
                .unwrap();
            let buf = term.backend().buffer().clone();
            let mut out = String::new();
            for y in 0..buf.area.height {
                for x in 0..buf.area.width {
                    out.push_str(buf[(x, y)].symbol());
                }
                out.push('\n');
            }
            out
        };

        // At the top, the wide row is off screen — the second column is drawn.
        let head = draw(0);
        assert!(
            head.contains("SECOND"),
            "an off-screen row must not push the second column off: {head}"
        );

        // And the layout is STABLE across a scroll that does not reach it: the
        // first column stays the same width, so the table does not jump.
        let column_of = |s: &str| {
            s.lines()
                .find(|l| l.contains("SECOND"))
                .and_then(|l| l.find("SECOND"))
        };
        assert_eq!(
            column_of(&head),
            column_of(&draw(1)),
            "the second column did not move"
        );
    }

    /// The FOCUSED pane's frame closes all the way round, even when the theme
    /// asks for fewer edges — and the content area does not move when it does.
    ///
    /// `borders` is how an operator quietens the lattice, but the frame's
    /// remaining job is to say which pane has the keyboard, and three quarters
    /// of a rectangle says that far less clearly than a rectangle.
    #[test]
    fn a_partial_border_still_closes_around_the_focused_pane() {
        let mut theme = Theme::dark();
        theme.borders = Borders::TOP | Borders::RIGHT;
        theme.border_focus_only = false;
        let t = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("health"), Tile::leaf("health")],
        );

        let (frame, hits) = draw_hits(&t, &theme, 100, 12);
        // The focused pane (child 0) has all four; the quiet one does not.
        assert!(frame.contains('└'), "the focused frame is closed: {frame}");
        assert_eq!(
            frame.matches('└').count(),
            1,
            "and only the focused one is: {frame}"
        );

        // The content area is the same for both, so focus does not reflow it.
        assert_eq!(hits.len(), 2);
        assert_eq!(
            (hits[0].inner.width, hits[0].inner.height),
            (hits[1].inner.width, hits[1].inner.height),
            "focused and quiet panes get the same content area"
        );
    }

    /// A `theme` value the renderer cannot read leaves the subtree with what it
    /// inherited — and says nothing, every frame, on purpose.
    #[test]
    fn an_unreadable_override_falls_back_rather_than_failing_the_frame() {
        let mut t = Tile::split(SplitLayout::Cols, vec![Tile::leaf("health")]);
        if let Tile::Split { config, .. } = &mut t {
            config.insert("theme".into(), serde_json::json!({"nonsense": 3}));
        }
        let buf = draw_buf(&t, Theme::dark(), 60, 8);
        let drawn = fg_colors(&buf, 0, 60);
        assert!(
            drawn.contains(&Theme::dark().text) || drawn.contains(&Theme::dark().muted),
            "still drawn with the inherited palette: {drawn:?}"
        );
    }

    /// Draw and hand back the hitboxes too, so a test can ask what content area
    /// each pane was actually given.
    fn draw_hits(tile: &Tile, theme: &Theme, w: u16, h: u16) -> (String, Vec<LeafHit>) {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut hits = Vec::new();
        {
            let mut cx = Ctx::new(*theme, &mut hits);
            term.draw(|f| render_tree(f, f.area(), tile, true, &mut cx))
                .unwrap();
        }
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        (out, hits)
    }

    /// Only the FOCUSED pane wears a frame. Once the panes are placed the frame
    /// says which one has the keyboard, and one drawn frame says that better
    /// than a lattice with a single differently-tinted line in it.
    #[test]
    fn only_the_focused_pane_draws_its_border() {
        let mut t = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("health"), Tile::leaf("health")],
        );
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 1;
        }
        let theme = Theme::dark();
        let (frame, _) = draw_hits(&t, &theme, 100, 12);

        // One box, not two: a `┌` per framed pane.
        assert_eq!(
            frame.matches('┌').count(),
            1,
            "exactly one pane is framed: {frame}"
        );
        // And it is the one with the keyboard — the corner sits in the right
        // half, where the focused pane was laid out.
        let corner = frame
            .lines()
            .find_map(|l| l.find('┌'))
            .expect("a corner is drawn");
        assert!(corner >= 50, "the FOCUSED pane is the framed one: {frame}");
        // Both panes still drew their content — dropping the frame does not
        // drop the body. (That body is the temporary placeholder of the
        // missing data layer; see `placeholder`.)
        assert_eq!(frame.matches(&placeholder("health")).count(), 2, "{frame}");

        // Turning it off puts a frame back around every pane, for an operator
        // who wants the lattice.
        let boxed = Theme {
            border_focus_only: false,
            ..Theme::dark()
        };
        let (all, _) = draw_hits(&t, &boxed, 100, 12);
        assert_eq!(all.matches('┌').count(), 2, "every pane framed: {all}");
    }

    /// The frame's CELLS are reserved whether or not its lines are drawn, so
    /// nothing reflows as focus moves. A frame that appeared and also resized
    /// what it surrounds would re-lay every grid on screen on every `Ctrl-w`.
    #[test]
    fn an_unframed_pane_keeps_the_content_area_a_framed_one_has() {
        let mut t = Tile::split(
            SplitLayout::Cols,
            vec![Tile::leaf("health"), Tile::leaf("health")],
        );
        let theme = Theme::dark();

        let mut inner_by_focus = Vec::new();
        for focus in [0usize, 1] {
            if let Tile::Split { focused, .. } = &mut t {
                *focused = focus;
            }
            let (_, hits) = draw_hits(&t, &theme, 100, 12);
            inner_by_focus.push(
                hits.iter()
                    .map(|h| (h.inner.width, h.inner.height))
                    .collect::<Vec<_>>(),
            );
        }
        assert_eq!(
            inner_by_focus[0], inner_by_focus[1],
            "the content areas do not move when focus does"
        );
        // And they are inset by the frame, focused or not — not handed the
        // border's cells.
        let (_, hits) = draw_hits(&t, &theme, 100, 12);
        for h in &hits {
            assert!(
                h.inner.width < h.outer.width && h.inner.height < h.outer.height,
                "inset by the frame it reserves"
            );
        }
    }

    /// The money-at-risk tag lives ON the border line, so a pane carrying one
    /// keeps its frame whether or not it is focused. A LIVE pane must look live
    /// from across the room; the operator standing somewhere else does not make
    /// it safe.
    #[test]
    fn a_live_pane_keeps_its_frame_when_it_is_not_focused() {
        let mut live = crate::console::layout::tile::WidgetSpec::new("health");
        live.config
            .insert("mode".into(), serde_json::Value::String("LIVE".into()));
        let mut t = Tile::split(
            SplitLayout::Cols,
            vec![
                Tile::Leaf {
                    id: Tile::leaf("health").id(),
                    name: None,
                    widget: live,
                },
                Tile::leaf("health"),
            ],
        );
        if let Tile::Split { focused, .. } = &mut t {
            *focused = 1; // focus the OTHER pane
        }
        let (frame, _) = draw_hits(&t, &Theme::dark(), 100, 12);
        assert!(
            frame.contains("LIVE"),
            "the tag survives losing focus: {frame}"
        );
        assert_eq!(
            frame.matches('┌').count(),
            2,
            "and so does the frame carrying it: {frame}"
        );
    }

    /// TEST is not a badge. With no broker attached every money-path widget
    /// reports Testing, so the tag was on nearly every pane on nearly every
    /// screen — a header that said the same thing about everything, and one
    /// that made LIVE read as just another word in the same slot.
    #[test]
    fn only_live_earns_a_word_on_the_frame() {
        // A money-path widget with an empty snapshot: no broker, so Testing.
        let t = Tile::split(SplitLayout::Cols, vec![Tile::leaf("health")]);
        let (frame, _) = draw_hits(&t, &Theme::dark(), 60, 10);
        assert!(
            !frame.contains("TEST"),
            "no tag for the calm state: {frame}"
        );

        // The amber tint is what remains of it, and it costs no header.
        let mut declared = crate::console::layout::tile::WidgetSpec::new("health");
        declared
            .config
            .insert("mode".into(), serde_json::Value::String("TEST".into()));
        assert_eq!(declared_mode(&declared), Some(DataMode::Testing));

        // LIVE still says so, in words.
        let mut live = crate::console::layout::tile::WidgetSpec::new("health");
        live.config
            .insert("mode".into(), serde_json::Value::String("LIVE".into()));
        let t = Tile::split(
            SplitLayout::Cols,
            vec![Tile::Leaf {
                id: Tile::leaf("health").id(),
                name: None,
                widget: live,
            }],
        );
        let (frame, _) = draw_hits(&t, &Theme::dark(), 60, 10);
        assert!(frame.contains("LIVE"), "money at risk is named: {frame}");
    }

    /// Stacked and Tabbed are DIFFERENT layouts and must look it.
    ///
    /// They shared one renderer, so choosing Stacked changed the tree,
    /// persisted, and drew exactly the same one-row strip — the operator
    /// selected a layout and nothing happened, which reads as the command being
    /// broken rather than the renderer being incomplete.
    #[test]
    fn stacked_stacks_its_titles_where_tabbed_puts_them_in_a_row() {
        let names = ["monitor", "history", "risk"];
        let t = Tile::split(
            SplitLayout::Tabbed,
            vec![
                Tile::leaf("health").named(names[0]),
                Tile::leaf("health").named(names[1]),
                Tile::leaf("health").named(names[2]),
            ],
        );
        let mut stacked = t.clone();
        if let Tile::Split { layout, .. } = &mut stacked {
            *layout = SplitLayout::Stacked;
        }

        let tabbed_frame = draw(&t, 60, 10);
        let stacked_frame = draw(&stacked, 60, 10);
        assert_ne!(
            tabbed_frame, stacked_frame,
            "choosing Stacked has to change what is drawn"
        );

        // TABBED: every title on ONE row.
        let row = tabbed_frame
            .lines()
            .find(|l| l.contains("MONITOR"))
            .expect("a strip");
        for n in names {
            assert!(
                row.contains(&n.to_uppercase()),
                "tabbed puts {n} on the same row: {row:?}"
            );
        }

        // STACKED: each title on its OWN row, in order, above the body.
        let rows: Vec<usize> = names
            .iter()
            .map(|n| {
                stacked_frame
                    .lines()
                    .position(|l| l.contains(&n.to_uppercase()))
                    .unwrap_or_else(|| panic!("{n} is drawn: {stacked_frame}"))
            })
            .collect();
        assert!(
            rows.windows(2).all(|w| w[0] < w[1]),
            "one per row, in order: {rows:?}"
        );
        // The body is the temporary placeholder of the missing data layer; see
        // `placeholder`.
        assert!(
            stacked_frame
                .lines()
                .skip(rows[2] + 1)
                .any(|l| l.contains(&placeholder("health"))),
            "the focused child's body is below the stack: {stacked_frame}"
        );
    }

    /// A stacked split's titles are clickable where they are DRAWN — the click
    /// map used to compute the strip's geometry itself, knew only about a
    /// horizontal row, and measured labels in characters rather than columns.
    /// A STACKED container's hit boxes cover every title it draws — including
    /// the last.
    ///
    /// Regression: the walk handed `tab_hit_boxes` the STRIP, and it re-derives
    /// the row count with `stacked_rows`, which subtracts the body row. Handed a
    /// strip that had already had it subtracted, it returned one box fewer than
    /// was drawn, so the last title of every stacked container was dead to the
    /// mouse and the wheel.
    #[test]
    fn a_stacked_strip_has_a_hit_box_for_every_title_it_draws() {
        let theme = Theme::dark();
        for n in 2..=4usize {
            let kids: Vec<Tile> = (0..n).map(|i| Tile::leaf(format!("w{i}"))).collect();
            let mut t = Tile::split(SplitLayout::Stacked, kids);
            if let Tile::Split { children, .. } = &t {
                let ids: Vec<u64> = children.iter().map(Tile::id).collect();
                let mut hits = Vec::new();
                let mut term = Terminal::new(TestBackend::new(60, 20)).unwrap();
                let mut leaf = Vec::new();
                {
                    let mut cx = Ctx::new(theme, &mut leaf).tabbing(&mut hits);
                    term.draw(|f| render_tree(f, f.area(), &t, true, &mut cx))
                        .unwrap();
                }
                let got: Vec<u64> = hits.iter().map(|&(.., id)| id).collect();
                assert_eq!(got, ids, "every one of the {n} titles is clickable");
            }
            // Silence the unused-mut warning on the branch that never runs.
            let _ = &mut t;
        }
    }

    /// A tabbed strip's hit boxes stay INSIDE the strip.
    ///
    /// Regression: they were emitted for every child with `x` growing unbounded.
    /// Harmless while only the root's full-width strip was collected; with strips
    /// collected at every depth, a narrow column's tabs claimed cells belonging to
    /// the pane on its right, and a click there selected a tab instead.
    #[test]
    fn tab_hit_boxes_do_not_reach_past_their_strip() {
        let kids: Vec<Tile> = (0..6)
            .map(|i| Tile::leaf("health").named(format!("a-long-tab-name-{i}")))
            .collect();
        // A narrow strip: the labels cannot all fit.
        let area = Rect::new(0, 0, 30, 1);
        let boxes = tab_hit_boxes(&kids, area, false);
        assert!(!boxes.is_empty(), "some tabs fit");
        for (x0, x1, _, _) in boxes {
            assert!(x0 < area.x + area.width, "a box starts inside: {x0}");
            assert!(
                x1 < area.x + area.width,
                "and ends inside: {x1} past {}",
                area.width
            );
        }
    }

    #[test]
    fn tab_hit_boxes_follow_the_layout_and_measure_in_columns() {
        let kids = vec![
            Tile::leaf("health").named("monitor"),
            Tile::leaf("health").named("history"),
        ];
        let area = Rect::new(0, 0, 60, 10);

        // Tabbed: side by side on one row, each box covering its own label.
        let across = tab_hit_boxes(&kids, area, false);
        assert_eq!(across.len(), 2);
        assert!(across.iter().all(|(_, _, y, _)| *y == area.y));
        assert!(across[0].1 < across[1].0, "no overlap: {across:?}");

        // Stacked: a full-width bar per child, one row apart.
        let down = tab_hit_boxes(&kids, area, true);
        assert_eq!(down.len(), 2);
        assert_eq!(down[0].2 + 1, down[1].2, "one row apart: {down:?}");
        assert!(down
            .iter()
            .all(|(x0, x1, _, _)| *x0 == area.x && *x1 == area.x + area.width - 1));

        // Measured in COLUMNS: a wide-script name is twice as many cells as it
        // is characters, and a hit map counting characters puts every box after
        // it out of step with what was drawn.
        let wide = vec![
            Tile::leaf("health").named("监控盘"),
            Tile::leaf("health").named("risk"),
        ];
        let boxes = tab_hit_boxes(&wide, area, false);
        let drawn = super::super::super::paint::text::cols(&tab_label(&wide[0], 0)) as u16 + 2;
        assert_eq!(
            boxes[0].1 - boxes[0].0 + 1,
            drawn,
            "the box is as wide as the label DRAWS"
        );
        assert!(boxes[1].0 > boxes[0].1, "and the next starts after it");

        // A stack never takes the whole pane: the focused child needs a body.
        let many: Vec<Tile> = (0..9)
            .map(|i| Tile::leaf("health").named(format!("p{i}")))
            .collect();
        let cramped = tab_hit_boxes(&many, Rect::new(0, 0, 60, 4), true);
        assert_eq!(cramped.len(), 3, "titles never fill the pane: {cramped:?}");
    }

    #[test]
    fn too_small_shows_marker() {
        let frame = draw(&Tile::leaf("health"), 4, 2);
        assert!(frame.contains('▢'), "{frame}");
    }

    /// A widget's DECLARED mode may make the frame louder, never calmer. The
    /// border is the signal that real money is at risk; a word typed into a
    /// config must not be able to paint over what the broker state says.
    #[test]
    fn a_declared_mode_can_only_raise_the_alarm() {
        // Louder: a widget marked LIVE over data the system calls testing.
        assert!(danger(DataMode::Live) > danger(DataMode::Paper));
        assert!(danger(DataMode::Paper) > danger(DataMode::Testing));
        assert!(danger(DataMode::Testing) > danger(DataMode::Other));

        let mut spec = crate::console::layout::tile::WidgetSpec::new("health");
        for (word, want) in [
            ("TRAIN", DataMode::Testing),
            ("TEST", DataMode::Testing),
            ("PAPER", DataMode::Paper),
            ("LIVE", DataMode::Live),
        ] {
            spec.config
                .insert("mode".into(), serde_json::Value::String(word.into()));
            assert_eq!(declared_mode(&spec), Some(want), "{word}");
        }
        // A word that is not a mode declares nothing rather than guessing.
        spec.config
            .insert("mode".into(), serde_json::Value::String("SAFE".into()));
        assert_eq!(declared_mode(&spec), None);
    }
}
