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
use super::widget::Snapshot;
use quant::core::Result;

/// The layout file: `<config>/console/tree.json`.
fn tree_path() -> PathBuf {
    quant::paths::config_dir().join("console").join("tree.json")
}

/// How long the input poll waits before an idle tick.
const POLL: Duration = Duration::from_millis(200);
/// How often visible widgets are re-fetched.
const REFRESH: Duration = Duration::from_secs(3);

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
        let chord = Chord::from_event(&k);
        match self.keymap.resolve("normal", &mut self.pending, chord) {
            Resolve::Action { name, count } => self.do_action(&name, count),
            Resolve::Pending | Resolve::None => {}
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
            // split/add drop an empty placeholder until the picker lands (3d+).
            "split-rows" => self
                .tree
                .wrap_split(SplitLayout::Rows, WidgetSpec::new("empty")),
            "split-cols" => self
                .tree
                .wrap_split(SplitLayout::Cols, WidgetSpec::new("empty")),
            "add" => self.tree.add_widget(WidgetSpec::new("empty")),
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

    /// The routes the visible widgets need this frame.
    pub fn data_needs(&self) -> Vec<String> {
        visible_routes(&self.tree)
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
        f.render_widget(
            ratatui::widgets::Block::default().style(self.theme.base()),
            f.area(),
        );
        let [body, bar] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(f.area());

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
    }
}

/// Run the tiling console against the resolved server. Loads the saved layout
/// (blank on first run), drives the event loop with the async fetch layer, and
/// saves the layout on exit. NOT yet the live `Command::Console` entry — the
/// cutover is the final stage.
pub async fn run(url: Option<&str>) -> Result<()> {
    let client = Client::resolve(url);
    let path = tree_path();
    let loaded = persist::load(&path);
    let mut app = App::new(loaded.tree);
    app.read_only = loaded.read_only;
    if let Some(note) = loaded.note {
        app.status = (note, Severity::Warn);
    }
    let mut fetcher = Fetcher::new(client);

    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app, &mut fetcher);
    ratatui::restore();

    // Persist the layout on exit unless another console owns the file.
    if !app.read_only {
        let _ = persist::save(&path, &app.tree);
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
        // Fold any completed fetches — a change re-renders.
        if fetcher.drain(&mut app.snapshot) {
            app.dirty = true;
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
    fn ctrl_w_v_splits_and_focus_moves() {
        let mut app = sample_app();
        app.handle_key(key(KeyCode::Char('w'), true));
        assert!(app.pending.is_active(), "Ctrl-w pending");
        app.handle_key(key(KeyCode::Char('v'), false)); // split cols
                                                        // the tab now holds a Cols split of [bots, empty]; focus on the new one
        assert!(matches!(app.tree.focused_leaf(),
            Some(Tile::Leaf { widget, .. }) if widget.kind == "empty"));
        // Ctrl-w h focuses left → back to bots
        app.handle_key(key(KeyCode::Char('w'), true));
        app.handle_key(key(KeyCode::Char('h'), false));
        assert!(matches!(app.tree.focused_leaf(),
            Some(Tile::Leaf { widget, .. }) if widget.kind == "bots"));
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
