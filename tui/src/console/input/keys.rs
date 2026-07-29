//! **What a widget PUBLISHES about its own keys, in a form a test can press.**
//!
//! A key surface — a grid, the pane config editor — has two halves that must
//! agree: the list an operator READS (a help page, a KEYMAP tab, a status
//! hint) and the `match` that ANSWERS the keypress. Written as prose in one
//! file and a `match` in another, they drift, and the drift is silent: nothing
//! fails, nothing logs, the operator simply presses the key the console told
//! them to press and the console does nothing at all.
//!
//! That happened three times before this module existed. The grid's help page
//! advertised `i` to configure a widget while the handler had bound `e` for a
//! year. The config editor's KEYMAP tab still listed the whole query-box
//! keymap — `F5`, `e`, `^E`, `E`, `+ -` — after the query box was deleted, and
//! omitted `d`, which it does answer. Both surfaces had a test named for the
//! invariant; both tests compared STRINGS to STRINGS, so a key that no handler
//! answered passed them as happily as one that worked.
//!
//! **So the list is data, not prose.** A surface publishes a [`KeyTable`], one
//! table, and everything the operator reads is rendered FROM it. The class
//! test (`every_published_key_is_one_its_handler_consumes`, in
//! `layout::tiling`) then walks every entry of every table, turns the label
//! back into the key events it names with [`parse_label`], presses each one at
//! that surface's handler, and requires the handler to say it consumed it. A
//! widget that publishes a key it does not handle fails the build.
//!
//! **A new key surface routes through here.** Publish a `KeyTable`, render
//! from it rather than from a string literal, give the handler a
//! consumed/not-consumed return, and add it to the class test's list of
//! surfaces. A surface that skips this step is a surface whose help page is
//! free to lie again.

use super::trie::Chord;
use crossterm::event::KeyCode;

/// One published key: what the operator presses, and what it does.
///
/// The label is written the way it is DRAWN (`^d`, `←`, `PgUp`, `Esc`), not
/// the way `keybindings.toml` spells it — this is the operator's half. Several
/// keys may share one entry when they do the same thing: `"j k"` is two keys
/// with one meaning, and `"j k / ↑ ↓"` is the vim spelling and the ordinary
/// one for a single motion.
pub type KeyDoc = (&'static str, &'static str);

/// A surface's COMPLETE published key list — the one table it publishes, and
/// the one thing that renders its help.
///
/// See the module docs for why this is a table and not a formatted string.
pub type KeyTable = &'static [KeyDoc];

/// Turn a published label back into the key events it names.
///
/// `"j k"` is two events, `"^d"` is Ctrl-d, `"← →"` is Left and Right,
/// `"D S F A C M"` is six, `"F5"` is one function key. A `/` BETWEEN other
/// tokens reads as "or" — two spellings of one motion — and is not a key;
/// a `/` that is the whole label is the slash key itself, which is how the
/// grid spells its search.
///
/// **Refuses rather than skips.** A label this cannot read is an `Err`, never
/// a quietly-empty result: the class test's entire value is that it presses
/// every published key, and a parser that silently dropped what it did not
/// understand would let a surface go untested by writing its labels oddly —
/// which is exactly how a test like this dies. Labels that genuinely are not
/// keystrokes (`":w"` is a command line) belong in the class test's named,
/// commented opt-out list, where a human has said why.
///
/// Key NAMES are matched as spelled — `Esc`, not `esc` — so the tables stay
/// consistent with each other and with what is drawn.
pub fn parse_label(label: &str) -> Result<Vec<Chord>, String> {
    let tokens: Vec<&str> = label.split_whitespace().collect();
    if tokens.is_empty() {
        return Err("names no key at all".into());
    }
    // A lone `/` is the search key; a `/` among others is the word "or".
    let sole = tokens.len() == 1;
    let mut out = Vec::new();
    for tok in tokens {
        if tok == "/" && !sole {
            continue;
        }
        match parse_token(tok) {
            Some(c) => out.push(c),
            None => return Err(format!("`{tok}` is not a key this parser can press")),
        }
    }
    if out.is_empty() {
        return Err(format!("`{label}` is all separators and no key"));
    }
    Ok(out)
}

/// One token of a label: a named key, a `^X` control chord, or a bare
/// character.
fn parse_token(tok: &str) -> Option<Chord> {
    // `^X` — the caret spelling of Ctrl, which is how every help page in the
    // console writes it. Folded to lowercase because `^D` and `^d` arrive from
    // the terminal as the same event.
    if let Some(rest) = tok.strip_prefix('^') {
        let mut chars = rest.chars();
        let c = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        return Some(Chord {
            code: KeyCode::Char(c.to_ascii_lowercase()),
            ctrl: true,
            alt: false,
        });
    }
    let code = match tok {
        "←" => KeyCode::Left,
        "→" => KeyCode::Right,
        "↑" => KeyCode::Up,
        "↓" => KeyCode::Down,
        "PgUp" => KeyCode::PageUp,
        "PgDn" => KeyCode::PageDown,
        "Home" => KeyCode::Home,
        "End" => KeyCode::End,
        "Esc" => KeyCode::Esc,
        "Enter" => KeyCode::Enter,
        "Space" => KeyCode::Char(' '),
        "Tab" => KeyCode::Tab,
        // `F5`, and not the letter `F`, which falls through to the char arm.
        _ if is_function_key(tok) => KeyCode::F(tok[1..].parse().ok()?),
        _ => {
            let mut chars = tok.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            // Case is kept: `G` and `g` are different keys, and the tables
            // that publish uppercase mnemonics mean the uppercase key.
            KeyCode::Char(c)
        }
    };
    Some(Chord {
        code,
        ctrl: false,
        alt: false,
    })
}

fn is_function_key(tok: &str) -> bool {
    tok.len() > 1
        && tok.starts_with('F')
        && tok[1..].chars().all(|c| c.is_ascii_digit())
        && tok[1..].parse::<u8>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(c: char) -> Chord {
        Chord {
            code: KeyCode::Char(c),
            ctrl: false,
            alt: false,
        }
    }

    /// Every shape the published tables actually use, read back as events.
    #[test]
    fn a_label_parses_into_the_keys_it_names() {
        assert_eq!(parse_label("j k").unwrap(), vec![ch('j'), ch('k')]);
        assert_eq!(
            parse_label("^d").unwrap(),
            vec![Chord {
                code: KeyCode::Char('d'),
                ctrl: true,
                alt: false
            }]
        );
        assert_eq!(
            parse_label("← →").unwrap(),
            vec![
                Chord {
                    code: KeyCode::Left,
                    ctrl: false,
                    alt: false
                },
                Chord {
                    code: KeyCode::Right,
                    ctrl: false,
                    alt: false
                },
            ]
        );
        assert_eq!(parse_label("Esc").unwrap()[0].code, KeyCode::Esc);
        assert_eq!(parse_label("Enter").unwrap()[0].code, KeyCode::Enter);
        assert_eq!(parse_label("Space").unwrap()[0].code, KeyCode::Char(' '));
        assert_eq!(parse_label("F5").unwrap()[0].code, KeyCode::F(5));
        assert_eq!(parse_label("D S F A C M").unwrap().len(), 6);
        assert_eq!(
            parse_label("PgUp PgDn").unwrap(),
            vec![
                Chord {
                    code: KeyCode::PageUp,
                    ctrl: false,
                    alt: false
                },
                Chord {
                    code: KeyCode::PageDown,
                    ctrl: false,
                    alt: false
                },
            ]
        );
        assert_eq!(parse_label("+ -").unwrap(), vec![ch('+'), ch('-')]);
        // Case is a key, not a spelling: the tab mnemonics mean uppercase.
        assert_eq!(parse_label("g G").unwrap(), vec![ch('g'), ch('G')]);
        // `F` alone is the letter, not a function key.
        assert_eq!(parse_label("F").unwrap(), vec![ch('F')]);
    }

    /// `/` reads as "or" between spellings of one motion — but a label that IS
    /// `/` is the grid's search key, and losing it would leave a real binding
    /// untested.
    #[test]
    fn a_slash_is_a_separator_between_keys_and_a_key_on_its_own() {
        assert_eq!(
            parse_label("j k / ↑ ↓").unwrap().len(),
            4,
            "the separator is not a key"
        );
        assert_eq!(parse_label("/").unwrap(), vec![ch('/')], "on its own it is");
    }

    /// THE property this module exists for: what the parser cannot read, it
    /// REFUSES. A parser that returned an empty list instead would let a
    /// surface opt out of the class test by writing its labels oddly, and the
    /// test would go on passing while it tested nothing.
    #[test]
    fn an_unreadable_label_is_refused_and_never_silently_skipped() {
        for label in [":w", "", "   ", "PageUp", "esc", "ctrl-d", "^", "^dd"] {
            let got = parse_label(label);
            assert!(
                got.is_err(),
                "`{label}` was accepted as {got:?} — a label the parser cannot \
                 press must be an error, so the class test fails rather than \
                 quietly skipping the key"
            );
        }
    }
}
