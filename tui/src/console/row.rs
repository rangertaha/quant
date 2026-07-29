//! **The semantic row vocabulary** — what everything that draws speaks.
//!
//! A producer returns rows of *meaning*: a cell carries a tone (`Ok`, `Warn`,
//! `Danger`, `Focus`), never a colour, and one theme decides what a tone looks
//! like. That is why a theme change needs no edit anywhere else, and why
//! [`Tone::Focus`] can mean "the cursor row, in the pane that has the keyboard"
//! without the producer knowing whether its pane does — `render::tone_style` is
//! the only place that resolves it.
//!
//! These types outlived the widget layer they were declared in. `grid`,
//! `render` and `table` all speak them, and so will the `View` trait that
//! replaces it (`docs/planning/console-plugins.md` §6) — so they live on their
//! own rather than inside whichever module happens to be current.

/// Text alignment of a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// Semantic color — meaning, not a raw color (the theme maps it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Text,
    Muted,
    Ok,
    Warn,
    Danger,
    Focus,
    Selected,
}

/// The trading mode of the data a pane is showing. Drives the pane's border
/// tint — a `Live` pane is money-at-risk and reads red.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataMode {
    Live,
    Paper,
    Testing,
    Other,
}

/// One cell of a row.
#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub text: String,
    pub align: Align,
    pub tone: Tone,
}

impl Cell {
    pub fn text(s: impl Into<String>) -> Cell {
        Cell {
            text: s.into(),
            align: Align::Left,
            tone: Tone::Text,
        }
    }
    pub fn num(s: impl Into<String>) -> Cell {
        Cell {
            text: s.into(),
            align: Align::Right,
            tone: Tone::Text,
        }
    }
    pub fn toned(mut self, tone: Tone) -> Cell {
        self.tone = tone;
        self
    }
}

/// One row. `key` is a STABLE identity so selection holds under refresh — never
/// the row index.
///
/// Under the point model the key is *derived* rather than invented: the series
/// key is the measurement plus its sorted tags, which is unique by
/// construction. Every row identity this console has got wrong was one somebody
/// made up.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: String,
    pub cells: Vec<Cell>,
}

/// How a component says it is doing.
///
/// Deliberately three states, not a boolean. "Working" and "broken" leaves
/// nowhere to put the case that matters most operationally — a component that
/// is still serving but has stopped being trustworthy (a feed that has gone
/// quiet, a source dropping batches, a connection on its fourth retry). That is
/// the state you want to see BEFORE it becomes an outage, and a boolean rounds
/// it to "fine".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    Ok,
    Degraded(String),
    Down(String),
}

impl Health {
    /// The one-word label, for a grid column and a status glyph.
    pub fn label(&self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Degraded(_) => "degraded",
            Health::Down(_) => "down",
        }
    }

    /// Why, when there is a why.
    pub fn why(&self) -> &str {
        match self {
            Health::Ok => "",
            Health::Degraded(w) | Health::Down(w) => w,
        }
    }

    /// How bad, for picking the worst of several. The ONE ordering, so
    /// "the worst component" means the same thing everywhere it is asked.
    pub fn rank(&self) -> u8 {
        match self {
            Health::Ok => 0,
            Health::Degraded(_) => 1,
            Health::Down(_) => 2,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_right_aligned_and_a_word_is_not() {
        assert_eq!(Cell::num("1.00").align, Align::Right);
        assert_eq!(Cell::text("BTC-USD").align, Align::Left);
    }

    #[test]
    fn health_ranks_worst_last_and_carries_its_reason() {
        assert!(Health::Down("gone".into()).rank() > Health::Degraded("slow".into()).rank());
        assert!(Health::Degraded("slow".into()).rank() > Health::Ok.rank());
        assert_eq!(
            Health::Degraded("quiet for 4m".into()).why(),
            "quiet for 4m"
        );
        assert_eq!(
            Health::Ok.why(),
            "",
            "no reason to give when nothing is wrong"
        );
    }
}
