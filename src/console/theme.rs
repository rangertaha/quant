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
//! the palette lives HERE and nowhere else.

use ratatui::style::{Color, Modifier, Style};

pub struct Theme {
    /// The page ground — deep navy, painted under every frame.
    pub bg: Color,
    /// Panels sit slightly lifted off the ground.
    pub panel: Color,
    pub text: Color,
    pub muted: Color,
    /// The one accent: focus borders, selection, active tab, anything "live".
    pub accent: Color,
    pub ok: Color,
    pub warn: Color,
    pub danger: Color,
    pub border: Color,
}

impl Theme {
    /// The default palette — the navy terminal.
    pub fn dark() -> Self {
        Theme {
            bg: Color::Rgb(9, 14, 24),
            panel: Color::Rgb(13, 21, 36),
            text: Color::Rgb(214, 225, 240),
            muted: Color::Rgb(106, 126, 158),
            accent: Color::Rgb(86, 170, 255),
            ok: Color::Rgb(64, 200, 132),
            warn: Color::Rgb(240, 180, 70),
            danger: Color::Rgb(235, 90, 90),
            border: Color::Rgb(38, 58, 92),
        }
    }

    /// The whole-frame ground style.
    pub fn base(&self) -> Style {
        Style::default().bg(self.bg).fg(self.text)
    }

    /// A panel's interior.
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

    pub fn border(&self, focused: bool) -> Style {
        Style::default().fg(if focused { self.accent } else { self.border })
    }

    /// The grid cursor row — a filled accent bar (reversed), the strongest
    /// selection signal.
    pub fn cursor(&self) -> Style {
        Style::default()
            .bg(self.accent)
            .fg(self.bg)
            .add_modifier(Modifier::BOLD)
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

/// Status-line meaning — drives its color, nothing else does.
#[derive(Clone, Copy, PartialEq)]
pub enum Severity {
    Info,
    Ok,
    Warn,
    Error,
}
