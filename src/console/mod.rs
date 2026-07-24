//! `quant console` — the schema-driven operator console, on ratatui.
//!
//! Composition (each layer reusable, every visual element traced to schema):
//! [`theme`] semantic color tokens → [`keymap`] bindings-as-data (+ database
//! `keybinding` overrides) → [`data`] the client, schema-generated forms, and
//! the [`data::GraphOp`] mutation funnel → [`app`] the state machine and
//! immediate-mode renderer.
//!
//! Dynamic: an idle tick re-polls the API (records changed by the watcher or
//! another operator appear live, cursor preserved). Responsive: the layout is
//! constraint-driven per frame — the nav rail scales with the terminal and
//! collapses on narrow screens; resizes reflow on the next draw.

pub mod app;
pub mod data;
pub mod keymap;
pub mod theme;
// The tiling tree (build stage 1) + mutation verbs (2a). Pure algebra, not yet
// wired to the UI — allowed dead code until the render stage consumes it.
#[allow(dead_code)]
pub mod tile;
// The sequence-trie keymap (build stage 2b). Not yet wired to the event loop.
#[allow(dead_code)]
pub mod trie;
// Layout persistence — tree.json (build stage 3a). Not yet wired to the app.
#[allow(dead_code)]
pub mod persist;
// Rendering the Tile tree (build stage 3b). Not yet wired to the app.
#[allow(dead_code)]
pub mod render;
// The Widget trait + built-in widgets (build stage 3c). Not yet wired.
#[allow(dead_code)]
pub mod widget;
// The async fetch layer for the tiling console (build stage 3d-ii).
#[allow(dead_code)]
pub mod fetch;
// The tiling console app — dispatch + render + live loop (build stage 3d).
// Not yet the live entry point (Command::Console still uses the current
// console); the cutover is the final stage.
#[allow(dead_code)]
pub mod tiling;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyEventKind};

use quant::core::Result;

use app::{App, Pane};
use theme::Severity;

/// How long the input poll waits before an idle tick.
const POLL: Duration = Duration::from_millis(200);
/// How often an idle console re-polls the API for fresh data.
const REFRESH: Duration = Duration::from_secs(3);

/// Run the console against the resolved server (`--url` → `QUANT_SERVER` →
/// local session → default).
pub async fn run(url_flag: Option<&str>) -> Result<()> {
    let client = data::Client::resolve(url_flag);
    let mut app = App {
        client,
        truth: None,
        prev_nums: BTreeMap::new(),
        ticks: BTreeMap::new(),
        command: None,
        keymap: keymap::Keymap::default(),
        theme: theme::Theme::dark(),
        nodes: Vec::new(),
        types: Vec::new(),
        records: BTreeMap::new(),
        sel: 0,
        in_pane: false,
        pane: Pane::Message("loading…".into()),
        status: (
            "? help · keys map to graph transformations".into(),
            Severity::Info,
        ),
        dirty: false,
        pending_cancel: false,
        help: false,
        quit: false,
    };

    // First fetch before entering the alternate screen, so a dead server fails
    // as a plain error message, not a corrupted terminal.
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(app.client.list_types())
    })?;
    app.reload_all();

    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let oops = crate::tui_plugin::oops;
    let mut last_refresh = Instant::now();
    loop {
        terminal.draw(|f| app::render(app, f)).map_err(oops)?;
        if event::poll(POLL).map_err(oops)? {
            match event::read().map_err(oops)? {
                Event::Key(k) if k.kind != KeyEventKind::Release => app.handle_key(k),
                // A resize needs no handling: the next draw re-runs the
                // constraint layout against the new frame area.
                _ => {}
            }
        } else if last_refresh.elapsed() >= REFRESH {
            app.tick_refresh();
            last_refresh = Instant::now();
        }
        if app.quit {
            return Ok(());
        }
    }
}
