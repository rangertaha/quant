//! `quantui` — the operator console.
//!
//! A client, not an engine. It reads and writes through the control plane of a
//! running `quant serve`; nothing here can open the catalogue, the event store,
//! or the auth database, because the crate that knows how to do those things is
//! not a dependency (see Cargo.toml).
//!
//! One command, because there is one thing to run. The console is an i3-style
//! tiling window manager over widgets: the operator builds the view they want
//! out of panes rather than choosing between prebuilt screens. The older
//! single-purpose TUIs that used to ship alongside it — a fixed bot table and a
//! plugin config form, both hand-drawn in raw crossterm — were removed rather
//! than ported: their content is a widget in a pane now.

mod client;
mod console;
mod term;

use clap::Parser;

#[derive(Parser, Debug)]
#[command(
    name = "quantui",
    version,
    about = "The operator console for quant",
    long_about = "The i3-style tiling operator console for a running `quant serve`.\n\n\
                  The server endpoint is discovered automatically: an explicit --url, \
                  then QUANT_SERVER, then a session file published by a server running \
                  as this user, then http://127.0.0.1:8088. The bearer token comes from \
                  QUANT_TOKEN or that same session file.",
    after_help = "KEYS: Ctrl-w n add widget \u{b7} Ctrl-w s/v split \u{b7} Ctrl-w h/j/k/l focus \u{b7} \
                  gt tab \u{b7} F1 help \u{b7} Ctrl-w q close \u{b7} Ctrl-w Q (or :q) quit"
)]
struct Cli {
    /// Server URL [default: session/QUANT_SERVER/localhost]
    #[arg(long, value_name = "URL")]
    url: Option<String>,

    /// Config directory holding `console/` [default: the per-user config dir].
    /// Missing files in it are created with their defaults on startup.
    #[arg(long, value_name = "DIR")]
    config: Option<std::path::PathBuf>,

    /// Layout profile — an independent, separately-saved workspace. Run several
    /// consoles at once, one per profile. Keybindings, theme, and widget scripts
    /// stay shared. [default: the unnamed default layout]
    #[arg(long, short = 'p', value_name = "NAME")]
    profile: Option<String>,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    // Before anything reads a path: an explicit --config has to be in place
    // first, or the files loaded during startup would come from two directories.
    if let Some(dir) = cli.config {
        client::paths::set_config_dir(dir);
    }

    // The console owns the alternate screen and restores it on every exit path,
    // so by the time an error surfaces here the terminal is usable again and a
    // plain stderr line is readable.
    if let Err(e) = console::tiling::run(cli.url.as_deref(), cli.profile.as_deref()).await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
