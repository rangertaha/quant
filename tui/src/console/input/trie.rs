//! The keymap as a sequence trie — vim-nested key resolution.
//!
//! # The rule: i3 for the tiling system, vi for everything inside it
//!
//! The console is a hybrid, and the split is by LAYER, not by taste:
//!
//! | Layer | Feel | Keys |
//! |---|---|---|
//! | Windows — navigate and arrange panes | **i3** | `Alt`-modified: `alt-hjkl` focus, `alt-HJKL` move, `alt-v`/`alt-b` split, `alt-e` split-toggle, `alt-f` fullscreen, `alt-space` float, `alt-1..9` workspaces |
//! | Content — act inside the focused widget | **vi** | bare keys: `hjkl`, `e`, `v`, `/`, `y`, `dd`, `g t` |
//! | Application — tell the console to do something | **vi** | the `:` line: `:w`, `:q`, `:events` |
//!
//! **Modified means window, bare means content, `:` means application.** That
//! one sentence decides every binding question, and every collision this
//! console has had was the boundary leaking: the config editor's rail reading
//! `alt-h` as its HELP mnemonic, and a grid reading a bare `e` as edit mode
//! when the terminal split an `Alt+e` into `Esc` and `e`.
//!
//! It also says what NOT to bind. A bare letter must never reach the window
//! layer — the operator is typing into something — and a modified chord must
//! never be read as content, because the window layer owns those.
//!
//! Bindings are key SEQUENCES, not single keys. Keys are fed one at a time
//! into a [`Pending`] state; each returns [`Resolve::Pending`] (a prefix of
//! some binding — keep waiting, show which-key), [`Resolve::Action`] (a
//! sequence completed, with any leading vim count), or [`Resolve::None`] (no
//! binding — reset). Nothing here privileges a leader key: the defaults bind
//! single Alt chords, `dd`/`gt` are ordinary sequences, a leader an operator
//! adds is just a longer one, and leading digits are counts. Bindings are data:
//! defaults here, overlaid by the local keybinding file (precedence: user >
//! defaults). The insert/normal boundary is the app's call — in insert state it
//! does not consult the trie at all.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// One key press, normalized: the char case carries shift, so only ctrl/alt
/// are tracked separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chord {
    pub code: KeyCode,
    pub ctrl: bool,
    pub alt: bool,
}

impl Chord {
    pub fn from_event(k: &KeyEvent) -> Chord {
        Chord {
            code: k.code,
            ctrl: k.modifiers.contains(KeyModifiers::CONTROL),
            alt: k.modifiers.contains(KeyModifiers::ALT),
        }
    }

    /// Parse one token like `ctrl-w`, `g`, `H`, `esc`, `f5`, `+`.
    pub fn parse(tok: &str) -> Option<Chord> {
        let mut ctrl = false;
        let mut alt = false;
        // The KEY may itself be `-`, which is also the modifier separator. A
        // token ending in `-` therefore names the minus key: `-` alone,
        // `alt--`, `ctrl--`.
        //
        // Only a lone `-` used to be handled, so every modified form was
        // unspellable — `Chord::parse("alt--")` split to `["alt", "", ""]`,
        // took `""` as the key and refused it. That made a whole class of
        // binding impossible to write, and since the DEFAULTS are built through
        // `expect`, putting one there would have panicked the console on
        // startup rather than merely being ignored.
        let owned: Vec<&str>;
        let (mods, key): (&[&str], &str) = match tok.strip_suffix('-') {
            Some(rest) => {
                owned = rest.split('-').filter(|p| !p.is_empty()).collect();
                (&owned, "-")
            }
            None => {
                owned = tok.split('-').collect();
                let (last, rest) = owned.split_last()?;
                (rest, *last)
            }
        };
        let mut shift = false;
        for m in mods {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "c" => ctrl = true,
                "alt" | "a" | "meta" | "m" => alt = true,
                "shift" | "s" => shift = true,
                _ => return None,
            }
        }
        let code = parse_code(key)?;
        // Shift rides in the CHAR case — `shift-a` is `A`, and that is the only
        // place a `Chord` can carry it. For a NAMED key it used to be dropped on
        // the floor, so `keys = "shift-tab"` parsed clean, reported no problem,
        // and bound plain `Tab` — silently REPLACING whatever `Tab` did, since
        // `overlay` matches on `(mode, seq)`. The operator's Shift-Tab still did
        // nothing and their Tab did something new.
        //
        // Terminals send Shift-Tab as its own code, which this console already
        // matches elsewhere, so that one is spellable and is translated here.
        // Every other `shift-<named>` arrives as the plain key plus a modifier a
        // `Chord` has no room for, so it is REFUSED and reported as a bad key
        // rather than quietly becoming a different binding.
        let code = match (shift, code) {
            (true, KeyCode::Tab) => KeyCode::BackTab,
            (true, KeyCode::Char(_)) | (false, _) => code,
            (true, _) => return None,
        };
        Some(Chord { code, ctrl, alt })
    }

    /// Short display for which-key / help (`C-w`, `g`, `Esc`, `F5`).
    pub fn display(&self) -> String {
        let mut s = String::new();
        if self.ctrl {
            s.push_str("C-");
        }
        if self.alt {
            s.push_str("A-");
        }
        s.push_str(&code_name(self.code));
        s
    }
}

fn parse_code(key: &str) -> Option<KeyCode> {
    Some(match key.to_ascii_lowercase().as_str() {
        "esc" | "escape" => KeyCode::Esc,
        "tab" => KeyCode::Tab,
        "backtab" | "shifttab" => KeyCode::BackTab,
        "enter" | "cr" | "return" => KeyCode::Enter,
        "space" => KeyCode::Char(' '),
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "bs" | "backspace" => KeyCode::Backspace,
        // THE PAGING AND EDGE KEYS. The grid has answered to all four since it
        // was written and the keymap could not SPELL them, so `widget` mode had
        // no page keys at all — a binding for them parsed as `BadKeys` and was
        // dropped. Both spellings of each, because a keymap file is written by
        // hand and `pgdn` is what half the world calls it.
        "pagedown" | "pgdn" => KeyCode::PageDown,
        "pageup" | "pgup" => KeyCode::PageUp,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        f if f.starts_with('f') && f.len() > 1 && f[1..].chars().all(|c| c.is_ascii_digit()) => {
            KeyCode::F(f[1..].parse().ok()?)
        }
        // single character — keep original case (case carries shift)
        _ if key.chars().count() == 1 => KeyCode::Char(key.chars().next()?),
        _ => return None,
    })
}

fn code_name(code: KeyCode) -> String {
    match code {
        KeyCode::Esc => "Esc".into(),
        KeyCode::Tab => "Tab".into(),
        KeyCode::BackTab => "S-Tab".into(),
        KeyCode::Enter => "Enter".into(),
        KeyCode::Up => "↑".into(),
        KeyCode::Down => "↓".into(),
        KeyCode::Left => "←".into(),
        KeyCode::Right => "→".into(),
        KeyCode::Backspace => "BS".into(),
        KeyCode::PageDown => "PgDn".into(),
        KeyCode::PageUp => "PgUp".into(),
        KeyCode::Home => "Home".into(),
        KeyCode::End => "End".into(),
        KeyCode::F(n) => format!("F{n}"),
        KeyCode::Char(' ') => "Space".into(),
        KeyCode::Char(c) => c.to_string(),
        other => format!("{other:?}"),
    }
}

/// One row of the help page: what to press, what it does, and — when there is
/// one — the command that does the same thing.
///
/// The command is what makes the page usable rather than merely readable: a row
/// can be run from the `:` line without first memorising its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpRow {
    pub keys: String,
    pub help: String,
    pub command: Option<String>,
}

/// One binding: a mode, a key sequence, the action name it fires, and help.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub mode: String,
    pub seq: Vec<Chord>,
    pub action: String,
    pub help: String,
}

/// Why `parse_binding` refused a binding.
#[derive(Debug, PartialEq)]
pub enum BindError {
    BadKeys,
    /// A lone ESC is timing-ambiguous in terminals — forbidden in sequences.
    EscInSequence,
}

/// Parse a keybinding-file entry (`mode`, `keys`, `action`) into a `Binding`.
pub fn parse_binding(
    mode: &str,
    keys: &str,
    action: &str,
    help: &str,
) -> Result<Binding, BindError> {
    let mut seq = Vec::new();
    for tok in keys.split_whitespace() {
        let chord = Chord::parse(tok).ok_or(BindError::BadKeys)?;
        if chord.code == KeyCode::Esc {
            return Err(BindError::EscInSequence);
        }
        seq.push(chord);
    }
    if seq.is_empty() {
        return Err(BindError::BadKeys);
    }
    Ok(Binding {
        mode: mode.to_string(),
        seq,
        action: action.to_string(),
        help: help.to_string(),
    })
}

/// One entry of the local `keybindings.toml`: the operator's
/// bindings, which win over the defaults.
#[derive(serde::Deserialize)]
struct BindingEntry {
    mode: String,
    keys: String,
    action: String,
    #[serde(default)]
    help: String,
}

/// The keybindings file's path under a config directory.
pub fn path(config_dir: &std::path::Path) -> std::path::PathBuf {
    config_dir.join("console").join("keybindings.toml")
}

/// The defaults, as a file — see [`super::super::config`], which writes it on first
/// run.
///
/// An EMPTY overlay. This file does not restate the built-in bindings: it is
/// applied ON TOP of them, so a template listing them all would turn every
/// default into a copy the operator now owns and then has to maintain by hand.
/// An empty array binds nothing and changes nothing — the operator adds the
/// entries they want, in the `{"mode","keys","action"}` shape `load_bindings`
/// reads.
pub fn default_file() -> String {
    "# Your key bindings, applied ON TOP of the built-in ones — so this file starts
# empty and stays as short as the changes you actually want. `:help` (or F1)
# lists what is bound now.
#
# Each entry is a mode, a key SEQUENCE, and the action it fires:
#
#   [[bindings]]
#   mode   = \"normal\"          # normal | resize
#   keys   = \"ctrl-w x\"        # space-separated chords: ctrl-w, g, H, f5, +
#   action = \"close\"           # a tree verb, or any `:` command with its args
#   help   = \"close the pane\"  # shown in the which-key drawer
#
# `esc` cannot appear in a sequence — it is timing-ambiguous in a terminal.
# An entry that will not parse is reported on the health board (`:events`),
# never silently ignored.
"
    .to_string()
}

/// Parse the local keybindings file (a JSON array of `{mode, keys, action}`).
/// Invalid entries (bad keys, Esc-in-sequence) are skipped, not fatal; a
/// malformed file yields no overrides.
pub fn load_bindings(text: &str) -> Vec<Binding> {
    load_bindings_reporting(text).0
}

/// The same, plus what it could not read.
///
/// The silent version discarded a malformed FILE in total silence and every
/// unreadable ENTRY with it — a trailing comma, a `ctl-w` typo, a capitalised
/// mode — and the console started with every override quietly gone and nothing
/// anywhere saying so. The operator's only symptom is that their keys do
/// nothing, which reads as the binding never having worked.
///
/// Reported rather than logged: the console owns the screen by the time this
/// runs, so an `eprintln!` lands under the alternate buffer where nobody will
/// ever see it. The problems go to the health board instead.
pub fn load_bindings_reporting(text: &str) -> (Vec<Binding>, Vec<String>) {
    load_entries(text, false)
}

/// The same for a file whose format is known — TOML for `keybindings.toml`, the
/// bare JSON array for the `keybindings.toml` an existing install may have.
pub fn load_bindings_from(text: &str, toml: bool) -> (Vec<Binding>, Vec<String>) {
    load_entries(text, toml)
}

/// TOML wraps the list in a table (`[[bindings]]`) because TOML has no
/// top-level array; the JSON form was a bare array. Both reach the same
/// `BindingEntry` list, so everything below this line is shared.
#[derive(serde::Deserialize)]
struct BindingsFile {
    #[serde(default)]
    bindings: Vec<BindingEntry>,
}

fn load_entries(text: &str, toml_format: bool) -> (Vec<Binding>, Vec<String>) {
    let parsed: Result<Vec<BindingEntry>, String> = if toml_format {
        toml::from_str::<BindingsFile>(text)
            .map(|f| f.bindings)
            .map_err(|e| e.to_string())
    } else {
        serde_json::from_str(text).map_err(|e| e.to_string())
    };
    let entries: Vec<BindingEntry> = match parsed {
        Ok(e) => e,
        Err(e) => {
            // The whole file is unusable — say so once, rather than reporting
            // nothing and behaving as though it were empty.
            return (Vec::new(), vec![format!("unreadable: {e}")]);
        }
    };
    let mut out = Vec::new();
    let mut problems = Vec::new();
    for e in entries {
        match parse_binding(&e.mode, &e.keys, &e.action, &e.help) {
            Ok(b) => out.push(b),
            Err(why) => problems.push(format!(
                "{:?} {:?}: {}",
                e.mode,
                e.keys,
                match why {
                    BindError::BadKeys => "not a key sequence",
                    BindError::EscInSequence => "esc cannot appear in a sequence",
                }
            )),
        }
    }
    (out, problems)
}

/// In-progress key sequence (the app holds one; the trie reads/updates it).
#[derive(Debug, Default)]
pub struct Pending {
    pub count: Option<u32>,
    pub chords: Vec<Chord>,
}

impl Pending {
    pub fn reset(&mut self) {
        self.count = None;
        self.chords.clear();
    }
    pub fn is_active(&self) -> bool {
        self.count.is_some() || !self.chords.is_empty()
    }
}

/// One row of the which-key drawer: a key you can press next, what it does, and
/// — when it is a prefix rather than an action — how many bindings live under
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhichKey {
    /// The chord to press, as displayed (`C-w`, `g`, `F1`).
    pub key: String,
    /// The binding's own help. For a pure prefix this is the help of one of the
    /// bindings under it, which is why the drawer shows `+N keys` instead.
    pub label: String,
    /// 0 for an action; otherwise the number of bindings reachable through it.
    pub group: usize,
}

impl WhichKey {
    /// What the drawer prints: an action's help, or `+N keys` for a prefix —
    /// the which-key convention, where `+` reads as "there is more in here".
    pub fn display(&self) -> String {
        if self.group == 0 {
            self.label.clone()
        } else if self.group == 1 {
            format!("+{}", self.label)
        } else {
            format!("+{} keys", self.group)
        }
    }
}

/// The outcome of feeding one key.
#[derive(Debug, PartialEq)]
pub enum Resolve {
    /// A prefix of some binding (or a count building) — keep waiting.
    Pending,
    /// A sequence completed.
    Action { name: String, count: Option<u32> },
    /// No binding matches — the pending state was reset.
    None,
}

/// The active keymap: defaults overlaid by user bindings.
#[derive(Debug, Clone)]
pub struct Keymap {
    bindings: Vec<Binding>,
}

impl Keymap {
    /// The keymap with the window layer on `modifier`.
    pub fn with_mod_key(modifier: &str) -> Keymap {
        Keymap {
            bindings: default_bindings_with(modifier),
        }
    }
}

impl Default for Keymap {
    fn default() -> Self {
        Keymap {
            bindings: default_bindings(),
        }
    }
}

impl Keymap {
    /// Overlay user bindings: a user entry with the same (mode, seq) replaces a
    /// default; otherwise it is added. User always wins.
    pub fn overlay(&mut self, user: Vec<Binding>) {
        for b in user {
            if let Some(existing) = self
                .bindings
                .iter_mut()
                .find(|e| e.mode == b.mode && e.seq == b.seq)
            {
                *existing = b;
            } else {
                self.bindings.push(b);
            }
        }
    }

    /// Feed one key into `pending`. Leading digits become a vim count; then the
    /// chord extends the sequence and we resolve exact → prefix → none.
    /// **The bindings that apply in `mode`** — the only way to ask.
    ///
    /// Every site that needs "which bindings are live here" goes through this,
    /// and none writes its own `b.mode == mode`. That is not tidiness: the mode
    /// rule has FIVE readers — resolution, its preview, the which-key drawer,
    /// and two help listings — and it has now been got wrong twice by teaching
    /// some of them and not the others.
    ///
    /// First `resolve` learned that a level inherits `normal` while
    /// `resolve_preview` and the help listings did not, so `$mod-h` reported
    /// "(no binding)" in the key echo. Then the drawer was still comparing
    /// modes directly, so pressing `g` in `resize` left a sequence genuinely
    /// mid-build with an EMPTY drawer under it.
    ///
    /// `bindings_resolve_modes_through_one_helper` fails the build if a sixth
    /// reader hand-rolls the comparison, because the next one will otherwise be
    /// written in good faith exactly like the last two.
    fn for_mode<'a>(&'a self, mode: &'a str) -> impl Iterator<Item = &'a Binding> + 'a {
        self.bindings.iter().filter(move |b| self.in_mode(b, mode))
    }

    /// Does this binding apply in `mode`?
    ///
    /// **`normal` is the fallback every mode inherits.** The console resolves
    /// keys at a LEVEL — `pane`, `container` — and a level claims only the bare
    /// keys that mean something there. Everything global (`$mod-` chords, the
    /// `:` leader, help, quit) stays declared once, in `normal`, and reaches
    /// every level from there.
    ///
    /// Without the fallback each level would need its own copy of the global
    /// table, which is the drift `command`'s single registry exists to prevent —
    /// and an operator's `keybindings.toml` would have to say everything twice.
    ///
    /// A level binding WINS over the `normal` one for the same sequence, because
    /// the exact-mode lookup runs first: that is how bare `h` means "focus left"
    /// at PANE and "move the selection" at CONTAINER while `$mod-h` means the
    /// same thing at both.
    fn in_mode(&self, b: &Binding, mode: &str) -> bool {
        if b.mode == mode {
            return true;
        }
        b.mode == "normal" && mode != "normal" && !self.shadowed(b, mode)
    }

    /// Is this `normal` binding overridden by one in `mode`?
    fn shadowed(&self, b: &Binding, mode: &str) -> bool {
        self.bindings
            .iter()
            .any(|o| o.mode == mode && o.seq == b.seq)
    }

    pub fn resolve(&self, mode: &str, pending: &mut Pending, chord: Chord) -> Resolve {
        // Count: digits only while no chords have accumulated. `0` is a count
        // digit only once a count has begun (else it is an ordinary chord).
        if pending.chords.is_empty() && !chord.ctrl && !chord.alt {
            if let KeyCode::Char(c @ '0'..='9') = chord.code {
                // `0` is a count digit only once a count has begun (else it is
                // an ordinary chord — a potential motion binding).
                let is_count_digit = c != '0' || pending.count.is_some();
                if is_count_digit {
                    let d = c.to_digit(10).expect("ascii digit");
                    // Saturating on BOTH operations. The multiply was guarded
                    // and the add was not, so ten `9`s overflowed: a panic in
                    // debug builds (taking the TUI down) and a silent wrap to a
                    // small count in release.
                    pending.count = Some(
                        pending
                            .count
                            .unwrap_or(0)
                            .saturating_mul(10)
                            .saturating_add(d),
                    );
                    return Resolve::Pending;
                }
            }
        }

        pending.chords.push(chord);
        let seq = &pending.chords;

        if let Some(b) = self.for_mode(mode).find(|b| b.seq == *seq) {
            let out = Resolve::Action {
                name: b.action.clone(),
                count: pending.count,
            };
            pending.reset();
            return out;
        }

        if self.is_prefix(mode, seq) {
            return Resolve::Pending;
        }

        pending.reset();
        Resolve::None
    }

    /// which-key: bindings in `mode` that extend the current `pending` prefix —
    /// the next chord to press, what it does, and whether it opens a SUBMENU
    /// rather than firing. The drawer shows a submenu as `+3 keys`, which is the
    /// difference between a list you can navigate and a list you can only read.
    ///
    /// An empty prefix lists the first key of every binding — what the spacebar
    /// drawer opens onto.
    /// What `chord` WOULD do next, without consuming it — for `:keys`.
    ///
    /// A preview, so the diagnostic can say whether a key is bound without
    /// firing it. Reporting on a key by running it would make the report itself
    /// the reason the console did something.
    pub fn resolve_preview(&self, mode: &str, pending: &Pending, chord: Chord) -> Option<String> {
        let mut seq = pending.chords.clone();
        seq.push(chord);
        // An exact match fires; a prefix is still waiting.
        if let Some(b) = self.for_mode(mode).find(|b| b.seq == seq) {
            return Some(b.action.clone());
        }
        if self.is_prefix(mode, &seq) {
            return Some("(prefix — waiting)".into());
        }
        None
    }

    /// Does `seq` begin a longer binding **in this mode**?
    ///
    /// The one answer, because there were two and they disagreed. `resolve`
    /// asked `for_mode`; `resolve_preview` asked `all()`, over every binding in
    /// every mode. So `:keys` — the diagnostic whose entire job is to say
    /// whether a key is bound HERE — reported `(prefix — waiting)` for a key
    /// whose only continuation lives in another mode, while the real resolver
    /// found nothing, reset the pending sequence and passed the key to the
    /// widget. The report and the behaviour said opposite things.
    ///
    /// The mode rule is the most re-implemented rule in this file (see
    /// `bindings_resolve_modes_through_one_helper`). Ask this rather than
    /// writing the comparison again.
    fn is_prefix(&self, mode: &str, seq: &[Chord]) -> bool {
        self.for_mode(mode)
            .any(|b| b.seq.len() > seq.len() && b.seq[..seq.len()] == seq[..])
    }

    pub fn which_key_entries(&self, mode: &str, pending: &Pending) -> Vec<WhichKey> {
        let pre = &pending.chords;
        let mut out: Vec<WhichKey> = Vec::new();
        for b in self.for_mode(mode) {
            if b.seq.len() <= pre.len() || b.seq[..pre.len()] != pre[..] {
                continue;
            }
            let key = b.seq[pre.len()].display();
            // One more chord finishes this binding: a leaf. More than one: this
            // key is a prefix, and every binding sharing it counts toward the
            // group.
            let leaf = b.seq.len() == pre.len() + 1;
            match out.iter_mut().find(|e| e.key == key) {
                Some(existing) => {
                    if leaf {
                        // A key that is both a leaf and a prefix keeps the
                        // leaf's own help — that is what it fires on its own.
                        existing.label = b.help.clone();
                    } else {
                        existing.group += 1;
                    }
                }
                None => out.push(WhichKey {
                    key,
                    label: b.help.clone(),
                    group: usize::from(!leaf),
                }),
            }
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        fold_families(out)
    }

    /// Every binding active in `mode`, as `(keys, help)` pairs, for the help
    /// overlay. Sorted by key sequence so the list is stable frame to frame.
    /// The bindings for `mode`, grouped by the LAYER they belong to.
    ///
    /// The console is a hybrid — i3 for the tiling system, vi for everything
    /// inside it — and a flat alphabetical list hides that completely. Grouped,
    /// the help page teaches the rule that makes the whole keymap predictable
    /// rather than asking the operator to memorise thirty rows.
    ///
    /// The grouping is DERIVED from the rule, not maintained beside it: a
    /// modified first chord is a window command, a bare one is content. So a
    /// binding added later lands in the right section by construction, and a
    /// binding that lands in a surprising one is telling you it broke the rule.
    pub fn help_sections(&self, mode: &str) -> Vec<(&'static str, Vec<HelpRow>)> {
        let mut windows = Vec::new();
        let mut content = Vec::new();
        for b in self.for_mode(mode) {
            let keys = b
                .seq
                .iter()
                .map(Chord::display)
                .collect::<Vec<_>>()
                .join(" ");
            let label = if b.help.is_empty() {
                b.action.clone()
            } else {
                b.help.clone()
            };
            let row = HelpRow {
                keys,
                help: label,
                // Every binding names an ACTION, and an action is a command or
                // a tree verb — so a help row can hand it to the `:` line and
                // the operator can run it without learning the key first.
                command: Some(b.action.clone()),
            };
            let modified = b.seq.first().is_some_and(|c| c.ctrl || c.alt);
            if modified {
                windows.push(row);
            } else {
                content.push(row);
            }
        }
        let by_key = |a: &HelpRow, b: &HelpRow| a.keys.cmp(&b.keys);
        windows.sort_by(by_key);
        content.sort_by(by_key);
        let mut out = Vec::new();
        if !windows.is_empty() {
            out.push(("WINDOWS · i3 — navigate and arrange panes", windows));
        }
        if !content.is_empty() {
            out.push(("TABS · vi — motions between root tabs", content));
        }
        out
    }

    pub fn help(&self, mode: &str) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .for_mode(mode)
            .map(|b| {
                let keys = b
                    .seq
                    .iter()
                    .map(Chord::display)
                    .collect::<Vec<_>>()
                    .join(" ");
                let label = if b.help.is_empty() {
                    b.action.clone()
                } else {
                    b.help.clone()
                };
                (keys, label)
            })
            .collect();
        out.sort();
        out
    }

    /// **The key that fires `action` in `mode`, spelled the way it is drawn.**
    ///
    /// The reverse of [`Self::resolve`], and the one thing that lets a hint name
    /// a VERB instead of a keystroke. A hint written as a literal — `"Ctrl-w n
    /// add"` on the opening status line — is a promise nothing keeps: the window
    /// leader became single Alt chords and the line went on advertising a chord
    /// no operator could press, on the very first frame of every session. It is
    /// also wrong for anyone who set `mod_key` or wrote a `keybindings.toml`,
    /// because a literal cannot know what they chose.
    ///
    /// Rendered through here it cannot go stale: the hint says whatever is bound
    /// today, in this operator's build, or — when nothing is — says nothing at
    /// all rather than naming a dead key.
    ///
    /// The SHORTEST sequence wins — `g t` and `alt-Tab` may both reach a tab,
    /// and a hint should offer the one that is fewer presses. Ties break on
    /// DECLARATION order, which is not arbitrary: the defaults are hand-ordered
    /// and the first spelling of an action is the one its author considers
    /// primary, so `find` offers `C-r` rather than the `A-D` an alphabetical
    /// tie-break picked — a chord one shift key away from `A-d`, which adds a
    /// pane. `overlay` replaces a default IN PLACE, so an operator who rebinds
    /// the primary still sees their own key here.
    pub fn key_for(&self, mode: &str, action: &str) -> Option<String> {
        self.for_mode(mode)
            .filter(|b| b.action == action)
            .map(|b| {
                b.seq
                    .iter()
                    .map(Chord::display)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            // `min_by_key` keeps the FIRST minimum, which is the tie-break.
            .min_by_key(|k| k.chars().count())
    }

    /// Every binding, defaults and overlay — **tests only**.
    ///
    /// It used to be reachable from production, and `:keys` used it for its
    /// prefix test: a mode-BLIND accessor sitting beside the mode-scoped one,
    /// which is the affordance that made this file's most-repeated bug
    /// expressible. Production asks `for_mode` or `is_prefix`; a test that
    /// wants to survey every mode at once asks this.
    #[cfg(test)]
    fn all(&self) -> &[Binding] {
        &self.bindings
    }
}

fn b(mode: &str, keys: &str, action: &str, help: &str) -> Binding {
    parse_binding(mode, keys, action, help).expect("valid default binding")
}

/// The built-in defaults. `normal` = the tile/window layer + global keys.
/// The defaults with the window layer on `modifier` — `"alt"` or `"ctrl"`.
///
/// The mod key is a SETTING, so the bindings are generated with it rather than
/// written with one baked in. Spelled by substitution on the token, which is why
/// every window binding below uses the `mod-` placeholder: two lists, one per
/// modifier, would be two lists to keep in step, and the one nobody is using
/// would rot.
pub fn default_bindings_with(modifier: &str) -> Vec<Binding> {
    if modifier == "alt" {
        return default_bindings();
    }
    // Only the window layer carries the mod key. A CONTENT binding (`g t`) is
    // bare by the hybrid's rule and must stay bare.
    let mut moved: Vec<(Binding, bool)> = default_bindings()
        .into_iter()
        .map(|mut b| {
            let mut carried = false;
            for c in &mut b.seq {
                if c.alt {
                    c.alt = false;
                    c.ctrl = true;
                    carried = true;
                }
            }
            (b, carried)
        })
        .collect();

    // A rewritten chord can land on one that was ALREADY there. `alt-r`
    // (resize) became `ctrl-r`, which is the fixed find-a-pane alias — and
    // `resolve` takes the first match, so resize ended up with no key while the
    // which-key drawer advertised `C-r  resize mode` for a key that opened the
    // finder.
    //
    // The WINDOW binding wins and the fixed alias yields. The operator chose the
    // modifier, so the layer that carries it is the one they asked for; and the
    // alias is a convenience — `find` is still on the window layer's own key —
    // whereas a window command losing its chord leaves a whole mode unreachable.
    //
    // Held by `every_mod_key_yields_a_conflict_free_map`, which walks
    // `ModKey::ALL`: a future modifier that collides differently fails the build
    // rather than silently shadowing something.
    let carried: Vec<(String, Vec<Chord>)> = moved
        .iter()
        .filter(|(_, c)| *c)
        .map(|(b, _)| (b.mode.clone(), b.seq.clone()))
        .collect();
    moved.retain(|(b, was_carried)| {
        *was_carried || !carried.iter().any(|(m, s)| *m == b.mode && *s == b.seq)
    });
    moved.into_iter().map(|(b, _)| b).collect()
}

fn default_bindings() -> Vec<Binding> {
    vec![
        // THE MOD KEY IS ALT.
        //
        // i3 binds its window commands to `$mod+key`, one chord, and these are
        // the most-used motions in a tiling console — reaching a pane happens
        // far more often than anything that rearranges them. A `ctrl-w` leader
        // made every one of them two keystrokes for no benefit.
        //
        // Alt rather than Ctrl: the console's own text editing already owns the
        // Ctrl chords that matter (`ctrl-w` delete-word, `ctrl-u` kill-line,
        // `ctrl-n`/`ctrl-p` browse) in five different prompts, and rebinding
        // those would break the `:` line, the finder, the picker, rename and
        // both grid prompts. Alt is what i3 itself defaults to (`Mod1`), and a
        // TUI otherwise barely uses it.
        //
        // The cost, stated plainly: some terminal emulators consume some Alt
        // chords before the program sees them, and on macOS Option composes
        // characters. A binding that never arrives is indistinguishable from one
        // that was never loaded — `:events` reports the second, not the first.
        //
        // window focus / move
        b("normal", "alt-h", "focus-left", "focus ←"),
        b("normal", "alt-j", "focus-down", "focus ↓"),
        b("normal", "alt-k", "focus-up", "focus ↑"),
        b("normal", "alt-l", "focus-right", "focus →"),
        b("normal", "alt-H", "move-left", "move ←"),
        b("normal", "alt-J", "move-down", "move ↓"),
        b("normal", "alt-K", "move-up", "move ↑"),
        b("normal", "alt-L", "move-right", "move →"),
        // structure
        //
        // i3's keys, unshifted; the console's own additions, shifted.
        //
        // SPLIT — make a new container and put something in it. `v` is i3's
        // `split v`: the new pane goes BELOW, so the children stack vertically,
        // which is `Rows` here. `b` is i3's `split h` (side by side, `Cols`),
        // moved off `h` because that focuses left — the same collision i3 users
        // hit whenever they take h/j/k/l for focus.
        //
        // One difference from i3, and it is deliberate: `split` there is LAZY,
        // marking the container and doing nothing visible until the next window
        // opens into it. The console has no windows arriving from outside, and a
        // split with nothing to put in it leaves an empty container that
        // `normalize` removes — so these split AND place, through the picker.
        b("normal", "alt-v", "split-rows", "new rows container"),
        b("normal", "alt-b", "split-cols", "new cols container"),
        // SHIFTED: set the container's layout outright, adding nothing. i3 has
        // these as `layout splitv`/`splith` but binds neither by default — only
        // the `alt-e` toggle below — so they are the console's addition, on the
        // same letter as the split that shares their axis.
        b("normal", "alt-V", "layout-rows", "rows"),
        b("normal", "alt-B", "layout-cols", "cols"),
        b("normal", "alt-q", "close", "close"),
        b("normal", "alt-d", "add", "add widget"),
        b("normal", "alt-c", "config", "configure pane"),
        // A DATA GRID with no questions asked. `alt-d` opens the picker to
        // choose among kinds; this key already knows which kind it wants, and a
        // grid is the one an operator adds most. Modified, so it is a WINDOW
        // command by the hybrid's rule — adding a pane is arranging the console,
        // not acting inside a widget — which also leaves BARE `Enter` free for
        // the row-action menu.
        b("normal", "alt-enter", "add-grid", "add table"),
        b("normal", "alt-=", "equalize", "equalize"),
        b("normal", "alt-+", "resize-grow", "grow"),
        b("normal", "alt--", "resize-shrink", "shrink"),
        // i3 binds `$mod+e` to `layout toggle split`, so the same letter on
        // the window layer means the same thing here.
        b("normal", "alt-e", "layout-toggle-split", "split ⇄"),
        // i3: `$mod+Shift+space` floats a window, `$mod+space` moves focus
        // between the layers. Same idea on the window layer.
        // i3's `$mod+f`.
        b("normal", "alt-f", "fullscreen", "fullscreen ⇄"),
        // i3 puts floating toggle on `$mod+Shift+space`; space is the console's
        // drawer key, so the modified one is the float.
        b("normal", "alt-space", "float-toggle", "float ⇄ tile"),
        b("normal", "alt-F", "float-focus", "focus float"),
        // i3's `$mod+a` — focus the PARENT container, so the next command acts
        // on the column rather than the pane in it. `alt-A` steps back down.
        b(
            "normal",
            "alt-a",
            "focus-parent",
            "select the enclosing container",
        ),
        b("normal", "alt-A", "focus-child", "in one container"),
        // i3's `$mod+w` and `$mod+s`, exactly.
        b("normal", "alt-w", "layout-tabbed", "tabbed"),
        b("normal", "alt-s", "layout-stacked", "stacked"),
        // Rename, in place. `,` on each leader, the way `tmux` spells
        // rename-window: the prefix says WHAT is being renamed, so the same
        // finger movement means "name this pane" on the window layer (`alt-,`)
        // and "name this tab" under the `g` tab leader.
        b("normal", "alt-,", "rename widget", "rename pane"),
        // The fuzzy finder over what is open, on its own key rather than behind
        // a leader: it is how you GET to a pane, which is reached far more often
        // than any of the commands that rearrange them, and a two-key sequence
        // for the most-used motion is one key too many. That reasoning is why
        // the window layer took single Alt chords in the first place — see the
        // MOD KEY note at the top of this list.
        //
        // `ctrl-r` because it is the reverse-search reflex — the chord every
        // shell binds to "find me the thing I am thinking of", which is exactly
        // what this does. Resize mode is `alt-r`, a different key, and stays
        // where it is.
        b("normal", "ctrl-r", "find", "find a pane"),
        // tabs
        // WORKSPACES, i3-style: `$mod+N` goes straight to one. Digits are vim
        // COUNTS when bare, which is why these are modified — `resolve` only
        // treats a digit as a count when no modifier is held, so the two
        // meanings cannot collide.
        // i3's `workspace back_and_forth`. `Tab` for "the one you were on" is
        // the convention every window manager and every browser already trained
        // the hand for, and it is what i3 users bind it to — i3 itself ships the
        // command with no key.
        //
        // `workspace next`/`prev` stay commands with no binding, as in i3: the
        // numbers are how you move between workspaces, and three more rows in
        // the drawer for keys nobody presses is a worse trade than typing them.
        b("normal", "alt-tab", "workspace back", "last workspace"),
        b("normal", "alt-1", "workspace 1", "workspace 1"),
        b("normal", "alt-2", "workspace 2", "workspace 2"),
        b("normal", "alt-3", "workspace 3", "workspace 3"),
        b("normal", "alt-4", "workspace 4", "workspace 4"),
        b("normal", "alt-5", "workspace 5", "workspace 5"),
        b("normal", "alt-6", "workspace 6", "workspace 6"),
        b("normal", "alt-7", "workspace 7", "workspace 7"),
        b("normal", "alt-8", "workspace 8", "workspace 8"),
        b("normal", "alt-9", "workspace 9", "workspace 9"),
        // i3's `$mod+Shift+<n>` — "move container to workspace n". Spelled by
        // the SHIFTED GLYPH because that is what a terminal sends: with
        // Alt+Shift+1 the emulator writes `ESC !`, so there is no `1` left to
        // bind and no shift bit to test. US layout; an operator on another one
        // rebinds these the way they rebind anything else.
        b("normal", "alt-!", "move 1", "move pane to workspace 1"),
        b("normal", "alt-@", "move 2", "move pane to workspace 2"),
        b("normal", "alt-#", "move 3", "move pane to workspace 3"),
        b("normal", "alt-$", "move 4", "move pane to workspace 4"),
        b("normal", "alt-%", "move 5", "move pane to workspace 5"),
        b("normal", "alt-^", "move 6", "move pane to workspace 6"),
        b("normal", "alt-&", "move 7", "move pane to workspace 7"),
        b("normal", "alt-*", "move 8", "move pane to workspace 8"),
        b("normal", "alt-(", "move 9", "move pane to workspace 9"),
        // `alt-d` used to be the pane FINDER — `$mod+d` is where an i3 user
        // reaches for a launcher — and it is now `add widget`, which is the same
        // gesture aimed at a different noun: both answer "give me a thing".
        //
        // The finder moves to `alt-D`, the same letter shifted, and keeps
        // `ctrl-r` (the reverse-search reflex). It needs a WINDOW-layer key of
        // its own, not just the fixed alias: with `mod_key = "ctrl"` the alias
        // becomes `ctrl-r`, which `alt-r` (resize mode) also rewrites to and
        // wins — so a finder whose only chord was the alias would have no key at
        // all in that build. The conflict class test is what says so.
        b("normal", "alt-D", "find", "find a pane"),
        // And vim's own tab motions, because the root tabs ARE tabs to anyone
        // coming from the other half of the hybrid.
        b("normal", "g t", "tab-next", "next tab"),
        b("normal", "g T", "tab-prev", "prev tab"),
        b("normal", "g ,", "rename tab", "rename tab"),
        // help + quit
        b("normal", "alt-?", "help", "help"),
        b("normal", "f1", "help", "help"),
        // Quit (the layout still saves on exit). Also `:q` on the command line.
        b("normal", "alt-Q", "quit", "quit"),
        // enter the i3-style resize sub-mode; Enter/Esc leaves it.
        b("normal", "alt-r", "mode:resize", "resize mode"),
        // ─── LEVELS ────────────────────────────────────────────────────────
        //
        // Bare keys, spent at last. Everything above is `$mod`-prefixed because
        // until there was a console-owned LEVEL there was nowhere a bare key
        // could mean anything — the focused widget owned them all. A level
        // claims only the keys that mean something there and inherits the rest
        // from `normal`, so the globals above reach every level unchanged.
        //
        // PANE — the resting level. `hjkl` move the FOCUS, which is exactly
        // what `$mod-hjkl` does: the modified form stays because it is the only
        // one that survives being inside a widget, where bare `h` is the
        // widget's.
        b("pane", "h", "focus-left", "focus ←"),
        b("pane", "j", "focus-down", "focus ↓"),
        b("pane", "k", "focus-up", "focus ↑"),
        b("pane", "l", "focus-right", "focus →"),
        b("pane", "o", "level-out", "select the enclosing container"),
        b("pane", "i", "level-in", "into the widget"),
        // CONTAINER — a container is selected. `hjkl` move the SELECTION;
        // the layout verbs lose their `$mod` because here they are unambiguous.
        b("container", "h", "select-left", "select ←"),
        b("container", "j", "select-down", "select ↓"),
        b("container", "k", "select-up", "select ↑"),
        b("container", "l", "select-right", "select →"),
        // No `esc` binding: `Esc` is reserved and `Binding::parse` refuses it
        // (`EscInSequence`), so unselecting is handled beside the other Esc
        // rule in `handle_key_inner` rather than here.
        b("container", "o", "level-out", "out one container"),
        b("container", "i", "level-in", "in one container"),
        b("container", "v", "layout-rows", "rows"),
        b("container", "b", "layout-cols", "cols"),
        b("container", "w", "layout-tabbed", "tabbed"),
        b("container", "s", "layout-stacked", "stacked"),
        b("container", "e", "layout-toggle-split", "split ⇄"),
        b("container", "=", "equalize", "equalize"),
        b("container", "r", "mode:resize", "resize mode"),
        // WIDGET — inside a pane, reached with `i`. These are the table's, and
        // they are DATA for the same three reasons every other binding is: an
        // operator can rebind the keys they use most, the help page cannot
        // drift from the `match` that actually decides, and counts come free —
        // `3j` works because the trie parses a count, which a hand-written
        // `match` cannot do.
        //
        // They were a `match` in `tiling.rs` until the level existed to hang
        // them on. `notes.md` calls this "the one real piece of work", and the
        // reason is the third case: **a plugin widget cannot add a line to a
        // compiled `match`**, so as long as these lived in one they were the
        // console's keys and not the widget's.
        //
        // No registry and no conflict detection is needed. `$mod` never reaches
        // a widget, so it may claim every bare key there is and the operator can
        // still always leave — the modifier IS the reservation.
        b("widget", "j", "row-down", "row ↓"),
        b("widget", "k", "row-up", "row ↑"),
        b("widget", "down", "row-down", "row ↓"),
        b("widget", "up", "row-up", "row ↑"),
        // `g g`, not a bare `g`. A bare one is BOTH a complete binding here and
        // the prefix of `g t` inherited from `normal`, and a trie asked to be
        // two things at once has to prefer one — so the tab keys would stop
        // working inside a widget, or first-row would. vim spells it `gg` for
        // the same reason.
        b("widget", "g g", "row-first", "first row"),
        b("widget", "G", "row-last", "last row"),
        // A SCREENFUL AT A TIME. `Ctrl-d`/`Ctrl-u` are the vim spelling and
        // `PageDown`/`PageUp` the one every other program uses — the grid has
        // answered to both since it was written, and the console bound neither,
        // so inside a widget the page keys did nothing at all.
        b("widget", "ctrl-d", "row-page-down", "page ↓"),
        b("widget", "ctrl-u", "row-page-up", "page ↑"),
        b("widget", "pagedown", "row-page-down", "page ↓"),
        b("widget", "pageup", "row-page-up", "page ↑"),
        b("widget", "enter", "row-actions", "actions on this row"),
        b("widget", "h", "col-left", "column ←"),
        b("widget", "l", "col-right", "column →"),
        b("widget", "left", "col-left", "column ←"),
        b("widget", "right", "col-right", "column →"),
        // DOUBLED, as vim spells them: `d` alone is an operator waiting for a
        // motion, and taking a bare `d` as "delete this" would make a
        // half-typed `dw` destructive. The trie resolves the sequence, so the
        // half-finished state is its `Pending` rather than a field somebody has
        // to remember to clear.
        b("widget", "d d", "col-delete", "delete column"),
        b("widget", "y y", "col-yank", "yank column"),
        b("widget", "p", "col-paste-after", "paste column after"),
        b("widget", "P", "col-paste-before", "paste column before"),
        b("widget", "u", "col-undo", "undo"),
        // VISUAL — a range of rows, anchored where it started. The grid has had
        // this since before the console drove it; it was reachable only through
        // `Grid::handle_key`, which the console deliberately does not call, so
        // it was unreachable in practice.
        b("widget", "v", "visual", "visual select"),
        b("resize", "h", "shrink-width", "width −"),
        b("resize", "l", "grow-width", "width +"),
        b("resize", "j", "grow-height", "height +"),
        b("resize", "k", "shrink-height", "height −"),
        b("resize", "enter", "mode:normal", "done"),
        b("resize", "f1", "help", "help"),
    ]
}

/// Collapse a numbered FAMILY into one entry: `A-1…9 → workspace`.
///
/// Nine "workspace N" rows plus nine "move pane to workspace N" rows are
/// eighteen of the root drawer's ~37 entries — they pushed the rest off the
/// bottom, and a drawer that is two thirds numbers teaches nothing the number
/// did not already say. Folded, the family reads as one idea with a range.
///
/// A family is entries whose help ends in a number and is otherwise identical,
/// in the order they were sorted. The fold keeps the first and last key so the
/// range is real rather than implied.
fn fold_families(entries: Vec<WhichKey>) -> Vec<WhichKey> {
    fn stem(label: &str) -> Option<&str> {
        let trimmed = label.trim_end_matches(|c: char| c.is_ascii_digit());
        (trimmed.len() < label.len()).then(|| trimmed.trim_end())
    }
    let mut by_stem: Vec<(String, Vec<WhichKey>)> = Vec::new();
    let mut out: Vec<WhichKey> = Vec::new();
    for e in entries {
        match stem(&e.label).filter(|_| e.group == 0) {
            Some(st) => {
                let st = st.to_string();
                match by_stem.iter_mut().find(|(s, _)| *s == st) {
                    Some((_, group)) => group.push(e),
                    None => by_stem.push((st, vec![e])),
                }
            }
            None => out.push(e),
        }
    }
    for (st, mut group) in by_stem {
        // Two is not a family — spelling it as a range would hide a key rather
        // than summarise several.
        if group.len() < 3 {
            out.append(&mut group);
            continue;
        }
        group.sort_by(|a, b| a.label.cmp(&b.label));
        let first = group.first().expect("non-empty").key.clone();
        let last = group.last().expect("non-empty").key.clone();
        out.push(WhichKey {
            key: format!("{first}…{last}"),
            label: st,
            group: 0,
        });
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

#[cfg(test)]
mod tests {
    /// **A `shift-` binding on a named key is honoured or refused, never
    /// silently turned into a different key.**
    ///
    /// `shift` was dropped for every key, on the grounds that it rides in the
    /// char case — true for `a`/`A`, false for `Tab`. So `keys = "shift-tab"`
    /// parsed clean, reported no problem, and bound plain `Tab`: the operator's
    /// Shift-Tab still did nothing, and their `Tab` quietly started doing the
    /// new action, because `overlay` replaces by `(mode, seq)`. A typo like
    /// `ctl-w` is reported; this was green all the way through, which is worse.
    #[test]
    fn a_shift_binding_on_a_named_key_is_never_silently_another_key() {
        use super::*;

        // Terminals send Shift-Tab as its own code, so this one is spellable.
        let shift_tab = Chord::parse("shift-tab").expect("shift-tab is a key");
        assert_eq!(
            shift_tab.code,
            KeyCode::BackTab,
            "shift-tab bound plain Tab, stealing whatever Tab did"
        );
        assert_ne!(shift_tab.code, Chord::parse("tab").expect("tab").code);

        // Shift on a char is still the char's case, as before.
        assert_eq!(
            Chord::parse("shift-a").expect("shift-a").code,
            KeyCode::Char('a')
        );

        // And a shift that cannot be represented is REFUSED, so `load_entries`
        // reports it instead of binding the unshifted key.
        assert!(
            Chord::parse("shift-left").is_none(),
            "an unrepresentable shift must be reported, not silently dropped"
        );
    }

    /// **`:keys` says what the resolver will actually do.**
    ///
    /// The preview's exact-match half asked `for_mode`; its PREFIX half asked
    /// `all()`, over every binding in every mode. So a multi-chord sequence
    /// bound in one mode made its first key report `(prefix — waiting)` in
    /// every other mode, while `resolve` found nothing there, reset the pending
    /// sequence and passed the key through to the widget. The diagnostic whose
    /// only job is to answer "is this key bound here" answered the opposite.
    ///
    /// Asserted against `resolve` itself rather than against an expected
    /// string: the property is that the two AGREE, and a test naming the answer
    /// would have to be edited into agreement with whichever one changed.
    #[test]
    fn the_key_preview_agrees_with_the_resolver_about_what_is_pending() {
        use super::*;

        let mut km = Keymap::default();
        // A two-chord sequence that exists in `resize` and nowhere else.
        km.overlay(vec![
            parse_binding("resize", "z x", "close", "close it").expect("valid")
        ]);

        let z = Chord {
            code: KeyCode::Char('z'),
            ctrl: false,
            alt: false,
        };
        for mode in ["normal", "pane", "resize"] {
            let preview_pending = km
                .resolve_preview(mode, &Pending::default(), z)
                .is_some_and(|s| s.contains("prefix"));
            let mut pending = Pending::default();
            let really_pending = matches!(km.resolve(mode, &mut pending, z), Resolve::Pending);
            assert_eq!(
                preview_pending, really_pending,
                "{mode}: `:keys` and the resolver disagree about whether z is waiting"
            );
        }
    }

    /// **Every reader of the mode rule goes through one helper.**
    ///
    /// A source guard, because Rust cannot express this: `Binding::mode` is a
    /// field of a type in the same module, so any function here can compare it
    /// directly and nothing complains.
    ///
    /// The rule has been got wrong twice, both times the same way — taught to
    /// some readers and not the others. First `resolve` learned that a level
    /// inherits `normal` while `resolve_preview` and the help listings did not,
    /// so a global chord read as unbound in the key echo. Then the which-key
    /// drawer was still comparing modes directly, so a sequence mid-build in
    /// `resize` drew an empty drawer.
    ///
    /// So the comparison is allowed in exactly one place. A seventh reader that
    /// hand-rolls it fails here rather than shipping a listing that quietly
    /// omits half its rows.
    #[test]
    fn bindings_resolve_modes_through_one_helper() {
        let src = include_str!("trie.rs");
        let prod = src
            .split_once("\n#[cfg(test)]\nmod tests {")
            .map_or(src, |(before, _)| before);
        let offenders: Vec<(usize, &str)> = prod
            .lines()
            .enumerate()
            .filter(|(_, l)| {
                let l = l.trim();
                !l.starts_with("//") && (l.contains(".mode == mode") || l.contains(".mode != mode"))
            })
            .map(|(i, l)| (i + 1, l.trim()))
            .collect();
        // TWO: `in_mode` itself, and the `shadowed` check it calls to decide
        // whether a level binding overrides the inherited `normal` one. Those
        // two ARE the rule; everything else consumes it.
        assert_eq!(
            offenders.len(),
            2,
            "the mode comparison belongs to `in_mode` and `shadowed` alone — \
             every other reader goes through `for_mode`. Found: {offenders:#?}"
        );
    }

    /// **The window layer is i3's, key for key.**
    ///
    /// Not a resemblance — the actual bindings, so an operator with i3 fingers
    /// is not learning a second dialect. Held as a test because a keymap drifts
    /// one convenient exception at a time, and the exceptions are invisible
    /// until someone with the muscle memory sits down.
    ///
    /// The three places it CANNOT match, and why:
    ///
    /// * `split h` is on `b`, not `h`. `h` focuses left. This is the same
    ///   collision every i3 user hits the moment they take h/j/k/l for focus,
    ///   and `b` is the usual answer.
    /// * `kill` stays on `alt-q`, not `alt-Q`: that is `quit`, and the console
    ///   exiting is worse than a pane closing.
    /// * FLOATING is on `A-space`, where i3 has `$mod+Shift+space`. Bare space
    ///   is the console's which-key drawer, which predates this and is pressed
    ///   far more often, so the float takes the modified one.
    #[test]
    fn the_window_layer_matches_i3() {
        let by_chord = |chord: &str| -> Option<String> {
            default_bindings()
                .into_iter()
                .find(|b| b.mode == "normal" && seq_str(&b.seq) == chord)
                .map(|b| b.action)
        };
        // (chord, action, what i3 calls it)
        for (chord, action, i3) in [
            ("A-a", "focus-parent", "$mod+a focus parent"),
            ("A-e", "layout-toggle-split", "$mod+e layout toggle split"),
            ("A-s", "layout-stacked", "$mod+s layout stacking"),
            ("A-w", "layout-tabbed", "$mod+w layout tabbed"),
            (
                "A-v",
                "split-rows",
                "$mod+v split v — the new pane goes below",
            ),
            (
                "A-b",
                "split-cols",
                "$mod+h split h, moved off the focus key",
            ),
            ("A-f", "fullscreen", "$mod+f fullscreen toggle"),
        ] {
            assert_eq!(
                by_chord(chord).as_deref(),
                Some(action),
                "{chord} should be `{action}` — i3's {i3}"
            );
        }

        // And the console's own additions are SHIFTED, so nothing unshifted
        // means something other than what i3 means by it.
        for (chord, action) in [("A-V", "layout-rows"), ("A-B", "layout-cols")] {
            assert_eq!(by_chord(chord).as_deref(), Some(action), "{chord}");
        }
    }

    /// The spelling of a chord, for the test above.
    fn seq_str(seq: &[Chord]) -> String {
        seq.iter().map(Chord::display).collect::<Vec<_>>().join(" ")
    }
    /// A long digit run must saturate, not overflow. Ten `9`s panicked the TUI
    /// in debug builds and wrapped to a small count in release.
    #[test]
    fn a_huge_repeat_count_saturates_instead_of_overflowing() {
        let km = Keymap::default();
        let mut pending = Pending::default();
        for _ in 0..12 {
            let nine = Chord {
                code: KeyCode::Char('9'),
                ctrl: false,
                alt: false,
            };
            let _ = km.resolve("normal", &mut pending, nine);
        }
        assert_eq!(pending.count, Some(u32::MAX), "saturated, no panic or wrap");
    }

    use super::*;

    fn ev(code: KeyCode, ctrl: bool) -> Chord {
        Chord {
            code,
            ctrl,
            alt: false,
        }
    }
    fn ch(c: char) -> Chord {
        ev(KeyCode::Char(c), false)
    }

    #[test]
    fn parses_tokens_and_forbids_esc() {
        assert_eq!(Chord::parse("ctrl-w"), Some(ev(KeyCode::Char('w'), true)));
        assert_eq!(Chord::parse("H"), Some(ch('H')));
        assert_eq!(Chord::parse("+"), Some(ch('+')));
        assert_eq!(Chord::parse("f5"), Some(ev(KeyCode::F(5), false)));
        assert!(parse_binding("normal", "ctrl-w h", "focus-left", "").is_ok());
        assert_eq!(
            parse_binding("normal", "g esc", "x", ""),
            Err(BindError::EscInSequence)
        );
    }

    #[test]
    fn resolves_a_multi_chord_sequence() {
        // Built here rather than taken from the defaults: this is a test of the
        // TRIE, and pinning it to whichever keys happen to be bound today made
        // it fail when the window leader moved to a single Alt chord.
        let mut km = Keymap::default();
        km.overlay(vec![b("normal", "ctrl-w h", "focus-left", "focus ←")]);
        let mut p = Pending::default();
        assert_eq!(
            km.resolve("normal", &mut p, ev(KeyCode::Char('w'), true)),
            Resolve::Pending,
            "a prefix waits for the rest"
        );
        assert!(p.is_active());
        assert_eq!(
            km.resolve("normal", &mut p, ch('h')),
            Resolve::Action {
                name: "focus-left".into(),
                count: None
            }
        );
        assert!(!p.is_active(), "reset after firing");
    }

    /// The window layer follows the configured mod key, and the CONTENT layer
    /// does not move with it — bare stays bare, which is the hybrid's rule.
    #[test]
    fn the_mod_key_moves_the_window_layer_and_leaves_content_alone() {
        let alt = Keymap::with_mod_key("alt");
        let ctrl = Keymap::with_mod_key("ctrl");

        let focus = |km: &Keymap| {
            km.all()
                .iter()
                .find(|b| b.action == "focus-left")
                .map(|b| *b.seq.first().expect("a chord"))
                .expect("focus-left is bound")
        };
        assert!(focus(&alt).alt && !focus(&alt).ctrl, "{:?}", focus(&alt));
        assert!(focus(&ctrl).ctrl && !focus(&ctrl).alt, "{:?}", focus(&ctrl));
        assert_eq!(
            focus(&alt).code,
            focus(&ctrl).code,
            "the LETTER is the same"
        );

        // `g t` is vi's, and stays bare under either mod key: a content binding
        // that acquired a modifier would have moved layers.
        for km in [&alt, &ctrl] {
            let g = km
                .all()
                .iter()
                .find(|b| b.action == "tab-next")
                .map(|b| *b.seq.first().expect("a chord"))
                .expect("bound");
            assert!(!g.alt && !g.ctrl, "content stays bare: {g:?}");
        }

        // Under `ctrl`, the window layer really does answer the chord.
        let mut p = Pending::default();
        assert_eq!(
            ctrl.resolve(
                "normal",
                &mut p,
                Chord {
                    code: KeyCode::Char('h'),
                    ctrl: true,
                    alt: false
                }
            ),
            Resolve::Action {
                name: "focus-left".into(),
                count: None
            }
        );
    }

    /// The hybrid's rule, asserted: modified means WINDOW, bare means CONTENT.
    ///
    /// Every collision this console has had was that boundary leaking — the
    /// config rail reading `alt-h` as its HELP mnemonic, a grid reading a bare
    /// `e` as edit mode. A default that broke the rule would put the two layers
    /// back in each other's way.
    #[test]
    fn the_window_layer_is_modified_and_never_takes_a_bare_letter() {
        let km = Keymap::default();
        for b in km.all().iter().filter(|b| b.mode == "normal") {
            let first = b.seq.first().expect("a binding has a chord");
            let bare_letter = matches!(first.code, KeyCode::Char(c) if c.is_ascii_alphanumeric())
                && !first.ctrl
                && !first.alt;
            if bare_letter {
                // The only bare-letter roots are vi's own: `g` for tab motions.
                // Anything else here is a window command that would fire out of
                // whatever the operator is typing.
                assert_eq!(
                    first.code,
                    KeyCode::Char('g'),
                    "{:?} starts on a bare letter — the window layer must be \
                     modified, or it fires out of a text buffer",
                    b.seq.iter().map(Chord::display).collect::<Vec<_>>()
                );
            }
        }
    }

    /// i3 workspaces: `$mod+N` goes straight to one, and a bare digit stays a
    /// vim COUNT. The two meanings must not collide.
    #[test]
    fn modified_digits_are_workspaces_and_bare_digits_are_counts() {
        let km = Keymap::default();
        let mut p = Pending::default();

        // Modified: a workspace jump, fired at once.
        assert_eq!(
            km.resolve(
                "normal",
                &mut p,
                Chord {
                    code: KeyCode::Char('3'),
                    ctrl: false,
                    alt: true
                }
            ),
            Resolve::Action {
                name: "workspace 3".into(),
                count: None
            }
        );

        // Bare: a count, which then prefixes the next action.
        let mut p = Pending::default();
        assert_eq!(km.resolve("normal", &mut p, ch('3')), Resolve::Pending);
        assert_eq!(p.count, Some(3), "a bare digit still counts");
    }

    /// The window commands are ONE chord now. A leader that had to be typed
    /// first made the most-used motions in a tiling console two keystrokes.
    #[test]
    fn the_window_commands_fire_on_a_single_alt_chord() {
        let km = Keymap::default();
        let mut p = Pending::default();
        assert_eq!(
            km.resolve(
                "normal",
                &mut p,
                Chord {
                    code: KeyCode::Char('h'),
                    ctrl: false,
                    alt: true
                }
            ),
            Resolve::Action {
                name: "focus-left".into(),
                count: None
            },
            "alt-h focuses left immediately"
        );
        assert!(!p.is_active(), "nothing is left pending");
        // And the modified minus is spellable, which it was not: `alt--` split
        // to an empty key and was refused, and the defaults build through
        // `expect`, so it would have panicked the console on startup.
        assert_eq!(
            Chord::parse("alt--"),
            Some(Chord {
                code: KeyCode::Char('-'),
                ctrl: false,
                alt: true
            })
        );
        assert_eq!(
            Chord::parse("ctrl--"),
            Some(Chord {
                code: KeyCode::Char('-'),
                ctrl: true,
                alt: false
            })
        );
        assert_eq!(
            Chord::parse("-"),
            Some(Chord {
                code: KeyCode::Char('-'),
                ctrl: false,
                alt: false
            })
        );
    }

    #[test]
    fn counts_prefix_a_sequence() {
        let mut km = Keymap::default();
        km.overlay(vec![b("normal", "j", "down", "down")]);
        let mut p = Pending::default();
        assert_eq!(km.resolve("normal", &mut p, ch('5')), Resolve::Pending);
        assert_eq!(km.resolve("normal", &mut p, ch('2')), Resolve::Pending);
        assert_eq!(
            km.resolve("normal", &mut p, ch('j')),
            Resolve::Action {
                name: "down".into(),
                count: Some(52)
            }
        );
    }

    #[test]
    fn unknown_key_resets() {
        let km = Keymap::default();
        let mut p = Pending::default();
        km.resolve("normal", &mut p, ev(KeyCode::Char('w'), true));
        assert_eq!(km.resolve("normal", &mut p, ch('z')), Resolve::None);
        assert!(!p.is_active());
    }

    #[test]
    fn user_overlay_wins_and_adds() {
        let mut km = Keymap::default();
        km.overlay(vec![
            b("normal", "ctrl-w q", "my-close", "close"), // override
            b("normal", "g d", "detail", "detail"),       // add
        ]);
        let mut p = Pending::default();
        km.resolve("normal", &mut p, ev(KeyCode::Char('w'), true));
        assert_eq!(
            km.resolve("normal", &mut p, ch('q')),
            Resolve::Action {
                name: "my-close".into(),
                count: None
            }
        );
        let mut p = Pending::default();
        km.resolve("normal", &mut p, ch('g'));
        assert_eq!(
            km.resolve("normal", &mut p, ch('d')),
            Resolve::Action {
                name: "detail".into(),
                count: None
            }
        );
    }

    #[test]
    fn which_key_lists_completions() {
        // `g` is the remaining multi-chord prefix: the window commands are one
        // Alt chord now, so there is nothing to complete after them.
        let km = Keymap::default();
        let mut p = Pending::default();
        km.resolve("normal", &mut p, ch('g'));
        let wk = km.which_key_entries("normal", &p);
        assert!(wk.iter().any(|e| e.key == "t"), "{wk:?}");
        assert!(wk.iter().any(|e| e.key == "T"), "{wk:?}");
        // One chord in, everything left is a leaf.
        assert!(wk.iter().all(|e| e.group == 0), "{wk:?}");
    }

    /// What the drawer opens onto: every first key, with the prefixes marked as
    /// groups and counted. `C-w` alone carries most of the window layer.
    #[test]
    fn the_root_listing_marks_prefixes_as_groups() {
        let km = Keymap::default();
        let root = km.which_key_entries("normal", &Pending::default());
        // `g` is the remaining prefix — the window commands fire on one Alt
        // chord and so are leaves at the root.
        let g = root
            .iter()
            .find(|e| e.key == "g")
            .expect("the tab prefix is offered at the root");
        assert!(g.group > 1, "it counts what is under it: {g:?}");
        assert_eq!(g.display(), format!("+{} keys", g.group));

        // And a single-chord window command IS a leaf, showing its own help
        // rather than a count — that is the whole point of dropping the leader.
        let focus = root
            .iter()
            .find(|e| e.key == "A-h")
            .expect("alt-h is offered at the root");
        assert_eq!(focus.group, 0, "{focus:?}");
        assert_eq!(focus.display(), "focus ←");

        let f1 = root.iter().find(|e| e.key == "F1").expect("help is a leaf");
        assert_eq!(f1.group, 0);
        assert_eq!(f1.display(), "help", "a leaf shows its own help");

        // Every root key appears once, however many bindings hang off it.
        let mut keys: Vec<&str> = root.iter().map(|e| e.key.as_str()).collect();
        let before = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), before, "no key listed twice: {root:?}");
    }

    /// The trie's soundness invariant: no default binding sequence is a strict
    /// prefix of another in the same mode (else the shorter could never fire /
    /// vim's timeoutlen ambiguity). This is what lets exact matches fire
    /// immediately without a timer.
    /// A keybinding the console could not read is one the operator will press
    /// and watch do nothing. It used to be discarded in total silence — no
    /// status line, and an `eprintln!` would have landed under the alternate
    /// screen anyway — so the only symptom was a binding that seemed never to
    /// have worked.
    #[test]
    fn unreadable_bindings_are_reported_rather_than_dropped_in_silence() {
        // A file that is not JSON at all: nothing loads, and it says why once
        // rather than behaving as though the file were empty.
        let (b, problems) = load_bindings_reporting("{ not json");
        assert!(b.is_empty());
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("unreadable"), "{problems:?}");

        // A good file with bad ENTRIES: the good ones load, and each bad one is
        // named with its keys, so the operator can find the line.
        let (b, problems) = load_bindings_reporting(
            r#"[{"mode":"normal","keys":"ctrl-w x","action":"close"},
                {"mode":"normal","keys":"ctl-w q","action":"quit"},
                {"mode":"normal","keys":"esc","action":"quit"}]"#,
        );
        assert_eq!(b.len(), 1, "the readable one still binds");
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(
            problems
                .iter()
                .any(|p| p.contains("ctl-w q") && p.contains("not a key sequence")),
            "the typo is named with its reason: {problems:?}"
        );
        assert!(
            problems.iter().any(|p| p.contains("esc cannot appear")),
            "{problems:?}"
        );

        // A clean file reports nothing — health noise is as bad as silence.
        let (b, problems) =
            load_bindings_reporting(r#"[{"mode":"normal","keys":"g h","action":"help"}]"#);
        assert_eq!(b.len(), 1);
        assert!(problems.is_empty());
    }

    #[test]
    fn load_bindings_parses_valid_and_skips_bad() {
        let json = r#"[
            {"mode":"normal","keys":"g d","action":"detail"},
            {"mode":"records","keys":"bad key !!","action":"x"},
            {"mode":"normal","keys":"g esc","action":"y"}
        ]"#;
        let bindings = load_bindings(json);
        assert_eq!(bindings.len(), 1, "only the valid entry survives");
        assert_eq!(bindings[0].action, "detail");
        assert!(load_bindings("not json").is_empty());
    }

    #[test]
    fn no_default_binding_is_a_prefix_of_another() {
        let km = Keymap::default();
        for a in km.all() {
            for c in km.all() {
                if a.mode == c.mode
                    && a.seq.len() < c.seq.len()
                    && c.seq[..a.seq.len()] == a.seq[..]
                {
                    panic!("'{}' is a prefix of '{}'", a.action, c.action);
                }
            }
        }
    }

    /// Under `ctrl`, the WINDOW command keeps the chord and the fixed alias
    /// yields — and both actions are still reachable somewhere.
    #[test]
    fn a_window_command_wins_a_chord_from_a_fixed_alias() {
        let ctrl = default_bindings_with("ctrl");
        // The WINDOW LAYER only — `normal`, where the `$mod` chords live. The
        // level modes bind some of the same actions to bare keys (`r` reaches
        // resize from CONTAINER), and those are not what this test is about:
        // it asserts which CHORD the window layer gives an action when the mod
        // key moves, not how many ways there are to reach it.
        let on = |action: &str| -> Vec<String> {
            ctrl.iter()
                .filter(|b| b.action == action && b.mode == "normal")
                .map(|b| {
                    b.seq
                        .iter()
                        .map(Chord::display)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect()
        };
        // `alt-r` → `ctrl-r`, which the find alias had. Resize keeps it.
        assert_eq!(
            on("mode:resize"),
            vec!["C-r".to_string()],
            "resize has its key"
        );
        // And `find` is still reachable — on the window layer's own key, which is
        // why the alias is the one that can afford to yield.
        let find = on("find");
        assert!(!find.is_empty(), "find is still bound: {find:?}");
        assert!(
            !find.contains(&"C-r".to_string()),
            "and not on the chord it lost: {find:?}"
        );

        // The `alt` map is untouched: both keep what they always had.
        let alt = default_bindings_with("alt");
        let alt_on = |action: &str| -> Vec<String> {
            alt.iter()
                .filter(|b| b.action == action && b.mode == "normal")
                .map(|b| {
                    b.seq
                        .iter()
                        .map(Chord::display)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect()
        };
        assert_eq!(alt_on("mode:resize"), vec!["A-r".to_string()]);
        assert!(
            alt_on("find").contains(&"C-r".to_string()),
            "the alias survives"
        );
    }

    /// EVERY supported mod key yields a map with no two bindings on one chord.
    ///
    /// The class test for the whole mod-key setting. `default_bindings_with`
    /// rewrites every `alt` chord to the chosen modifier, and a rewritten chord
    /// can land on one that was already there — `alt-r` (resize) became `ctrl-r`,
    /// which was already the fixed find-a-pane alias. `resolve` takes the first
    /// match, so resize had NO key at all, and `which_key_entries` overwrote the
    /// label, so the drawer advertised `C-r  resize mode` for a key that opened
    /// the finder.
    ///
    /// `no_default_binding_is_a_prefix_of_another` could not catch it: it only
    /// inspects the `alt` map, and an exact duplicate is not a STRICT prefix, so
    /// it would have passed even on the ctrl one.
    #[test]
    fn every_mod_key_yields_a_conflict_free_map() {
        for modifier in super::super::super::settings::ModKey::ALL {
            let token = modifier.token();
            let bindings = default_bindings_with(token);
            for (i, a) in bindings.iter().enumerate() {
                for b in &bindings[i + 1..] {
                    assert!(
                        a.mode != b.mode || a.seq != b.seq,
                        "mod_key = {token:?}: '{}' and '{}' are both on the same chord, \
                         so one of them has no key and the drawer lies about it",
                        a.action,
                        b.action
                    );
                }
                // And no binding is a strict prefix of another, in every map —
                // the existing test only checked `alt`.
                for b in &bindings {
                    if a.mode == b.mode
                        && a.seq.len() < b.seq.len()
                        && b.seq[..a.seq.len()] == a.seq[..]
                    {
                        panic!(
                            "mod_key = {token:?}: '{}' is a prefix of '{}'",
                            a.action, b.action
                        );
                    }
                }
            }
        }
    }
}
