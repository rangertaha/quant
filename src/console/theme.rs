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

    /// Section headers / column headers: quiet, uppercase-by-convention.
    pub fn header(&self) -> Style {
        Style::default().fg(self.muted).add_modifier(Modifier::BOLD)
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

    /// The active tab / selected row treatment: accent on lifted ground.
    pub fn active_tab(&self) -> Style {
        Style::default()
            .fg(self.accent)
            .bg(self.panel)
            .add_modifier(Modifier::BOLD)
    }

    pub fn border(&self, focused: bool) -> Style {
        Style::default().fg(if focused { self.accent } else { self.border })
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

/// Parse a `#RRGGBB` hex color (as stored in `theme` entity records).
pub fn parse_hex(s: &str) -> Option<Color> {
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(hex, 16).ok()?;
    Some(Color::Rgb((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

impl Theme {
    /// Overlay database-supplied colors — records of the `theme` entity type
    /// carry props named like the fields (`bg`, `accent`, …) with `#RRGGBB`
    /// values. The theme is UI-as-data, like keybindings and views; unknown
    /// keys and malformed colors are ignored, defaults govern.
    pub fn with_overrides(mut self, props: &[(String, String)]) -> Self {
        for (key, value) in props {
            let Some(color) = parse_hex(value) else {
                continue;
            };
            match key.as_str() {
                "bg" => self.bg = color,
                "panel" => self.panel = color,
                "text" => self.text = color,
                "muted" => self.muted = color,
                "accent" => self.accent = color,
                "ok" => self.ok = color,
                "warn" => self.warn = color,
                "danger" => self.danger = color,
                "border" => self.border = color,
                _ => {}
            }
        }
        self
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The theme is data: a `theme` record's hex props override the palette;
    /// junk is ignored and the defaults survive.
    #[test]
    fn database_theme_records_override_the_palette() {
        let t = Theme::dark().with_overrides(&[
            ("accent".to_string(), "#FF8800".to_string()),
            ("bg".to_string(), "not-a-color".to_string()),
            ("mystery".to_string(), "#112233".to_string()),
        ]);
        assert_eq!(t.accent, Color::Rgb(0xFF, 0x88, 0x00));
        assert_eq!(t.bg, Theme::dark().bg, "malformed value ignored");
        assert_eq!(parse_hex("#0090FF"), Some(Color::Rgb(0, 0x90, 0xFF)));
        assert_eq!(parse_hex("0090FF"), None);
    }
}
