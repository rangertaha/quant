//! Completion for the `:` command line — what Tab offers, and why.
//!
//! Two halves, kept apart because they fail differently. [`score`] is the
//! matcher: a subsequence fuzzy match that reports WHICH characters it matched,
//! so the popup can show the operator why a candidate is in the list. [`offer`]
//! is the source: it decides what is even a candidate at the cursor, which
//! depends on where the cursor is — the first word completes command names, and
//! after that it completes that command's arguments.
//!
//! Context-sensitivity is the whole value. A flat list of every command and
//! every entity type would "work" and be useless: `:new ` should offer the four
//! things you can create, not eleven verbs you cannot.
//!
//! Neither half touches the terminal. The popup that draws this lives in
//! `ui.rs`; here it is a scored, sorted list of strings.

use std::collections::BTreeSet;

/// What a candidate IS, which is all the popup needs to pick its glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Command,
    /// A sub-command word, e.g. the `trust` of `:widgets trust`.
    Verb,
    /// An entity type name.
    Type,
    /// A widget kind or a scripted widget.
    Widget,
    /// A root tab.
    Tab,
}

impl Kind {
    /// The leading glyph, from the geometric shapes the console already uses
    /// (`●`/`○`/`▸`) rather than a Nerd Font — a console that renders as tofu on
    /// a stock terminal is not a console anyone will run.
    pub fn glyph(self) -> &'static str {
        match self {
            Kind::Command => "▸",
            Kind::Verb => "·",
            Kind::Type => "◆",
            Kind::Widget => "◇",
            Kind::Tab => "▪",
        }
    }
}

/// One completion offer, with the character positions the query matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub text: String,
    pub kind: Kind,
    /// Char indices into `text` that the query matched, ascending. The popup
    /// draws these bright and the rest dim.
    pub matched: Vec<usize>,
}

/// What the app knows that completion needs. Passed in rather than reached for,
/// so this module stays pure and testable: the snapshot, the tile tree and the
/// script registry are the app's business.
#[derive(Debug, Default, Clone)]
pub struct Sources {
    /// Entity type names, from `/entity/types`.
    pub types: Vec<String>,
    /// Placeable widget kinds, from the widget catalog and the script registry.
    pub widgets: Vec<String>,
    /// Root tab labels.
    pub tabs: Vec<String>,
    /// The focused tab's STORED name, and the focused pane's — what `:rename`
    /// offers so the operator edits the current name instead of retyping it.
    /// Stored rather than displayed: completing `MONITOR` into the line would
    /// rename `monitor` to a different case than it had.
    pub focused_tab: String,
    pub focused_pane: String,
}

/// The completion state attached to an open command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// Offers for the token under the cursor, best first.
    pub items: Vec<Candidate>,
    /// The highlighted offer — what the next Tab will insert.
    pub sel: usize,
    /// Byte offset in the command line where the completed token starts.
    pub token_start: usize,
    /// The token as the operator TYPED it. Tab cycles relative to this, not to
    /// whatever the last Tab inserted, or the second Tab would complete the
    /// first Tab's output and the list would collapse to one item.
    pub stem: String,
    /// Whether the line currently holds an inserted offer.
    pub accepted: bool,
    /// First visible row, so a long list scrolls under the selection.
    pub top: usize,
}

impl Completion {
    /// Compute offers for `input` (the command line without its leading `:`).
    /// `None` when nothing matches — the popup is then not drawn at all.
    pub fn compute(input: &str, src: &Sources) -> Option<Completion> {
        let (token_start, stem) = token_at_end(input);
        let items = offer(input, src);
        if items.is_empty() {
            return None;
        }
        Some(Completion {
            items,
            sel: 0,
            token_start,
            stem: stem.to_string(),
            accepted: false,
            top: 0,
        })
    }

    /// Move the selection by `delta`, wrapping. Returns the line with the newly
    /// selected offer substituted for the token — what Tab and Shift-Tab do.
    pub fn cycle(&mut self, input: &str, delta: isize) -> String {
        let n = self.items.len();
        if n == 0 {
            return input.to_string();
        }
        // The first Tab takes the highlighted offer (index 0) rather than
        // stepping past it: the popup has been showing it as the answer since
        // the operator started typing, and moving off it would be a lie.
        if self.accepted {
            let step = delta.rem_euclid(n as isize) as usize;
            self.sel = (self.sel + step) % n;
        }
        self.accepted = true;
        self.scroll_into_view(MAX_ROWS);
        self.apply(input)
    }

    /// The command line with the selected offer in place of the token.
    fn apply(&self, input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        out.push_str(&input[..self.token_start]);
        out.push_str(&self.items[self.sel].text);
        out
    }

    /// Move the highlight by `delta`, wrapping, WITHOUT touching the command
    /// line — the arrows and Ctrl-N/Ctrl-P browse the list, and Tab is what
    /// commits the highlighted offer.
    ///
    /// Clearing `accepted` is what makes the two compose: after browsing, the
    /// next Tab takes the offer now under the highlight rather than stepping
    /// past it, which is what the highlight has been promising all along.
    pub fn select(&mut self, delta: isize) {
        let n = self.items.len();
        if n == 0 {
            return;
        }
        self.sel = (self.sel as isize + delta).rem_euclid(n as isize) as usize;
        self.accepted = false;
        self.scroll_into_view(MAX_ROWS);
    }

    /// Keep the selection inside the visible window.
    pub fn scroll_into_view(&mut self, rows: usize) {
        if rows == 0 {
            return;
        }
        if self.sel < self.top {
            self.top = self.sel;
        } else if self.sel >= self.top + rows {
            self.top = self.sel + 1 - rows;
        }
    }
}

/// Most rows the popup shows at once. More than this and it stops being a hint
/// and starts being a window.
pub const MAX_ROWS: usize = 10;

/// The byte offset and text of the token the cursor sits in — the last
/// whitespace-separated word, or an empty token when the line ends in a space
/// (so `:new ` offers every type rather than re-offering `new`).
fn token_at_end(input: &str) -> (usize, &str) {
    match input.rfind(char::is_whitespace) {
        Some(i) => {
            // `i` indexes a whitespace char; the token starts after it.
            let start = i + input[i..].chars().next().map_or(1, char::len_utf8);
            (start, &input[start..])
        }
        None => (0, input),
    }
}

/// The candidates for the token at the end of `input`, scored and sorted.
fn offer(input: &str, src: &Sources) -> Vec<Candidate> {
    let (_, stem) = token_at_end(input);
    // Words BEFORE the token being completed — they decide what is on offer.
    let before: Vec<&str> = input[..input.len() - stem.len()]
        .split_whitespace()
        .collect();

    let pool: Vec<(String, Kind)> = match before.as_slice() {
        // First word: the commands themselves.
        [] => super::command::ALL
            .iter()
            .map(|c| (c.name.to_string(), Kind::Command))
            .collect(),
        [verb, rest @ ..] => argument_pool(verb, rest, src),
    };

    let mut scored: Vec<(i32, Candidate)> = pool
        .into_iter()
        .filter_map(|(text, kind)| {
            let (score, matched) = score(stem, &text)?;
            Some((
                score,
                Candidate {
                    text,
                    kind,
                    matched,
                },
            ))
        })
        .collect();
    // Best score first; ties alphabetically so the list never reshuffles
    // between frames for reasons the operator cannot see.
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.text.cmp(&b.1.text)));
    scored.into_iter().map(|(_, c)| c).collect()
}

/// What a command's arguments can be. Resolving the verb through
/// [`resolve`](super::command::resolve) means an alias completes the same as
/// its canonical name
/// — `:s ` offers what `:search ` offers.
fn argument_pool(verb: &str, rest: &[&str], src: &Sources) -> Vec<(String, Kind)> {
    let name = super::command::resolve(verb)
        .map(|c| c.name)
        .unwrap_or(verb);
    let list = |v: &[String], k: Kind| v.iter().map(|s| (s.clone(), k)).collect();
    match (name, rest) {
        ("new", []) => list(&src.types, Kind::Type),
        ("tab", []) => list(&src.tabs, Kind::Tab),
        // `:rename` offers what it can rename, then the CURRENT name — so the
        // command form costs a Tab press instead of retyping a name you can see
        // on screen. That is the whole objection to renaming by command, and it
        // is answered by completion rather than by a second UI.
        ("rename", []) => ["tab", "widget"]
            .iter()
            .map(|s| ((*s).to_string(), Kind::Verb))
            .collect(),
        ("rename", ["tab"]) => vec![(src.focused_tab.clone(), Kind::Tab)],
        ("rename", ["widget"]) | ("rename", ["pane"]) => {
            vec![(src.focused_pane.clone(), Kind::Widget)]
        }
        ("widgets", []) => ["list", "reload", "trust"]
            .iter()
            .map(|s| ((*s).to_string(), Kind::Verb))
            .collect(),
        ("widgets", ["trust"]) => list(&src.widgets, Kind::Widget),
        // `:search`/`:find` take free text, and everything else takes nothing.
        // Offering a wrong list is worse than offering none: Tab would overwrite
        // what was typed with something unrelated.
        _ => Vec::new(),
    }
}

/// Fuzzy-match `needle` against `haystack`, case-insensitively.
///
/// Returns the score and the matched char positions, or `None` if `needle` is
/// not a subsequence. Subsequence rather than prefix because that is what makes
/// the feature worth having — `ab` should find `cabclear`, the way it does in
/// every editor the operator already uses.
///
/// The scoring rewards, in order: matching at the very start, matching at a word
/// boundary, and matching contiguously. A shorter candidate wins a tie, so
/// `tab` ranks above `tabbed-something` for the query `tab`.
pub fn score(needle: &str, haystack: &str) -> Option<(i32, Vec<usize>)> {
    if needle.is_empty() {
        return Some((0, Vec::new()));
    }
    let hay: Vec<char> = haystack.chars().collect();
    let mut matched = Vec::new();
    let mut score = 0i32;
    let mut hi = 0usize;
    let mut last_match: Option<usize> = None;

    for nc in needle.chars() {
        let nc = nc.to_ascii_lowercase();
        let found = hay[hi..]
            .iter()
            .position(|hc| hc.to_ascii_lowercase() == nc)
            .map(|off| hi + off)?;
        if found == 0 {
            score += 15; // matched the first character
        } else if !hay[found - 1].is_ascii_alphanumeric() {
            score += 10; // matched at a word boundary (after `-`, `_`, space)
        }
        if last_match == Some(found.saturating_sub(1)) && found > 0 {
            score += 8; // contiguous with the previous match
        }
        // Later matches are worth less, so an early hit outranks a late one.
        score -= (found as i32) / 4;
        matched.push(found);
        last_match = Some(found);
        hi = found + 1;
    }
    // Prefer the tighter candidate when the matches are equally good.
    score -= (hay.len() as i32) / 8;
    Some((score, matched))
}

/// The widget kinds offered by `:widgets trust` — the catalog plus whatever
/// scripts are loaded, deduplicated and sorted.
pub fn widget_names(catalog: &[&str], scripts: &[String]) -> Vec<String> {
    let mut set: BTreeSet<String> = catalog.iter().map(|s| (*s).to_string()).collect();
    set.extend(scripts.iter().cloned());
    set.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources() -> Sources {
        Sources {
            types: vec!["trader".into(), "team".into(), "instrument".into()],
            widgets: vec!["equity".into(), "escalate".into()],
            tabs: vec!["monitor".into(), "activity".into()],
            focused_tab: "monitor".into(),
            focused_pane: "bots".into(),
        }
    }

    fn texts(input: &str) -> Vec<String> {
        offer(input, &sources())
            .into_iter()
            .map(|c| c.text)
            .collect()
    }

    /// The point of a fuzzy match: a query finds a candidate it is not a prefix
    /// of. This is the behaviour the reference screenshot shows — `ab` listing
    /// `cabclear` and `argglobal`.
    #[test]
    fn a_query_matches_as_a_subsequence_not_only_as_a_prefix() {
        let (_, m) = score("ab", "abbreviate").expect("prefix still matches");
        assert_eq!(m, vec![0, 1]);
        let (_, m) = score("ab", "cabclear").expect("interior match");
        assert_eq!(m, vec![1, 2]);
        let (_, m) = score("ab", "argglobal").expect("scattered match");
        assert_eq!(m, vec![0, 6], "a…b, with the b at index 6");
        assert!(score("zz", "abbreviate").is_none(), "not a subsequence");
        // Case-insensitive both ways.
        assert!(score("AB", "abbreviate").is_some());
        assert!(score("ab", "ABBREVIATE").is_some());
    }

    #[test]
    fn a_prefix_match_outranks_a_scattered_one() {
        let rank = |q: &str, hay: &str| score(q, hay).expect("matches").0;
        assert!(rank("ab", "abbreviate") > rank("ab", "argglobal"));
        assert!(rank("tab", "tab") > rank("tab", "tabbed-layout"));
        // A word-boundary match beats one buried mid-word.
        assert!(rank("s", "split-rows") > rank("s", "focus"));
    }

    #[test]
    fn the_first_word_completes_commands() {
        let all = texts("");
        assert!(all.contains(&"quit".to_string()));
        assert!(all.contains(&"widgets".to_string()));
        assert_eq!(all.len(), super::super::command::ALL.len());
        // And it narrows as you type.
        assert_eq!(texts("wid"), vec!["widgets".to_string()]);
        assert!(texts("zzz").is_empty());
    }

    /// The reason to have sources at all: what is on offer depends on the verb.
    #[test]
    fn arguments_complete_against_the_right_pool() {
        assert_eq!(
            texts("new "),
            vec![
                "instrument".to_string(),
                "team".to_string(),
                "trader".to_string()
            ]
        );
        // Fuzzy, so `tr` also finds ins**tr**ument — but the prefix match wins
        // the top slot, which is the one Tab takes.
        assert_eq!(texts("new tr")[0], "trader");
        assert!(texts("new tr").contains(&"instrument".to_string()));
        assert_eq!(texts("tab mon"), vec!["monitor".to_string()]);
        assert_eq!(
            texts("widgets "),
            vec![
                "list".to_string(),
                "reload".to_string(),
                "trust".to_string()
            ]
        );
        assert_eq!(
            texts("widgets trust e").len(),
            2,
            "both scripts fuzzy-match"
        );
        // Free-text commands offer nothing rather than something wrong.
        assert!(texts("search ").is_empty());
        assert!(texts("find any").is_empty());
        // A command that takes no argument offers nothing for a second word.
        assert!(texts("quit ").is_empty());
    }

    /// An alias must complete like the command it names, or `:s` and `:search`
    /// would behave differently for no reason the operator could see.
    #[test]
    fn an_alias_completes_like_its_canonical_command() {
        // `:s` is `search`, which takes free text — so no offers, same as
        // `:search`. The interesting case is that it does not fall through to
        // some other pool.
        assert_eq!(texts("s "), texts("search "));
        assert_eq!(texts("f "), texts("find "));
    }

    #[test]
    fn the_token_under_the_cursor_is_the_last_word() {
        assert_eq!(token_at_end(""), (0, ""));
        assert_eq!(token_at_end("new"), (0, "new"));
        // A trailing space starts a NEW, empty token — so `:new ` offers every
        // type instead of re-offering `new`.
        assert_eq!(token_at_end("new "), (4, ""));
        assert_eq!(token_at_end("new tr"), (4, "tr"));
        assert_eq!(token_at_end("widgets trust eq"), (14, "eq"));
    }

    /// Tab inserts the highlighted offer; Tab again moves to the next one and
    /// replaces it — cycling against what was TYPED, not against the last
    /// insertion.
    #[test]
    fn tab_cycles_through_the_offers_against_the_typed_stem() {
        let src = sources();
        let mut c = Completion::compute("new t", &src).expect("offers");
        let names: Vec<&str> = c.items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(names, ["team", "trader", "instrument"]);

        // First Tab takes the highlighted offer rather than stepping past it.
        assert_eq!(c.cycle("new t", 1), "new team");
        assert_eq!(c.sel, 0);
        // Second Tab moves on, replacing the first insertion.
        assert_eq!(c.cycle("new t", 1), "new trader");
        assert_eq!(c.sel, 1);
        assert_eq!(c.cycle("new t", 1), "new instrument");
        // And it wraps.
        assert_eq!(c.cycle("new t", 1), "new team");
        // Shift-Tab goes back the other way.
        assert_eq!(c.cycle("new t", -1), "new instrument");
    }

    /// Browsing moves the highlight only; the line is untouched until Tab
    /// commits. After browsing, Tab takes what is highlighted rather than
    /// stepping past it — the highlight has to mean what it looks like.
    #[test]
    fn arrows_browse_the_list_and_tab_commits_what_is_highlighted() {
        let src = sources();
        let mut c = Completion::compute("new t", &src).expect("offers");
        assert_eq!(c.sel, 0);

        c.select(1);
        assert_eq!(c.sel, 1, "moved");
        assert!(!c.accepted, "browsing does not put anything on the line");
        c.select(1);
        assert_eq!(c.sel, 2);

        // Tab now takes the highlighted one, not the one after it.
        assert_eq!(c.cycle("new t", 1), "new instrument");
        assert_eq!(c.sel, 2);

        // And it wraps in both directions.
        let mut c = Completion::compute("new t", &src).expect("offers");
        c.select(-1);
        assert_eq!(c.sel, c.items.len() - 1, "up from the top wraps to the end");
        c.select(1);
        assert_eq!(c.sel, 0);
    }

    #[test]
    fn completing_the_first_word_replaces_only_that_word() {
        let src = sources();
        let mut c = Completion::compute("wid", &src).expect("offers");
        assert_eq!(c.cycle("wid", 1), "widgets");
        assert_eq!(c.token_start, 0);
    }

    #[test]
    fn nothing_to_offer_means_no_popup() {
        let src = sources();
        assert!(Completion::compute("zzz", &src).is_none());
        assert!(Completion::compute("search ", &src).is_none());
    }

    #[test]
    fn the_window_follows_the_selection() {
        let src = sources();
        let mut c = Completion::compute("", &src).expect("every command");
        assert!(c.items.len() > 3);
        c.sel = c.items.len() - 1;
        c.scroll_into_view(3);
        assert_eq!(c.top, c.items.len() - 3, "the last row is visible");
        c.sel = 0;
        c.scroll_into_view(3);
        assert_eq!(c.top, 0);
    }

    /// `:rename` completes what it can rename, then the CURRENT name — so the
    /// command costs a Tab press instead of retyping a name already on screen.
    /// That is the whole objection to renaming by command.
    #[test]
    fn rename_offers_its_targets_and_then_the_current_name() {
        let src = sources();
        let c = Completion::compute("rename ", &src).expect("offers");
        let words: Vec<&str> = c.items.iter().map(|i| i.text.as_str()).collect();
        assert!(
            words.contains(&"tab") && words.contains(&"widget"),
            "{words:?}"
        );

        // Then the thing's own name, ready to be edited rather than retyped.
        let c = Completion::compute("rename tab ", &src).expect("offers");
        assert_eq!(
            c.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(),
            vec!["monitor"],
            "the STORED name, not the shouted label"
        );
        let c = Completion::compute("rename widget ", &src).expect("offers");
        assert_eq!(
            c.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(),
            vec!["bots"]
        );
        // `pane` is the same thing under its other name.
        assert!(Completion::compute("rename pane ", &src).is_some());

        // Tab fills it in, and the rest of the line is the operator's to edit.
        let mut c = Completion::compute("rename tab ", &src).expect("offers");
        assert_eq!(c.cycle("rename tab ", 1), "rename tab monitor");
    }

    #[test]
    fn widget_names_merge_the_catalog_and_the_scripts_without_duplicates() {
        let names = widget_names(&["bots", "runs"], &["equity".into(), "bots".into()]);
        assert_eq!(names, vec!["bots", "equity", "runs"], "sorted, deduped");
    }
}
