//! The keymap as a sequence trie — vim-nested key resolution (tiling.md §4).
//!
//! Bindings are key SEQUENCES, not single keys. Keys are fed one at a time
//! into a [`Pending`] state; each returns [`Resolve::Pending`] (a prefix of
//! some binding — keep waiting, show which-key), [`Resolve::Action`] (a
//! sequence completed, with any leading vim count), or [`Resolve::None`] (no
//! binding — reset). `Ctrl-w` is just one branch; `dd`/`gt` are ordinary
//! sequences; leading digits are counts. Bindings are data: defaults here,
//! overlaid by the local keybinding file (precedence: user > defaults; the
//! script layer arrives in stage 4). The insert/normal boundary is the app's
//! call — in insert state it does not consult the trie at all.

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
        let parts: Vec<&str> = tok.split('-').collect();
        // A lone "-" token is the minus key; otherwise the last part is the key.
        let (mods, key) = if tok == "-" {
            (&[][..], "-")
        } else {
            let (last, rest) = parts.split_last()?;
            (rest, *last)
        };
        for m in mods {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "c" => ctrl = true,
                "alt" | "a" | "meta" | "m" => alt = true,
                "shift" | "s" => {} // shift rides in the char case
                _ => return None,
            }
        }
        let code = parse_code(key)?;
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
        "enter" | "cr" | "return" => KeyCode::Enter,
        "space" => KeyCode::Char(' '),
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "bs" | "backspace" => KeyCode::Backspace,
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
        KeyCode::Enter => "Enter".into(),
        KeyCode::Up => "↑".into(),
        KeyCode::Down => "↓".into(),
        KeyCode::Left => "←".into(),
        KeyCode::Right => "→".into(),
        KeyCode::Backspace => "BS".into(),
        KeyCode::F(n) => format!("F{n}"),
        KeyCode::Char(' ') => "Space".into(),
        KeyCode::Char(c) => c.to_string(),
        other => format!("{other:?}"),
    }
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

/// One entry of the local `keybindings.json` (tiling.md §9a): the operator's
/// bindings, which win over the defaults.
#[derive(serde::Deserialize)]
struct BindingEntry {
    mode: String,
    keys: String,
    action: String,
    #[serde(default)]
    help: String,
}

/// Parse the local keybindings file (a JSON array of `{mode, keys, action}`).
/// Invalid entries (bad keys, Esc-in-sequence) are skipped, not fatal; a
/// malformed file yields no overrides.
pub fn load_bindings(text: &str) -> Vec<Binding> {
    let entries: Vec<BindingEntry> = serde_json::from_str(text).unwrap_or_default();
    entries
        .into_iter()
        .filter_map(|e| parse_binding(&e.mode, &e.keys, &e.action, &e.help).ok())
        .collect()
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

impl Default for Keymap {
    fn default() -> Self {
        Keymap {
            bindings: default_bindings(),
        }
    }
}

impl Keymap {
    /// Overlay user bindings: a user entry with the same (mode, seq) replaces a
    /// default; otherwise it is added. User always wins (tiling.md §9a).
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

        if let Some(b) = self
            .bindings
            .iter()
            .find(|b| b.mode == mode && b.seq == *seq)
        {
            let out = Resolve::Action {
                name: b.action.clone(),
                count: pending.count,
            };
            pending.reset();
            return out;
        }

        let is_prefix = self
            .bindings
            .iter()
            .any(|b| b.mode == mode && b.seq.len() > seq.len() && b.seq[..seq.len()] == seq[..]);
        if is_prefix {
            return Resolve::Pending;
        }

        pending.reset();
        Resolve::None
    }

    /// which-key: bindings in `mode` that extend the current `pending` prefix —
    /// the next chord to press and what it does. Empty prefix lists first keys.
    pub fn which_key(&self, mode: &str, pending: &Pending) -> Vec<(String, String)> {
        let pre = &pending.chords;
        let mut out: Vec<(String, String)> = Vec::new();
        for b in &self.bindings {
            if b.mode != mode || b.seq.len() <= pre.len() || b.seq[..pre.len()] != pre[..] {
                continue;
            }
            let next = b.seq[pre.len()].display();
            let label = if b.seq.len() == pre.len() + 1 {
                b.help.clone()
            } else {
                format!("{}…", b.help)
            };
            if !out.iter().any(|(k, _)| *k == next) {
                out.push((next, label));
            }
        }
        out.sort();
        out
    }

    /// Every binding active in `mode`, as `(keys, help)` pairs, for the help
    /// overlay. Sorted by key sequence so the list is stable frame to frame.
    pub fn help(&self, mode: &str) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .bindings
            .iter()
            .filter(|b| b.mode == mode)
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

    #[cfg(test)]
    fn all(&self) -> &[Binding] {
        &self.bindings
    }
}

fn b(mode: &str, keys: &str, action: &str, help: &str) -> Binding {
    parse_binding(mode, keys, action, help).expect("valid default binding")
}

/// The built-in defaults. `normal` = the tile/window layer + global keys.
fn default_bindings() -> Vec<Binding> {
    vec![
        // window focus / move
        b("normal", "ctrl-w h", "focus-left", "focus ←"),
        b("normal", "ctrl-w j", "focus-down", "focus ↓"),
        b("normal", "ctrl-w k", "focus-up", "focus ↑"),
        b("normal", "ctrl-w l", "focus-right", "focus →"),
        b("normal", "ctrl-w H", "move-left", "move ←"),
        b("normal", "ctrl-w J", "move-down", "move ↓"),
        b("normal", "ctrl-w K", "move-up", "move ↑"),
        b("normal", "ctrl-w L", "move-right", "move →"),
        // structure
        b("normal", "ctrl-w s", "split-rows", "split rows"),
        b("normal", "ctrl-w v", "split-cols", "split cols"),
        b("normal", "ctrl-w q", "close", "close"),
        b("normal", "ctrl-w n", "add", "add widget"),
        b("normal", "ctrl-w =", "equalize", "equalize"),
        b("normal", "ctrl-w +", "resize-grow", "grow"),
        b("normal", "ctrl-w -", "resize-shrink", "shrink"),
        b("normal", "ctrl-w b", "layout-tabbed", "tabbed"),
        b("normal", "ctrl-w B", "layout-stacked", "stacked"),
        // tabs
        b("normal", "g t", "tab-next", "next tab"),
        b("normal", "g T", "tab-prev", "prev tab"),
        // help + quit
        b("normal", "ctrl-w ?", "help", "help"),
        b("normal", "f1", "help", "help"),
        // Quit (the layout still saves on exit). Also `:q` on the command line.
        b("normal", "ctrl-w Q", "quit", "quit"),
        // enter the i3-style resize sub-mode; Enter/Esc leaves it.
        b("normal", "ctrl-w r", "mode:resize", "resize mode"),
        b("resize", "h", "shrink-width", "width −"),
        b("resize", "l", "grow-width", "width +"),
        b("resize", "j", "grow-height", "height +"),
        b("resize", "k", "shrink-height", "height −"),
        b("resize", "enter", "mode:normal", "done"),
        b("resize", "f1", "help", "help"),
    ]
}

#[cfg(test)]
mod tests {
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
    fn resolves_a_ctrl_w_sequence() {
        let km = Keymap::default();
        let mut p = Pending::default();
        assert_eq!(
            km.resolve("normal", &mut p, ev(KeyCode::Char('w'), true)),
            Resolve::Pending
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
        let km = Keymap::default();
        let mut p = Pending::default();
        km.resolve("normal", &mut p, ev(KeyCode::Char('w'), true));
        let wk = km.which_key("normal", &p);
        assert!(wk.iter().any(|(k, _)| k == "h"), "{wk:?}");
        assert!(wk.iter().any(|(k, _)| k == "q"), "{wk:?}");
    }

    /// The trie's soundness invariant: no default binding sequence is a strict
    /// prefix of another in the same mode (else the shorter could never fire /
    /// vim's timeoutlen ambiguity). This is what lets exact matches fire
    /// immediately without a timer.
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
}
