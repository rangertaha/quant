//! Completion for the `:` command line — what Tab offers, and why.
//!
//! Two halves, kept apart because they fail differently. [`score`] is the
//! matcher: a subsequence fuzzy match that reports WHICH characters it matched,
//! so the popup can show the operator why a candidate is in the list. `offer`
//! is the source: it decides what is even a candidate at the cursor, which
//! depends on where the cursor is — the first word completes command names, and
//! after that it completes that command's arguments.
//!
//! Context-sensitivity is the whole value. A flat list of every command and
//! every workspace name would "work" and be useless: `:workspace ` should offer
//! the workspaces you can go to, not the verbs you cannot.
//!
//! Neither half touches the terminal. The popup that draws this lives in
//! `ui.rs`; here it is a scored, sorted list of strings.

/// What a candidate IS, which is all the popup needs to pick its glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Command,
    /// A sub-command word, e.g. the `tab` of `:rename tab`.
    Verb,
    /// A widget kind.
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
/// so this module stays pure and testable: the snapshot and the tile tree are
/// the app's business.
#[derive(Debug, Default, Clone)]
pub struct Sources {
    /// The workspaces, AS `:workspace` ADDRESSES THEM — a stored name, or the
    /// number for one that has never been named. Not the drawn label (`1
    /// MONITOR`), which is not something the command resolves.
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
    /// Rows the popup drew last time, reported back by the renderer.
    ///
    /// The window has to be computed against the height that will be DRAWN, and
    /// only the renderer knows it — the box is bounded by the space above the
    /// `:` line. `None` before the first draw, which is before the operator can
    /// have pressed anything that scrolls.
    pub rows: Option<usize>,
}

impl super::super::paint::ui::Windowed for Completion {
    fn top(&self) -> usize {
        self.top
    }
    fn sel(&self) -> usize {
        self.sel
    }
    fn len(&self) -> usize {
        self.items.len()
    }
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
            rows: None,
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
        self.scroll_into_view(self.visible_rows());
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
        self.scroll_into_view(self.visible_rows());
    }

    /// Keep the selection inside the visible window.
    ///
    /// Through the console's one windowing function, and against the height the
    /// popup ACTUALLY drew rather than `MAX_ROWS`. The popup is only as tall as
    /// the space above the `:` line allows, so on a short terminal scrolling
    /// against 10 put the selection below the box: `Up` at the end of a long
    /// list appeared to do nothing, no row was highlighted, and `Tab` then
    /// inserted an offer the operator never saw.
    pub fn scroll_into_view(&mut self, rows: usize) {
        self.top =
            super::super::paint::ui::window_start(self.top, self.sel, rows, self.items.len());
    }

    /// How many rows the popup will draw — [`MAX_ROWS`] until it has been drawn
    /// once, then whatever it actually got.
    fn visible_rows(&self) -> usize {
        self.rows.unwrap_or(MAX_ROWS)
    }
}

/// Most rows the popup shows at once. More than this and it stops being a hint
/// and starts being a window.
pub const MAX_ROWS: usize = 10;

/// The byte offset and text of the token the cursor sits in — the last
/// whitespace-separated word, or an empty token when the line ends in a space
/// (so `:rename ` offers what it can rename rather than re-offering `rename`).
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

/// The words already typed after the verb, and what the console knows, to the
/// candidates for the word being typed now.
type ArgumentPool = fn(&[&str], &Sources) -> Vec<(String, Kind)>;

/// Which commands complete their arguments, and how.
///
/// **A table, not match arms, because a table can be WALKED.** The first word of
/// the line is offered straight out of [`command::ALL`](super::command::ALL), so
/// it cannot disagree with the registry; the argument completers are the half
/// that can, because each one names its command by hand. When a command is
/// deleted from the registry its arm here stays behind as a rule that never
/// fires again, and nothing says so — which is exactly what happened to `:new`'s
/// entity-type completion, which outlived the `new` command.
///
/// `every_argument_completer_names_a_command` walks this table and resolves each
/// name against the registry, so that drift is a failing test instead of dead
/// code nobody reads.
///
/// Canonical names only, never aliases: [`argument_pool`] resolves the typed
/// verb before looking here, so `:s ` offers what `:search ` offers.
const ARGUMENT_POOLS: &[(&str, ArgumentPool)] = &[
    ("workspace", workspace_arguments),
    ("rename", rename_arguments),
];

/// What a command's arguments can be — nothing, unless it is in
/// [`ARGUMENT_POOLS`].
///
/// A command not in the table offers nothing rather than something wrong:
/// `:search`/`:find` take free text, and Tab overwriting what was typed with an
/// unrelated word is worse than Tab doing nothing.
fn argument_pool(verb: &str, rest: &[&str], src: &Sources) -> Vec<(String, Kind)> {
    let name = super::command::resolve(verb)
        .map(|c| c.name)
        .unwrap_or(verb);
    ARGUMENT_POOLS
        .iter()
        .find(|(n, _)| *n == name)
        .map_or_else(Vec::new, |(_, pool)| pool(rest, src))
}

/// `:workspace ` offers the workspaces there are to go to.
fn workspace_arguments(rest: &[&str], src: &Sources) -> Vec<(String, Kind)> {
    match rest {
        [] => src.tabs.iter().map(|t| (t.clone(), Kind::Tab)).collect(),
        _ => Vec::new(),
    }
}

/// `:rename` offers what it can rename, then the CURRENT name — so the command
/// form costs a Tab press instead of retyping a name you can see on screen. That
/// is the whole objection to renaming by command, and it is answered by
/// completion rather than by a second UI.
fn rename_arguments(rest: &[&str], src: &Sources) -> Vec<(String, Kind)> {
    match rest {
        [] => ["tab", "widget"]
            .iter()
            .map(|s| ((*s).to_string(), Kind::Verb))
            .collect(),
        ["tab"] => named(&src.focused_tab, Kind::Tab),
        ["widget"] | ["pane"] => named(&src.focused_pane, Kind::Widget),
        _ => Vec::new(),
    }
}

/// The current name as an offer — and NOTHING when there is no current name.
///
/// A name is the one candidate here, and it can legitimately be empty: a
/// workspace nobody has named has none. Offered unconditionally it became a
/// BLANK ROW in the popup — `score("", "")` matches, so the row was real — and
/// Tab then "completed" the token to the empty string. An offer that inserts
/// nothing is worse than no popup at all, which is what a nameless thing gets.
fn named(name: &str, kind: Kind) -> Vec<(String, Kind)> {
    if name.is_empty() {
        return Vec::new();
    }
    vec![(name.to_string(), kind)]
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
/// Case-fold one character, 1:1.
///
/// `to_ascii_lowercase` was the whole fold, so a candidate that needs any other
/// alphabet could never be offered although the doc says "case-insensitively" —
/// `ü` matched nothing against a workspace named `Ürün`, and the popup did not
/// appear at all.
///
/// The FIRST character of the full lowering, not the whole of it: a proper fold
/// can change length (`İ` lowers to two characters), and `score` returns match
/// positions into the haystack that the renderer highlights. A fold that shifted
/// those indices would underline the wrong letters, which is a worse bug than
/// the one being fixed. One-to-one is exact for Latin, Greek and Cyrillic, which
/// is every alphabet a workspace or pane name here is written in.
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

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
        let nc = fold(nc);
        let found = hay[hi..]
            .iter()
            .position(|hc| fold(*hc) == nc)
            .map(|off| hi + off)?;
        if found == 0 {
            score += 15; // matched the first character
        } else if !hay[found - 1].is_alphanumeric() {
            // A word boundary — after `-`, `_`, a space. `is_alphanumeric`, not
            // its ASCII cousin: `é` is a letter, and asking the ASCII question
            // called every non-ASCII character a separator, so `Ürün` scored a
            // boundary bonus in the middle of a word.
            score += 10;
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

#[cfg(test)]
mod tests {

    /// Matching is case-insensitive in EVERY alphabet, not just ASCII.
    ///
    /// `to_ascii_lowercase` was the whole fold, so a candidate needing any other
    /// alphabet could never be offered although the doc says "case-insensitively":
    /// `ü` scored nothing against `Ürün`, `score` returned `None`, and the popup
    /// did not appear at all.
    #[test]
    fn folding_is_not_ascii_only() {
        for (needle, hay) in [
            ("ü", "Ürün"),
            ("Ü", "ürün"),
            ("é", "Événement"),
            ("ß", "ß"),
            ("и", "Индекс"),
            ("σ", "Σίγμα"),
        ] {
            assert!(
                score(needle, hay).is_some(),
                "{needle:?} should match {hay:?}"
            );
        }
        // And the positions it reports are still indices into the haystack's
        // CHARS, so the renderer underlines the letters that matched.
        let (_, at) = score("rü", "Ürün").expect("a match");
        let chars: Vec<char> = "Ürün".chars().collect();
        assert_eq!(at.len(), 2);
        assert_eq!(chars[at[0]], 'r');
        assert_eq!(chars[at[1]], 'ü');

        // A non-ASCII LETTER is not a word boundary. Asking the ASCII question
        // scored a bonus in the middle of a word, which ranked it above a
        // candidate that really did match at a boundary.
        let mid = score("n", "Ürün").expect("a match").0;
        let boundary = score("n", "Ür-n").expect("a match").0;
        assert!(
            boundary > mid,
            "a real boundary outranks the middle of a word: {boundary} vs {mid}"
        );
    }
    use super::*;

    fn sources() -> Sources {
        Sources {
            tabs: vec!["monitor".into(), "activity".into(), "markets".into()],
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

    /// The first word IS the registry: every command in `command::ALL` is
    /// offered, and typing one in full offers it first — so a command added to
    /// or removed from the registry is completable, or not, without anyone
    /// touching this module.
    #[test]
    fn the_first_word_completes_every_command_in_the_registry() {
        let all = texts("");
        assert_eq!(all.len(), super::super::command::ALL.len());
        for c in super::super::command::ALL {
            assert!(
                all.contains(&c.name.to_string()),
                "`{}` is a command but Tab does not offer it",
                c.name
            );
            assert_eq!(
                texts(c.name).first().map(String::as_str),
                Some(c.name),
                "typing `{}` in full offers it first",
                c.name
            );
        }
        // And it narrows as you type.
        assert!(texts("zzz").is_empty());
    }

    /// EVERY argument completer names a command that still exists.
    ///
    /// The first word comes straight from the registry and so cannot drift; the
    /// per-command argument pools are the half that can, because each names its
    /// command by hand. `:new` completed entity types for as long as it took
    /// someone to notice that the `new` command had been deleted — this walks
    /// the table so the next one fails a test instead.
    #[test]
    fn every_argument_completer_names_a_command_that_exists() {
        for (name, _) in ARGUMENT_POOLS {
            let found = super::super::command::resolve(name).unwrap_or_else(|| {
                panic!(
                    "complete.rs completes arguments for `:{name}`, which is not a \
                     command in command::ALL — the completer and the command \
                     registry have drifted"
                )
            });
            assert_eq!(
                found.name, *name,
                "`{name}` is an alias of `{}`; argument pools are looked up by \
                 canonical name, so this arm would never fire",
                found.name
            );
        }
    }

    /// The reason to have sources at all: what is on offer depends on the verb.
    #[test]
    fn arguments_complete_against_the_right_pool() {
        assert_eq!(
            texts("workspace "),
            vec![
                "activity".to_string(),
                "markets".to_string(),
                "monitor".to_string()
            ]
        );
        // Fuzzy, so `mrk` finds ma**rk**ets without being its prefix.
        assert_eq!(texts("workspace mrk"), vec!["markets".to_string()]);
        assert_eq!(texts("tab mon"), vec!["monitor".to_string()]);
        // Free-text commands offer nothing rather than something wrong.
        assert!(texts("search ").is_empty());
        assert!(texts("find any").is_empty());
        // A command that takes no argument offers nothing for a second word.
        assert!(texts("quit ").is_empty());
        // And a word that is no longer a command offers nothing at all, rather
        // than a pool left behind by the command that used to take it.
        assert!(texts("new ").is_empty());
        assert!(texts("sources ").is_empty());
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
        // And an alias of a command that DOES complete gets the same pool, which
        // is what the table being keyed by canonical name buys.
        assert_eq!(texts("ws "), texts("workspace "));
        assert_eq!(texts("tab "), texts("workspace "));
        assert!(!texts("ws ").is_empty(), "and it is not empty either way");
    }

    #[test]
    fn the_token_under_the_cursor_is_the_last_word() {
        assert_eq!(token_at_end(""), (0, ""));
        assert_eq!(token_at_end("rename"), (0, "rename"));
        // A trailing space starts a NEW, empty token — so `:rename ` offers what
        // can be renamed instead of re-offering `rename`.
        assert_eq!(token_at_end("rename "), (7, ""));
        assert_eq!(token_at_end("rename ta"), (7, "ta"));
    }

    /// Tab inserts the highlighted offer; Tab again moves to the next one and
    /// replaces it — cycling against what was TYPED, not against the last
    /// insertion.
    #[test]
    fn tab_cycles_through_the_offers_against_the_typed_stem() {
        let src = sources();
        let mut c = Completion::compute("workspace t", &src).expect("offers");
        let names: Vec<&str> = c.items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(names, ["activity", "markets", "monitor"]);

        // First Tab takes the highlighted offer rather than stepping past it.
        assert_eq!(c.cycle("workspace t", 1), "workspace activity");
        assert_eq!(c.sel, 0);
        // Second Tab moves on, replacing the first insertion.
        assert_eq!(c.cycle("workspace t", 1), "workspace markets");
        assert_eq!(c.sel, 1);
        assert_eq!(c.cycle("workspace t", 1), "workspace monitor");
        // And it wraps.
        assert_eq!(c.cycle("workspace t", 1), "workspace activity");
        // Shift-Tab goes back the other way.
        assert_eq!(c.cycle("workspace t", -1), "workspace monitor");
    }

    /// Browsing moves the highlight only; the line is untouched until Tab
    /// commits. After browsing, Tab takes what is highlighted rather than
    /// stepping past it — the highlight has to mean what it looks like.
    #[test]
    fn arrows_browse_the_list_and_tab_commits_what_is_highlighted() {
        let src = sources();
        let mut c = Completion::compute("workspace t", &src).expect("offers");
        assert_eq!(c.sel, 0);

        c.select(1);
        assert_eq!(c.sel, 1, "moved");
        assert!(!c.accepted, "browsing does not put anything on the line");
        c.select(1);
        assert_eq!(c.sel, 2);

        // Tab now takes the highlighted one, not the one after it.
        assert_eq!(c.cycle("workspace t", 1), "workspace monitor");
        assert_eq!(c.sel, 2);

        // And it wraps in both directions.
        let mut c = Completion::compute("workspace t", &src).expect("offers");
        c.select(-1);
        assert_eq!(c.sel, c.items.len() - 1, "up from the top wraps to the end");
        c.select(1);
        assert_eq!(c.sel, 0);
    }

    #[test]
    fn completing_the_first_word_replaces_only_that_word() {
        let src = sources();
        let mut c = Completion::compute("ren", &src).expect("offers");
        assert_eq!(c.token_start, 0);
        assert_eq!(c.cycle("ren", 1), "rename");
    }

    #[test]
    fn nothing_to_offer_means_no_popup() {
        let src = sources();
        assert!(Completion::compute("zzz", &src).is_none());
        assert!(Completion::compute("search ", &src).is_none());
        // Including for a verb the registry no longer has.
        assert!(Completion::compute("new t", &src).is_none());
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
}
