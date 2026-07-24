//! The tiling console app (build stage 3d) — owns the Tile tree and turns key
//! events into tree mutations, then renders. Pure logic here (dispatch +
//! render); the async fetch layer and the live event loop wrap it in a later
//! step. The current `quant console` is unchanged until the final cutover.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyEvent, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::data::Client;
use super::fetch::{visible_routes, Fetcher};
use super::persist;
use super::render::render_tree;
use super::theme::{Severity, Theme};
use super::tile::{Dir, SplitLayout, Tile, WidgetSpec};
use super::trie::{Chord, Keymap, Pending, Resolve};
use super::widget::{self, Snapshot};
use quant::core::Result;

/// The layout file: `<config>/console/tree.json`.
fn tree_path() -> PathBuf {
    quant::paths::config_dir().join("console").join("tree.json")
}

/// How long the input poll waits before an idle tick.
const POLL: Duration = Duration::from_millis(200);
/// How often visible widgets are re-fetched.
const REFRESH: Duration = Duration::from_secs(3);
/// No successful fetch within this long → the truth is stale (server not
/// responding). Safety truth going quiet must be visible.
const STALE: Duration = Duration::from_secs(9);
/// Startup grace before "no data yet" reads as unreachable rather than
/// connecting.
const GRACE: Duration = Duration::from_secs(4);
/// Safety data is fetched ALWAYS, regardless of which widgets are placed
/// (tiling.md §10 — safety visibility is not optional).
const SAFETY_ROUTES: [&str; 2] = ["/account", "/brokers"];

/// Server reachability, for the safety indicator.
#[derive(Clone, Copy, PartialEq)]
enum Reach {
    Connecting,
    Ok,
    Stale,
    Unreachable,
}

/// The minimum safety signal — derived from /account + /brokers, never
/// optional, never pausable.
struct Safety {
    reach: Reach,
    kill_ok: bool,
    live: bool,
    equity: String,
}

/// What a pending pick will do once a widget kind is chosen.
#[derive(Clone, Copy)]
enum Place {
    Add,
    SplitRows,
    SplitCols,
}

/// The `Ctrl-w n` widget picker (modal): choose a kind to place.
struct Picker {
    items: Vec<String>,
    sel: usize,
    place: Place,
}

/// The console application state.
pub struct App {
    pub tree: Tile,
    pub keymap: Keymap,
    pub pending: Pending,
    pub theme: Theme,
    pub snapshot: Snapshot,
    pub status: (String, Severity),
    pub help: bool,
    pub dirty: bool,
    pub quit: bool,
    /// Layout edits don't persist in read-only mode (another console owns the
    /// file, or the file is newer than this build).
    pub read_only: bool,
    /// The modal widget picker, when open.
    picker: Option<Picker>,
    /// When the app started (staleness grace) and the last successful fetch.
    started: Instant,
    pub last_ok: Option<Instant>,
}

impl App {
    pub fn new(tree: Tile) -> App {
        App {
            tree,
            keymap: Keymap::default(),
            pending: Pending::default(),
            theme: Theme::dark(),
            snapshot: Snapshot::default(),
            status: ("Ctrl-w n add · : search · F1 help".into(), Severity::Info),
            help: false,
            dirty: true,
            quit: false,
            read_only: false,
            picker: None,
            started: Instant::now(),
            last_ok: None,
        }
    }

    /// Derive the minimum safety signal from the snapshot + reachability.
    fn safety(&self) -> Safety {
        let acct = self.snapshot.get("/account");
        let reach = match acct {
            Some(_) => match self.last_ok {
                Some(t) if t.elapsed() > STALE => Reach::Stale,
                _ => Reach::Ok,
            },
            None => {
                if self.started.elapsed() < GRACE {
                    Reach::Connecting
                } else {
                    Reach::Unreachable
                }
            }
        };
        let (kill_ok, equity) = match acct {
            Some(a) => (
                !a.get("kill_switch")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                a.get("equity")
                    .and_then(|v| v.as_str())
                    .unwrap_or("—")
                    .to_string(),
            ),
            None => (true, "—".to_string()),
        };
        let live = self
            .snapshot
            .get("/brokers")
            .and_then(|v| v.get("brokers"))
            .and_then(|v| v.as_array())
            .map(|bs| {
                bs.iter().any(|b| {
                    b.get("connected")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                        && !b.get("paper").and_then(|v| v.as_bool()).unwrap_or(true)
                })
            })
            .unwrap_or(false);
        Safety {
            reach,
            kill_ok,
            live,
            equity,
        }
    }

    /// Route one key: an open help overlay eats the next key; otherwise resolve
    /// through the trie — an Action drives a tree verb, Pending waits (which-key
    /// shows), None falls through (to the focused widget, once widgets are
    /// stateful).
    pub fn handle_key(&mut self, k: KeyEvent) {
        self.dirty = true;
        if self.help {
            self.help = false;
            return;
        }
        if self.picker.is_some() {
            self.picker_key(k.code);
            return;
        }
        let chord = Chord::from_event(&k);
        match self.keymap.resolve("normal", &mut self.pending, chord) {
            Resolve::Action { name, count } => self.do_action(&name, count),
            Resolve::Pending | Resolve::None => {}
        }
    }

    /// Open the widget picker for a pending placement.
    fn open_picker(&mut self, place: Place) {
        self.picker = Some(Picker {
            items: widget::catalog().iter().map(|s| s.to_string()).collect(),
            sel: 0,
            place,
        });
    }

    /// Keys while the picker is open: j/k move, Enter places, Esc cancels.
    fn picker_key(&mut self, code: crossterm::event::KeyCode) {
        use crossterm::event::KeyCode;
        let Some(picker) = &mut self.picker else {
            return;
        };
        match code {
            KeyCode::Esc => self.picker = None,
            KeyCode::Char('j') | KeyCode::Down => {
                picker.sel = (picker.sel + 1).min(picker.items.len().saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => {
                picker.sel = picker.sel.saturating_sub(1);
            }
            KeyCode::Enter => {
                let Some(kind) = picker.items.get(picker.sel).cloned() else {
                    self.picker = None;
                    return;
                };
                let place = picker.place;
                self.picker = None;
                match place {
                    Place::Add => self.tree.add_widget(WidgetSpec::new(kind)),
                    Place::SplitRows => {
                        self.tree
                            .wrap_split(SplitLayout::Rows, WidgetSpec::new(kind));
                    }
                    Place::SplitCols => {
                        self.tree
                            .wrap_split(SplitLayout::Cols, WidgetSpec::new(kind));
                    }
                }
            }
            _ => {}
        }
    }

    fn do_action(&mut self, name: &str, count: Option<u32>) {
        let n = i16::try_from(count.unwrap_or(1)).unwrap_or(1).max(1);
        let step = 50_i16.saturating_mul(n);
        match name {
            "focus-left" => drop(self.tree.focus_dir(Dir::Left)),
            "focus-right" => drop(self.tree.focus_dir(Dir::Right)),
            "focus-up" => drop(self.tree.focus_dir(Dir::Up)),
            "focus-down" => drop(self.tree.focus_dir(Dir::Down)),
            "move-left" => drop(self.tree.move_focused(Dir::Left)),
            "move-right" => drop(self.tree.move_focused(Dir::Right)),
            "move-up" => drop(self.tree.move_focused(Dir::Up)),
            "move-down" => drop(self.tree.move_focused(Dir::Down)),
            // split/add open the widget picker; the chosen kind is placed.
            "split-rows" => self.open_picker(Place::SplitRows),
            "split-cols" => self.open_picker(Place::SplitCols),
            "add" => self.open_picker(Place::Add),
            "close" => drop(self.tree.close_focused()),
            "equalize" => drop(self.tree.equalize_focused()),
            "resize-grow" => drop(self.tree.resize_focused(Dir::Right, step)),
            "resize-shrink" => drop(self.tree.resize_focused(Dir::Right, -step)),
            "layout-tabbed" => drop(self.tree.set_parent_layout(SplitLayout::Tabbed)),
            "layout-stacked" => drop(self.tree.set_parent_layout(SplitLayout::Stacked)),
            "tab-next" => self.cycle_root_tab(1),
            "tab-prev" => self.cycle_root_tab(-1),
            "help" => self.help = true,
            "quit" => self.quit = true,
            _ => {}
        }
    }

    /// The routes to fetch: the visible widgets' needs PLUS the always-on
    /// safety routes (safety data is never optional).
    pub fn data_needs(&self) -> Vec<String> {
        let mut routes = visible_routes(&self.tree);
        for r in SAFETY_ROUTES {
            if !routes.iter().any(|x| x == r) {
                routes.push(r.to_string());
            }
        }
        routes
    }

    /// Cycle the root Tabbed container's active tab (gt / gT).
    fn cycle_root_tab(&mut self, delta: i32) {
        if let Tile::Split {
            children, focused, ..
        } = &mut self.tree
        {
            let n = children.len();
            if n > 0 {
                *focused = ((*focused as i32 + delta).rem_euclid(n as i32)) as usize;
            }
        }
    }

    pub fn render(&self, f: &mut Frame) {
        use ratatui::layout::Rect;
        f.render_widget(
            ratatui::widgets::Block::default().style(self.theme.base()),
            f.area(),
        );
        let safety = self.safety();
        let danger = !safety.kill_ok
            || safety.live
            || matches!(safety.reach, Reach::Unreachable | Reach::Stale);
        let [top, banner, body, bar] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(u16::from(danger)),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(f.area());

        // --- top: permanent safety indicator (right edge) ---
        let (ind_text, ind_sev) = match safety.reach {
            Reach::Ok => (
                format!(
                    "{} · kill:{} · ${} ",
                    if safety.live { "LIVE" } else { "PAPER" },
                    if safety.kill_ok { "ok" } else { "TRIPPED" },
                    safety.equity
                ),
                if safety.kill_ok && !safety.live {
                    Severity::Ok
                } else {
                    Severity::Warn
                },
            ),
            Reach::Stale => ("⚠ data stale ".to_string(), Severity::Error),
            Reach::Unreachable => ("⚠ server unreachable ".to_string(), Severity::Error),
            Reach::Connecting => ("connecting… ".to_string(), Severity::Info),
        };
        let iw = ind_text.chars().count() as u16;
        if top.width > iw {
            let right = Rect {
                x: top.right() - iw,
                y: top.y,
                width: iw,
                height: 1,
            };
            f.render_widget(
                Paragraph::new(ind_text).style(self.theme.status(ind_sev)),
                right,
            );
        }

        // --- danger banner: forced, un-dismissable while the condition holds ---
        if danger {
            let reason = if !safety.kill_ok {
                "KILL SWITCH TRIPPED"
            } else if safety.live {
                "LIVE BROKER ARMED"
            } else if safety.reach == Reach::Unreachable {
                "SERVER UNREACHABLE"
            } else {
                "DATA STALE — server not responding"
            };
            f.render_widget(
                Paragraph::new(format!(" ⚠ {reason} ")).style(self.theme.status(Severity::Error)),
                banner,
            );
        }

        render_tree(f, body, &self.tree, true, &self.theme, &self.snapshot);

        // Bottom line: a building key sequence (which-key preview) wins;
        // otherwise the status message.
        if self.pending.is_active() {
            let hints = self.keymap.which_key("normal", &self.pending);
            let text: String = hints
                .iter()
                .take(8)
                .map(|(k, h)| format!("{k}:{h}"))
                .collect::<Vec<_>>()
                .join("  ");
            f.render_widget(
                Paragraph::new(Line::styled(format!(" … {text}"), self.theme.focus())),
                bar,
            );
        } else {
            let (msg, sev) = &self.status;
            f.render_widget(
                Paragraph::new(format!(" {msg}")).style(self.theme.status(*sev)),
                bar,
            );
        }

        if let Some(picker) = &self.picker {
            self.render_picker(f, picker);
        }
    }

    fn render_picker(&self, f: &mut Frame, picker: &Picker) {
        use ratatui::layout::Rect;
        use ratatui::widgets::{Block, BorderType, Borders, Clear};
        let area = f.area();
        let w = 34u16.min(area.width.saturating_sub(4));
        let h = (picker.items.len() as u16 + 2).min(area.height.saturating_sub(2));
        let rect = Rect {
            x: (area.width.saturating_sub(w)) / 2,
            y: (area.height.saturating_sub(h)) / 2,
            width: w,
            height: h,
        };
        f.render_widget(Clear, rect);
        let block = Block::default()
            .title(" add widget ")
            .title_style(self.theme.title())
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(self.theme.border(true))
            .style(self.theme.panel());
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        let lines: Vec<Line> = picker
            .items
            .iter()
            .enumerate()
            .map(|(i, kind)| {
                if i == picker.sel {
                    Line::styled(format!("▸ {kind}"), self.theme.focus())
                } else {
                    Line::raw(format!("  {kind}"))
                }
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
    }
}

/// Run the tiling console against the resolved server. Loads the saved layout
/// (blank on first run), drives the event loop with the async fetch layer, and
/// saves the layout on exit. NOT yet the live `Command::Console` entry — the
/// cutover is the final stage.
pub async fn run(url: Option<&str>) -> Result<()> {
    let client = Client::resolve(url);
    let path = tree_path();
    let lock = persist::lock_path(&path);
    // Single-instance write-lock: a second console runs read-only rather than
    // clobbering the first's layout (tiling.md §6).
    let have_write = persist::try_acquire(&lock);
    let loaded = persist::load(&path);
    let mut app = App::new(loaded.tree);
    // Overlay the operator's local keybindings (tiling.md §9a).
    let kb_path = quant::paths::config_dir()
        .join("console")
        .join("keybindings.json");
    if let Ok(text) = std::fs::read_to_string(&kb_path) {
        app.keymap.overlay(super::trie::load_bindings(&text));
    }
    app.read_only = loaded.read_only || !have_write;
    if let Some(note) = loaded.note {
        app.status = (note, Severity::Warn);
    } else if !have_write {
        app.status = (
            "layout read-only — another console owns it".into(),
            Severity::Warn,
        );
    }
    let mut fetcher = Fetcher::new(client);

    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app, &mut fetcher);
    ratatui::restore();

    // Persist the layout on exit unless read-only; release the lock if held.
    if !app.read_only {
        let _ = persist::save(&path, &app.tree);
    }
    if have_write {
        persist::release(&lock);
    }
    result
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    fetcher: &mut Fetcher,
) -> Result<()> {
    let oops = crate::tui_plugin::oops;
    let mut last_refresh = Instant::now() - REFRESH; // fetch immediately
    loop {
        if app.dirty {
            terminal.draw(|f| app.render(f)).map_err(oops)?;
            app.dirty = false;
        }
        // Schedule fetches for the visible widgets on the idle cadence.
        if last_refresh.elapsed() >= REFRESH {
            fetcher.request(&app.data_needs());
            last_refresh = Instant::now();
        }
        // Fold any completed fetches — a success proves reachability and
        // re-renders.
        if fetcher.drain(&mut app.snapshot) {
            app.dirty = true;
            app.last_ok = Some(Instant::now());
        }
        if event::poll(POLL).map_err(oops)? {
            match event::read().map_err(oops)? {
                Event::Key(k) if k.kind != KeyEventKind::Release => app.handle_key(k),
                Event::Resize(..) => app.dirty = true,
                _ => {}
            }
        }
        if app.quit {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEventKind, KeyEventState, KeyModifiers};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn key(code: KeyCode, ctrl: bool) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: if ctrl {
                KeyModifiers::CONTROL
            } else {
                KeyModifiers::NONE
            },
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn sample_app() -> App {
        let tree = Tile::split(
            SplitLayout::Tabbed,
            vec![Tile::leaf("bots").named("monitor")],
        );
        let mut app = App::new(tree);
        app.snapshot.insert(
            "/bots",
            serde_json::json!({"bots":[{"name":"band1","instrument":"BTC-USD","state":"RUNNING","position":"0.02"}]}),
        );
        app
    }

    fn frame(app: &App, w: u16, h: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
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

    #[test]
    fn renders_tab_and_widget_rows() {
        let app = sample_app();
        let f = frame(&app, 100, 16);
        assert!(f.contains("monitor"), "tab strip: {f}");
        assert!(
            f.contains("band1") && f.contains("RUNNING"),
            "widget rows: {f}"
        );
    }

    #[test]
    fn ctrl_w_v_splits_via_picker_and_focus_moves() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('w'), true));
        assert!(app.pending.is_active(), "Ctrl-w pending");
        app.handle_key(key(KeyCode::Char('v'), false)); // split cols -> picker
        assert!(app.picker.is_some(), "split opens the picker");
        let first = widget::catalog()[0].to_string();
        app.handle_key(key(KeyCode::Enter, false)); // pick the first catalog item
                                                    // the tab now holds a Cols split; focus on the newly placed widget
        assert!(matches!(app.tree.focused_leaf(),
            Some(Tile::Leaf { widget, .. }) if widget.kind == first));
        // Ctrl-w h focuses left -> a different node
        let before = app.tree.focused_leaf().map(Tile::id);
        app.handle_key(key(KeyCode::Char('w'), true));
        app.handle_key(key(KeyCode::Char('h'), false));
        assert_ne!(app.tree.focused_leaf().map(Tile::id), before, "focus moved");
    }

    #[test]
    fn ctrl_w_n_opens_picker_and_places_chosen_widget() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('w'), true));
        app.handle_key(key(KeyCode::Char('n'), false)); // add → picker opens
        assert!(app.picker.is_some());
        let f = frame(&app, 100, 16);
        assert!(f.contains("add widget"), "picker overlay: {f}");
        // walk down to the "runs" catalog entry, then place it
        let target = "runs";
        let idx = widget::catalog().iter().position(|k| *k == target).unwrap();
        for _ in 0..idx {
            app.handle_key(key(KeyCode::Char('j'), false));
        }
        app.handle_key(key(KeyCode::Enter, false));
        assert!(app.picker.is_none(), "picker closed");
        // a 'runs' leaf was added beside the original 'bots'
        let mut kinds = Vec::new();
        fn walk(t: &Tile, out: &mut Vec<String>) {
            match t {
                Tile::Leaf { widget, .. } => out.push(widget.kind.clone()),
                Tile::Split { children, .. } => children.iter().for_each(|c| walk(c, out)),
            }
        }
        walk(&app.tree, &mut kinds);
        assert!(
            kinds.contains(&target.to_string()),
            "placed runs: {kinds:?}"
        );
    }

    #[test]
    fn safety_indicator_and_banner_reflect_account_state() {
        let mut app = sample_app();
        // No data yet → connecting (grace), no danger banner.
        let f = frame(&app, 100, 16);
        assert!(f.contains("connecting"), "{f}");

        // Paper, kill ok → PAPER indicator, no banner.
        app.snapshot.insert(
            "/account",
            serde_json::json!({"equity": "10412.50", "kill_switch": false}),
        );
        app.snapshot
            .insert("/brokers", serde_json::json!({"brokers": []}));
        let f = frame(&app, 100, 16);
        assert!(f.contains("PAPER") && f.contains("kill:ok"), "{f}");
        assert!(!f.contains("TRIPPED") && !f.contains("⚠"), "no banner: {f}");

        // Kill tripped → forced red banner.
        app.snapshot.insert(
            "/account",
            serde_json::json!({"equity": "10412.50", "kill_switch": true}),
        );
        let f = frame(&app, 100, 16);
        assert!(f.contains("KILL SWITCH TRIPPED"), "danger banner: {f}");
    }

    #[test]
    fn live_broker_forces_the_banner() {
        let mut app = sample_app();
        app.snapshot.insert(
            "/account",
            serde_json::json!({"equity": "1", "kill_switch": false}),
        );
        app.snapshot.insert(
            "/brokers",
            serde_json::json!({"brokers": [{"connected": true, "paper": false}]}),
        );
        let f = frame(&app, 100, 16);
        assert!(f.contains("LIVE") && f.contains("LIVE BROKER ARMED"), "{f}");
    }

    #[test]
    fn safety_routes_are_always_fetched() {
        let app = sample_app(); // one bots widget
        let needs = app.data_needs();
        assert!(needs.contains(&"/account".to_string()));
        assert!(needs.contains(&"/brokers".to_string()));
        assert!(needs.contains(&"/bots".to_string()));
    }

    #[test]
    fn picker_esc_cancels() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('w'), true));
        app.handle_key(key(KeyCode::Char('n'), false));
        app.handle_key(key(KeyCode::Esc, false));
        assert!(app.picker.is_none());
    }

    #[test]
    fn which_key_preview_appears_while_pending() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('w'), true));
        let f = frame(&app, 100, 16);
        assert!(f.contains("…"), "which-key preview: {f}");
    }

    #[test]
    fn f1_toggles_help_and_q_quits_via_close_guarded() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::F(1), false));
        assert!(app.help);
        app.handle_key(key(KeyCode::Char('x'), false)); // any key closes help
        assert!(!app.help);
        // Ctrl-w q closes the focused pane (down to empty root, exempt).
        app.handle_key(key(KeyCode::Char('w'), true));
        app.handle_key(key(KeyCode::Char('q'), false));
        assert!(matches!(app.tree, Tile::Split { ref children, .. } if children.is_empty()));
    }
}
