//! The console's semantic color tokens — components never name a raw color.
//!
//! The visual identity is the modern trading-terminal family the operator
//! asked for: a deep navy ground (not stock terminal black), slightly lifted
//! panels, one cool blue accent carrying ALL focus/selection, slate-muted
//! secondary text, and the green/amber/red trio reserved for MEANING (ok /
//! caution / destructive-or-error) — never decoration. That restraint is the
//! difference between "designed" and "programmer art".
//!
//! Colors are truecolor RGB (every modern terminal emulator renders them);
//! the palette DEFAULTS live here, and the operator's `console/theme.toml`
//! overrides any of them — see [`load`]. Components still never name a raw
//! color: they ask the theme for a token, and the token is what is themable.

use std::path::Path;

use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{BorderType, Borders};
use serde::{Deserialize, Serialize};

/// `Copy` because the render walk now carries a theme rather than borrowing
/// one: a container may override tokens for its subtree, so the theme in hand
/// changes as the walk descends. Every field is already `Copy` and the whole
/// struct is a few dozen bytes, so passing it by value costs less than the
/// lifetime plumbing an override would otherwise need.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    /// **ELEVATION, level 0** — the page ground, deep navy, painted under every
    /// frame.
    ///
    /// Also the RECESSED ground: an input well inside a panel is painted back
    /// down to this, because the surface you type into being darker than the
    /// surface around it is how every terminal form marks a field.
    pub bg: Color,
    /// **ELEVATION, level 1** — a floating surface: a modal, the status bar,
    /// the which-key drawer, the help page, the finder, the picker.
    ///
    /// `modal_frame` paints it once for all of them, which is why they agree.
    pub panel: Color,
    /// **ELEVATION, level 2** — a surface floating above a level-1 one.
    ///
    /// Only dropped lists, today: a menu over a pane, and the config editor's
    /// source picker, which floats over the modal it belongs to. That second
    /// case is why this exists — drawn in `panel` it was the modal's own ground
    /// with different words in it, and nothing said where the list began.
    ///
    /// The three grounds must be VISIBLY apart or the scale does nothing.
    /// `panel` was four points of blue off `bg` and the effect was exactly that:
    /// a dropdown over a dense table read as the table.
    pub overlay: Color,
    pub text: Color,
    pub muted: Color,
    /// The one accent: focus borders, selection, active tab, anything "live".
    pub accent: Color,
    pub ok: Color,
    pub warn: Color,
    pub danger: Color,
    pub border: Color,
    /// How a container's frame is drawn. A terminal has no sub-cell widths, so
    /// "border width" is a choice of line WEIGHT — plain, thick, double — or of
    /// no frame at all.
    pub border_type: BorderType,
    /// Which edges are drawn. Fewer edges is the only real way to thin a frame
    /// — a terminal cell cannot hold half a line, so `Plain` is already the
    /// lightest STROKE available and weight only comes off by removing lines.
    /// `borders: "bottom"` in `theme.toml` leaves one rule under each pane;
    /// `"none"` removes the frame entirely and the focus tint falls to the
    /// title.
    pub borders: Borders,
    /// Draw a pane's frame only when it is FOCUSED.
    ///
    /// A tiling console spends four lines per pane on a frame whose only job,
    /// once the panes are placed, is to say which one has the keyboard. Drawing
    /// just the focused one says the same thing with one frame instead of a
    /// grid of them, and the eye lands on it rather than searching a lattice
    /// for the one line that is tinted differently.
    ///
    /// The border CELLS are reserved either way — see [`super::super::layout::render`] — so
    /// nothing reflows as focus moves; an unfocused pane is inset by the gap its
    /// frame would have occupied.
    pub border_focus_only: bool,
    /// How much of the screen the which-key drawer may take, as a percentage.
    ///
    /// A PROPORTION rather than a row count. The right size is a property of
    /// the terminal, and a fixed number of rows means one value is generous on
    /// a laptop and stingy on a tall monitor — the same setting behaving
    /// differently on every machine the operator uses. A quarter of the screen
    /// is a quarter everywhere.
    ///
    /// Still a cap: the drawer is only ever as tall as its keys need, and this
    /// is where it refuses to grow further, widening into more columns instead.
    pub drawer_pct: u16,
    /// The float's resize handle, drawn at its top-right corner.
    ///
    /// A `char` and not a `String`, so the theme stays `Copy` — which the render
    /// walk depends on, since a container may override tokens for its subtree.
    ///
    /// The default is `⤡` — a double-headed diagonal arrow, which says "drag
    /// along this axis" more directly than a shape does.
    ///
    /// Its twin `⤢` runs NE↔SW, which is the axis this corner actually resizes
    /// along; `⤡` runs NW↔SE. Both read as a resize handle, and this is the one
    /// asked for. Either is a config line away.
    ///
    /// It has been `◢` (a lower-right triangle on a TOP-right corner, pointing
    /// away from the thing it grabs), `◥`, and `╱`; it is a token because which
    /// glyph reads as "grab here" is a matter of taste and of the font in front
    /// of the operator, and neither is settled from here.
    pub grip: char,
}

impl Theme {
    /// The default palette — the navy terminal.
    pub fn dark() -> Self {
        Theme {
            // The elevation scale. Each step is a clear lift on the same navy
            // hue — enough to read as a separate surface at a glance, not so
            // much that a modal looks like a different application.
            bg: Color::Rgb(9, 14, 24),
            panel: Color::Rgb(20, 30, 50),
            overlay: Color::Rgb(31, 45, 71),
            text: Color::Rgb(214, 225, 240),
            muted: Color::Rgb(106, 126, 158),
            accent: Color::Rgb(86, 170, 255),
            ok: Color::Rgb(64, 200, 132),
            warn: Color::Rgb(240, 180, 70),
            danger: Color::Rgb(235, 90, 90),
            border: Color::Rgb(22, 33, 54),
            border_type: BorderType::Plain,
            borders: Borders::ALL,
            border_focus_only: true,
            drawer_pct: 25,
            grip: '⤡',
        }
    }

    /// **Neovim's own palette** — its built-in default colorscheme.
    ///
    /// The greys and accents Neovim 0.10 ships as `default`: `NvimDarkGrey2`
    /// for the page, `NvimDarkGrey3` and `NvimDarkGrey4` for the two lifted
    /// surfaces, `NvimLightGrey2` for text and `NvimLightGrey4` for what is
    /// muted, with the light blue/green/yellow/red the editor uses for its own
    /// diagnostics.
    ///
    /// Taken as VALUES into this console's own token scheme rather than as a
    /// second theme system: the elevation scale, the accent-carries-focus rule
    /// and the meaning-only use of green/amber/red are unchanged, so every
    /// component keeps asking for a token and none learns a colour.
    ///
    /// The scale still holds — `the_elevation_scale_is_visible_at_every_step`
    /// checks this preset too, and Neovim's own greys happen to step by 24 and
    /// 36 points of luminance, comfortably above the floor.
    pub fn neovim() -> Self {
        Theme {
            // NvimDarkGrey2 / 3 / 4.
            bg: Color::Rgb(0x14, 0x16, 0x1b),
            panel: Color::Rgb(0x2c, 0x2e, 0x33),
            overlay: Color::Rgb(0x4f, 0x52, 0x58),
            // NvimLightGrey2, and NvimLightGrey4 for secondary text.
            text: Color::Rgb(0xe0, 0xe2, 0xea),
            muted: Color::Rgb(0x9b, 0x9e, 0xa4),
            // NvimLightBlue — the editor's own accent, and this console's one
            // focus colour.
            accent: Color::Rgb(0xa6, 0xdb, 0xff),
            ok: Color::Rgb(0xb3, 0xf6, 0xc0),
            warn: Color::Rgb(0xfc, 0xe0, 0x94),
            danger: Color::Rgb(0xff, 0xc0, 0xb9),
            border: Color::Rgb(0x4f, 0x52, 0x58),
            ..Theme::dark()
        }
    }

    /// The whole-frame ground style.
    pub fn base(&self) -> Style {
        Style::default().bg(self.bg).fg(self.text)
    }

    /// **Level 2** — a surface floating above a panel. See [`Theme::overlay`].
    pub fn overlay(&self) -> Style {
        Style::default().bg(self.overlay).fg(self.text)
    }

    /// **Level 0, used as a WELL** — the recessed ground for something you type
    /// into, inside a level-1 or level-2 surface.
    ///
    /// Named rather than spelled `bg` at each site so the intent is legible:
    /// three call sites paint an input well and each one read as "paint this
    /// the page colour", which is true and says nothing about why.
    pub fn well(&self) -> Style {
        Style::default().bg(self.bg).fg(self.text)
    }

    /// **Level 1** — a panel's interior.
    pub fn panel(&self) -> Style {
        Style::default().bg(self.panel).fg(self.text)
    }

    pub fn title(&self) -> Style {
        Style::default().fg(self.text).add_modifier(Modifier::BOLD)
    }

    pub fn muted(&self) -> Style {
        Style::default().fg(self.muted)
    }

    /// Selection/focus: the accent, bold — the ONE way focus is shown.
    pub fn focus(&self) -> Style {
        Style::default()
            .fg(self.accent)
            .add_modifier(Modifier::BOLD)
    }

    /// Which EDGES a frame draws. The focused one draws all four.
    ///
    /// `borders` is how an operator makes the lattice quiet — naming fewer
    /// edges is the only real way to thin a frame, since a terminal cell cannot
    /// hold half a line. But the frame's remaining job is to say which pane has
    /// the keyboard, and three quarters of a rectangle says it far less clearly
    /// than a rectangle. So a partial setting applies to the quiet panes and the
    /// focused one is closed all the way round.
    ///
    /// One definition, used by the pane frame and by the selected container's,
    /// so the two cannot disagree about what "focused" looks like.
    pub fn edges(&self, focused: bool) -> Borders {
        if focused && self.borders != Borders::NONE {
            Borders::ALL
        } else {
            self.borders
        }
    }

    pub fn border(&self, focused: bool) -> Style {
        Style::default().fg(if focused { self.accent } else { self.border })
    }

    /// **A filled block of `colour`, with the page ground punched out of it —
    /// the strongest mark the theme has.**
    ///
    /// The console draws this in five places: the grid's cursor row, the clock
    /// pill, the `:` line's block cursor, the which-key drawer's prefix chip,
    /// and the mode block. Four of them wrote
    /// `Style::default().bg(..).fg(self.bg).add_modifier(BOLD)` out by hand, so
    /// retuning the cursor moved one of the five and left the other four where
    /// they were.
    ///
    /// The colour is a parameter because the mode block is the one that is not
    /// the accent — a non-normal mode is amber, deliberately, because the keys
    /// no longer do what the operator's fingers expect. Everything else passes
    /// [`Self::accent`]; [`Self::cursor`] is that call.
    ///
    /// A new full-bleed marker calls this rather than assembling the style, and
    /// `nothing_hand_rolls_the_filled_block` fails the build if one does.
    pub fn chip(&self, colour: Color) -> Style {
        Style::default()
            .bg(colour)
            .fg(self.bg)
            .add_modifier(Modifier::BOLD)
    }

    /// The grid cursor row — a filled accent bar (reversed), the strongest
    /// selection signal.
    pub fn cursor(&self) -> Style {
        self.chip(self.accent)
    }

    /// **THE cursor row, in a list that may or may not hold the keyboard.**
    ///
    /// Every list in the console has two of these states and they are not the
    /// same picture: the row the keys are about to act on, and the row a list
    /// is *remembering* while the operator drives something else. Drawing both
    /// at full accent puts three or four cursors on screen — the config rail,
    /// the config body, the grid under it — with nothing saying which one the
    /// arrows reach.
    ///
    /// It went wrong in exactly that shape: the editor's rail drew its active
    /// tab at [`Self::cursor`] whether or not that editor was the focused pane,
    /// so a screen with two panes in edit mode showed two lit rails.
    ///
    /// New lists route through here rather than picking a tone. Passing the
    /// answer is the point of the argument — a call site that cannot say
    /// whether it has the keyboard is a call site that has not been told, which
    /// is the bug.
    ///
    /// Deliberately the same band as [`Self::selected`]: "selected but not
    /// live" and "selected by a visual-mode drag" are one idea to the eye, and
    /// two tones for it would be a distinction the operator has to learn.
    pub fn cursor_on(&self, focused: bool) -> Style {
        if focused {
            self.cursor()
        } else {
            self.selected()
        }
    }

    /// A visual-mode selected row — a lifted band, distinct from the cursor.
    pub fn selected(&self) -> Style {
        Style::default().bg(self.border).fg(self.text)
    }

    pub fn status(&self, severity: Severity) -> Style {
        Style::default().bg(self.panel).fg(match severity {
            Severity::Info => self.muted,
            Severity::Ok => self.ok,
            Severity::Warn => self.warn,
            Severity::Error => self.danger,
        })
    }
}

// --- the operator's theme file ----------------------------------------------

/// A PARTIAL theme: every field optional, absent meaning "inherit".
///
/// Same contract as `settings.toml`: read if present, defaults for anything
/// absent, and a malformed file warns rather than refusing to start. Absent
/// fields are not "unset" — they are the inherited value, so an operator can
/// re-tint one token without restating the palette.
///
/// The same type serves `theme.toml` and a CONTAINER's override, because they
/// are the same operation: some tokens named, the rest inherited. Two types
/// would have meant two merge functions, and two merge functions drift — the
/// file would grow a key the container could not set, or the two would
/// disagree about what a bad colour does.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Overlay {
    /// Which built-in palette to start from: `neovim` (the default) or
    /// `navy`. Every key below overrides whatever the preset set.
    preset: Option<String>,
    bg: Option<String>,
    panel: Option<String>,
    overlay: Option<String>,
    text: Option<String>,
    muted: Option<String>,
    accent: Option<String>,
    ok: Option<String>,
    warn: Option<String>,
    danger: Option<String>,
    border: Option<String>,
    /// `plain` | `rounded` | `thick` | `double` | `none`. `none` removes the
    /// frame, the same as `borders: "none"`.
    border_type: Option<String>,
    /// `all` | `none` | a comma-separated list of `top,bottom,left,right`.
    /// Naming edges is how a frame is made thinner — a terminal cell cannot
    /// hold half a line, so weight comes off by drawing fewer of them.
    borders: Option<String>,
    /// Draw a pane's frame only when it is focused. Default `true`; set `false`
    /// for a frame around every pane.
    border_focus_only: Option<bool>,
    /// How much of the screen the which-key drawer may take, as a percentage.
    /// Default 25.
    drawer_pct: Option<u16>,
    /// The float's resize handle. One character; anything longer is refused
    /// rather than silently cut, because a two-cell glyph would push the frame's
    /// corner off the row.
    grip: Option<String>,
}

/// The defaults, as a file — see [`super::super::config`], which writes it on first
/// run.
///
/// EMPTY on purpose. Every field here is optional and absent means "the built-in
/// value", so a template that spelled the palette out would freeze today's
/// colours into the operator's file: a later change to the built-in theme would
/// then not reach anyone who had ever started the console. The keys are listed
/// as a comment-free JSON object of one commented example instead — an operator
/// sets what they want to change and nothing else.
pub fn default_file() -> String {
    // TOML, so the file can finally explain itself. This function used to carry
    // a comment IN THE SOURCE apologising that JSON could not hold one — which
    // was the argument for the migration, written down in the place it hurt.
    //
    // Still mostly EMPTY on purpose: every key is optional and absent means the
    // built-in value, so a template that spelled the palette out would freeze
    // today's colours into the operator's file and a later change to the
    // built-in theme would never reach anyone who had started the console once.
    // The keys are documented here and left commented out.
    "# Console palette and frame. Every key is optional; anything absent uses the
# built-in value, so uncomment only what you want to change.
#
# These are the DEFAULTS for the whole console. Any container can override the
# same keys for itself and everything inside it — `:theme accent #ff00ff` sets
# one on the container the focused pane is in, `:theme clear` removes it. The
# override lives in the layout file, so it stays with the container it tints.

# How a pane's frame is drawn: plain | rounded | thick | double | none.
# border_type = \"plain\"

# Which edges: \"all\", \"none\", or a list like \"top,bottom\". Naming fewer
# edges is the only real way to thin a frame — a terminal cell cannot hold
# half a line.
# borders = \"all\"

# Draw a pane's frame only when it is FOCUSED. false frames every pane.
# border_focus_only = true

# How much of the screen the which-key drawer may take, as a percentage.
# drawer_pct = 25

# The resize handle on a float's top-right corner. One character, one column.
# A diagonal says which axis you drag along; the alternatives are a matter of taste
# and of what your font actually has. \u{2922} is the NE-SW twin of the default,
# which is the axis this corner really resizes along.
#   \u{2921}  \u{2922}  \u{2571}  \u{25e5}  \u{25f9}  \u{22f0}  +
# grip = \"\u{2921}\"

# Colours, as #rrggbb or a named terminal colour.
# accent = \"#56aaff\"
# bg     = \"#090e18\"
# danger = \"#eb5a5a\"
"
    .to_string()
}

/// The theme file's path under a config directory.
pub fn path(config_dir: &Path) -> std::path::PathBuf {
    config_dir.join("console").join("theme.toml")
}

/// The palette a fresh console starts from.
///
/// **Neovim's own.** The console is a modal, keyboard-driven terminal tool that
/// spells its bindings the way vim does; starting from a different palette than
/// the editor it sits beside made two windows on one screen look like two
/// applications. `preset = "navy"` in `theme.toml` restores the original.
pub fn default_theme() -> Theme {
    Theme::neovim()
}

/// The preset a file names, or the default when it names none.
fn preset_of(name: Option<&str>) -> Theme {
    match name.map(str::trim) {
        Some("navy") => Theme::dark(),
        Some("neovim") | None => Theme::neovim(),
        // An unknown NAME falls back and says so through the same channel every
        // other bad key uses — silently picking one would make a typo look like
        // a preset that happens to be identical.
        Some(_) => Theme::neovim(),
    }
}

/// Load the theme, falling back to the built-in palette for anything not set.
pub fn load(config_dir: &Path) -> Theme {
    let Some((p, text)) = super::super::config::read(config_dir, "theme") else {
        return default_theme();
    };
    match text.parse::<Overlay>() {
        Ok(file) => {
            let base = preset_of(file.preset.as_deref());
            if let Some(name) = file.preset.as_deref() {
                if !matches!(name.trim(), "neovim" | "navy") {
                    eprintln!(
                        "⚠ {}: preset {name:?} is not one of neovim, navy — neovim used",
                        p.display()
                    );
                }
            }
            let (theme, problems) = file.apply_reporting(base);
            for problem in problems {
                eprintln!("⚠ {}: {problem}", p.display());
            }
            theme
        }
        Err(e) => {
            eprintln!("⚠ {}: {e} — console theme defaults used", p.display());
            default_theme()
        }
    }
}

impl Overlay {
    /// True when this overlay names nothing — worth skipping, and worth not
    /// writing to the layout file.
    pub fn is_empty(&self) -> bool {
        *self == Overlay::default()
    }

    /// Overlay this onto `base`, discarding complaints. Used on the render
    /// walk, where a per-frame message would be a per-frame message.
    pub fn apply(self, base: Theme) -> Theme {
        self.apply_reporting(base).0
    }

    /// Overlay this onto `base`, RETURNING what it could not use rather than
    /// printing it. A value that will not parse is skipped: one typo should
    /// cost that one token, not the palette.
    ///
    /// Returning the complaints instead of printing them is what lets a
    /// container carry an overlay at all — this runs on every frame there, and
    /// `eprintln!` on a render walk writes over the console it is drawing.
    pub fn apply_reporting(self, mut base: Theme) -> (Theme, Vec<String>) {
        let mut problems: Vec<String> = Vec::new();
        let set =
            |slot: &mut Color, spec: Option<String>, name: &str, problems: &mut Vec<String>| {
                if let Some(s) = spec {
                    match parse_color(&s) {
                        Some(c) => *slot = c,
                        None => problems.push(format!("{name}: {s:?} is not a color — ignored")),
                    }
                }
            };
        set(&mut base.bg, self.bg, "bg", &mut problems);
        set(&mut base.panel, self.panel, "panel", &mut problems);
        set(&mut base.overlay, self.overlay, "overlay", &mut problems);
        set(&mut base.text, self.text, "text", &mut problems);
        set(&mut base.muted, self.muted, "muted", &mut problems);
        set(&mut base.accent, self.accent, "accent", &mut problems);
        set(&mut base.ok, self.ok, "ok", &mut problems);
        set(&mut base.warn, self.warn, "warn", &mut problems);
        set(&mut base.danger, self.danger, "danger", &mut problems);
        set(&mut base.border, self.border, "border", &mut problems);

        if let Some(t) = self.border_type {
            match t.to_ascii_lowercase().as_str() {
                "plain" | "single" => base.border_type = BorderType::Plain,
                "rounded" => base.border_type = BorderType::Rounded,
                "thick" | "bold" => base.border_type = BorderType::Thick,
                "double" => base.border_type = BorderType::Double,
                // A frame type of "none" means the same thing as no edges; both
                // spellings are offered because both are the obvious guess.
                "none" => base.borders = Borders::NONE,
                other => problems.push(format!(
                    "border_type: {other:?} is not one of \
                     plain/rounded/thick/double/none — ignored"
                )),
            }
        }
        if let Some(b) = self.borders {
            match parse_borders(&b) {
                Some(edges) => base.borders = edges,
                None => problems.push(format!(
                    "borders: {b:?} is not all/none or a list of \
                     top/bottom/left/right — ignored"
                )),
            }
        }
        if let Some(only) = self.border_focus_only {
            base.border_focus_only = only;
        }
        if let Some(g) = &self.grip {
            let mut chars = g.chars();
            match (chars.next(), chars.next()) {
                // Exactly one character, and one COLUMN of it: a wide glyph
                // drawn in the grip's cell overruns into the frame's corner.
                (Some(c), None) if super::text::cols(g) == 1 => base.grip = c,
                _ => problems.push(format!(
                    "grip: {g:?} is not a single one-column character — ignored"
                )),
            }
        }
        if let Some(n) = self.drawer_pct {
            // Zero would make the drawer un-openable with no clue why; past 100
            // is not a proportion of anything.
            if n == 0 || n > 100 {
                problems.push(format!(
                    "drawer_pct: {n} is not a usable percentage of the \
                     screen (1-100) — ignored"
                ));
            } else {
                base.drawer_pct = n;
            }
        }
        (base, problems)
    }
}

/// Parse `all`, `none`, or a comma-separated list of edges.
///
/// Naming edges is the only way to make a frame genuinely THINNER: a terminal
/// cell is indivisible, so `Plain` is already the lightest stroke that can be
/// drawn. Weight comes off by drawing fewer lines — `"bottom"` alone gives each
/// container a single rule under it, which is about as quiet as a frame gets
/// while still separating panes.
fn parse_borders(spec: &str) -> Option<Borders> {
    let s = spec.trim().to_ascii_lowercase();
    match s.as_str() {
        "all" => return Some(Borders::ALL),
        "none" | "" => return Some(Borders::NONE),
        _ => {}
    }
    let mut out = Borders::NONE;
    for part in s.split(',') {
        out |= match part.trim() {
            "top" => Borders::TOP,
            "bottom" => Borders::BOTTOM,
            "left" => Borders::LEFT,
            "right" => Borders::RIGHT,
            _ => return None,
        };
    }
    Some(out)
}

/// Parse `#rrggbb`, `rrggbb`, `r,g,b`, or one of the sixteen ANSI color names.
///
/// Hex first because that is what a palette is published in; the names are there
/// so a theme can defer to the TERMINAL's own colors, which is the only way to
/// follow a terminal-wide light/dark switch.
fn parse_color(s: &str) -> Option<Color> {
    let t = s.trim();
    let hex = t.strip_prefix('#').unwrap_or(t);
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        let n = u32::from_str_radix(hex, 16).ok()?;
        return Some(Color::Rgb(
            ((n >> 16) & 0xff) as u8,
            ((n >> 8) & 0xff) as u8,
            (n & 0xff) as u8,
        ));
    }
    if t.contains(',') {
        let parts: Vec<&str> = t.split(',').map(str::trim).collect();
        if let [r, g, b] = parts.as_slice() {
            return Some(Color::Rgb(
                r.parse().ok()?,
                g.parse().ok()?,
                b.parse().ok()?,
            ));
        }
        return None;
    }
    Some(match t.to_ascii_lowercase().as_str() {
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "gray" | "grey" => Color::Gray,
        "darkgray" | "darkgrey" => Color::DarkGray,
        "lightred" => Color::LightRed,
        "lightgreen" => Color::LightGreen,
        "lightyellow" => Color::LightYellow,
        "lightblue" => Color::LightBlue,
        "lightmagenta" => Color::LightMagenta,
        "lightcyan" => Color::LightCyan,
        "white" => Color::White,
        // The terminal's own default — lets a theme opt OUT of setting a
        // colour, which is how you inherit the emulator's background.
        "default" | "reset" => Color::Reset,
        _ => return None,
    })
}

/// Status-line meaning — its colour, and how loud it is.
///
/// ORDERED, quietest first. The status line is ONE slot, so two messages
/// between draws means one of them is destroyed; deciding which needs a
/// comparison, and a comparison needs an order. See [`super::super::layout::tiling::App::say`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Severity {
    Info,
    Ok,
    Warn,
    Error,
}

#[cfg(test)]
mod tests {

    /// **The three grounds are VISIBLY apart.**
    ///
    /// The scale is page → panel → overlay, and it only does anything if the
    /// steps can be seen. `panel` shipped four points of blue off `bg`, which
    /// is invisible on a real terminal: a dropdown over a dense table read as
    /// the table, and a source picker over a modal read as the modal.
    ///
    /// Asserted as a MINIMUM PERCEIVED step rather than "not equal", because
    /// not-equal is what the broken palette already satisfied. Luminance is the
    /// usual Rec. 601 weighting — the eye is far more sensitive to green than
    /// to blue, and lifting a navy ground by blue alone is exactly the mistake
    /// that produced the invisible step.
    #[test]
    fn the_elevation_scale_is_visible_at_every_step() {
        fn lum(c: Color) -> f64 {
            let Color::Rgb(r, g, b) = c else {
                panic!("the built-in palette is truecolor");
            };
            0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64
        }
        for (name, t) in [("navy", Theme::dark()), ("neovim", Theme::neovim())] {
            let (page, panel, over) = (lum(t.bg), lum(t.panel), lum(t.overlay));
            // Each step at least this much brighter. Eight is about where a lift
            // stops being "is that a different colour?" on a laptop panel.
            const STEP: f64 = 8.0;
            assert!(
                panel - page >= STEP,
                "{name}: panel is not visibly lifted off the page: {page:.1} -> {panel:.1}"
            );
            assert!(
                over - panel >= STEP,
                "{name}: an overlay is not visibly lifted off a panel: {panel:.1} -> {over:.1}"
            );
            // And the order is the order — a scale that inverted would put a modal
            // below the page it floats over.
            assert!(
                page < panel && panel < over,
                "{name}: the scale is out of order"
            );
        }
    }

    /// A well is the PAGE ground, so something you type into is darker than the
    /// surface around it — level 1 and level 2 both.
    #[test]
    fn an_input_well_is_recessed_below_whatever_holds_it() {
        for t in [Theme::dark(), Theme::neovim()] {
            assert_eq!(t.well().bg, Some(t.bg));
            assert_ne!(t.well().bg, t.panel().bg);
            assert_ne!(t.well().bg, t.overlay().bg);
        }
    }

    /// The grip is a token an operator can set, and a bad one is REFUSED rather
    /// than drawn.
    ///
    /// One character and one COLUMN: a wide glyph in the grip's cell overruns
    /// into the frame's corner, and a whole word would eat the header.
    #[test]
    fn the_grip_takes_one_column_or_is_refused() {
        let base = Theme::dark();
        assert_eq!(base.grip, '\u{2921}', "a diagonal arrow by default");
        assert_eq!(
            super::super::text::cols(&base.grip.to_string()),
            1,
            "and one column, or it overruns the frame's corner"
        );

        let set = |g: &str| -> (Theme, Vec<String>) {
            let overlay: Overlay = toml::from_str(&format!("grip = {g:?}")).expect("parses");
            overlay.apply_reporting(Theme::dark())
        };

        let (t, problems) = set("+");
        assert_eq!(t.grip, '+', "{problems:?}");
        assert!(problems.is_empty());

        for bad in [
            "",         // nothing to draw
            "><",       // two characters
            "\u{72c0}", // one character, TWO columns — it would overrun the corner
        ] {
            let (t, problems) = set(bad);
            assert_eq!(t.grip, base.grip, "{bad:?} left the default in place");
            assert_eq!(problems.len(), 1, "and said so: {problems:?}");
            assert!(problems[0].contains("grip"), "{problems:?}");
        }
    }
    use super::*;

    fn write(dir: &Path, body: &str) {
        let p = path(dir);
        std::fs::create_dir_all(p.parent().expect("has a parent")).expect("mkdir");
        std::fs::write(p, body).expect("write");
    }

    #[test]
    fn an_absent_file_is_the_built_in_palette() {
        let dir = tempfile::tempdir().expect("tempdir");
        let t = load(dir.path());
        assert_eq!(t.accent, default_theme().accent);
        assert_eq!(t.borders, Borders::ALL);
        assert_eq!(t.border_type, BorderType::Plain);
    }

    /// The point of the file: re-tint ONE token without restating the palette.
    #[test]
    fn a_partial_file_overrides_only_what_it_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), "accent = \"#ff8800\"\n");
        let t = load(dir.path());
        assert_eq!(t.accent, Color::Rgb(0xff, 0x88, 0x00), "the named token");
        assert_eq!(t.bg, default_theme().bg, "everything else is the default");
        assert_eq!(t.danger, default_theme().danger);
    }

    #[test]
    fn borders_are_configurable_in_weight_and_in_presence() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (spec, want) in [
            ("rounded", BorderType::Rounded),
            ("thick", BorderType::Thick),
            ("double", BorderType::Double),
            ("plain", BorderType::Plain),
        ] {
            write(dir.path(), &format!("border_type = \"{spec}\"\n"));
            assert_eq!(load(dir.path()).border_type, want, "{spec}");
            assert_eq!(load(dir.path()).borders, Borders::ALL, "{spec} keeps edges");
        }
        // Both spellings of "no frame at all" work, because both are the
        // obvious thing to try.
        write(dir.path(), "borders = \"none\"\n");
        assert_eq!(load(dir.path()).borders, Borders::NONE);
        write(dir.path(), "border_type = \"none\"\n");
        assert_eq!(load(dir.path()).borders, Borders::NONE);
    }

    /// A frame around the focused pane only, by default — and a way back to the
    /// lattice for an operator who wants every pane outlined.
    #[test]
    fn the_frame_is_focus_only_unless_the_file_says_otherwise() {
        assert!(default_theme().border_focus_only, "the default");
        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), "border_focus_only = false\n");
        assert!(!load(dir.path()).border_focus_only);
        write(dir.path(), "border_focus_only = true\n");
        assert!(load(dir.path()).border_focus_only);
        // Unset is the built-in value, not "off".
        write(dir.path(), "accent = \"#ff8800\"\n");
        assert!(load(dir.path()).border_focus_only);
    }

    /// The only real way to thin a frame: draw fewer edges. A terminal cell is
    /// indivisible, so `Plain` is already the lightest stroke available and
    /// weight can only come off by removing lines.
    #[test]
    fn borders_can_be_narrowed_to_individual_edges() {
        assert_eq!(parse_borders("all"), Some(Borders::ALL));
        assert_eq!(parse_borders("none"), Some(Borders::NONE));
        assert_eq!(parse_borders("bottom"), Some(Borders::BOTTOM));
        assert_eq!(
            parse_borders("top,bottom"),
            Some(Borders::TOP | Borders::BOTTOM)
        );
        // Whitespace and case are the operator's business, not the parser's.
        assert_eq!(
            parse_borders(" LEFT , Right "),
            Some(Borders::LEFT | Borders::RIGHT)
        );
        assert_eq!(parse_borders("sideways"), None);
        assert_eq!(parse_borders("top,sideways"), None);

        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), "borders = \"bottom\"\n");
        assert_eq!(load(dir.path()).borders, Borders::BOTTOM);
    }

    #[test]
    fn colors_parse_as_hex_rgb_triples_or_ansi_names() {
        assert_eq!(parse_color("#0d1524"), Some(Color::Rgb(13, 21, 36)));
        assert_eq!(parse_color("0d1524"), Some(Color::Rgb(13, 21, 36)));
        assert_eq!(parse_color(" 13, 21 ,36 "), Some(Color::Rgb(13, 21, 36)));
        assert_eq!(parse_color("LightBlue"), Some(Color::LightBlue));
        // `default` inherits the terminal's own colour.
        assert_eq!(parse_color("default"), Some(Color::Reset));
        for bad in [
            "#12345",
            "#gggggg",
            "1,2",
            "1,2,3,4",
            "chartreuse",
            "300,0,0",
        ] {
            assert_eq!(parse_color(bad), None, "{bad} is not a color");
        }
    }

    /// A bad value costs that one token, and a bad FILE costs the theme — but
    /// neither stops the console starting, which is the rule the whole config
    /// layer follows.
    #[test]
    fn bad_input_degrades_to_defaults_rather_than_failing() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), "accent = \"chartreuse\"\nok = \"#00ff00\"\n");
        let t = load(dir.path());
        assert_eq!(t.accent, default_theme().accent, "the bad token fell back");
        assert_eq!(t.ok, Color::Rgb(0, 0xff, 0), "the good one still applied");

        write(dir.path(), "accent = = nonsense");
        assert_eq!(load(dir.path()).accent, default_theme().accent);

        // An unknown key is refused loudly (deny_unknown_fields) rather than
        // silently ignored — a typo'd key would otherwise look like it worked.
        write(dir.path(), "acent = \"#ff0000\"\n");
        assert_eq!(load(dir.path()).accent, default_theme().accent);
    }

    /// **Nothing outside this module assembles the filled block by hand.**
    ///
    /// A class test, because the mistake is invisible: writing
    /// `Style::default().bg(x).fg(theme.bg).add_modifier(BOLD)` compiles, looks
    /// right, and is a private copy of [`Theme::chip`] that stops tracking it.
    /// There were four — the clock pill, the `:` line's block cursor, the
    /// which-key prefix chip and the mode block — so retuning the cursor moved
    /// one of five markers and left the other four behind.
    ///
    /// The signature of the mistake is punching the PAGE GROUND out as the
    /// foreground: `.fg(theme.bg)` after a `.bg(..)`. That is only ever correct
    /// inside `chip`, which is why this scans every drawing module except this
    /// one.
    #[test]
    fn nothing_hand_rolls_the_filled_block() {
        // Every module that draws. A new one is added here when it is written —
        // and a module that draws without being listed is the gap this test
        // cannot see, which is why the list is short and named rather than
        // globbed.
        // WALKED, not listed — see `ui::tests::every_source_file`. This named
        // six files, and the two biggest drawing modules in the crate were not
        // among them.
        let files = crate::console::paint::ui::tests::every_source_file();
        let mut offenders: Vec<String> = Vec::new();
        for (name, source) in &files {
            let (name, source) = (name.as_str(), source.as_str());
            // PRODUCTION only: a test may legitimately build the style by hand
            // to assert what `chip` returns.
            let prod = source
                .split_once("\n#[cfg(test)]\nmod tests {")
                .map_or(source, |(before, _)| before);
            // Flattened, so rustfmt's line breaks in the middle of a builder
            // chain cannot hide the pattern from a line-at-a-time scan — which
            // is exactly how all four copies were formatted.
            let flat: String = prod.chars().filter(|c| !c.is_whitespace()).collect();
            for (i, _) in flat.match_indices(".fg(theme.bg)") {
                let lead = &flat[i.saturating_sub(48)..i];
                if lead.contains(".bg(") {
                    offenders.push(format!("{name}: …{lead}.fg(theme.bg)"));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "these build `Theme::chip` by hand instead of calling it: {offenders:#?}"
        );
    }
}
