//! **`Enter` on a row** — the actions on offer, and the form one may need.
//!
//! Three levels, and `Esc` leaves exactly one of them:
//!
//! ```text
//!   row cursor      j k move, Enter opens the menu
//!     └─ MENU       a dropdown ON that row, at its right edge
//!          └─ FORM  only when the chosen action declares params
//! ```
//!
//! # Where the offers come from
//!
//! Two sources, and the difference is real. A **node** declares its actions in
//! its manifest ([`ActionSpec`]) — with `params`, which is what makes a form —
//! so a feed says for itself what can be done to it and the console needs to
//! know nothing about that node. `actions.toml` and a pane's own `actions` key
//! declare [`Action`](super::action::Action)s, which are a name and an event and
//! never have params. Node offers come FIRST: they are the ones specific to what
//! the operator is looking at.
//!
//! # Why the state lives here and not in the renderer
//!
//! All of it survives a redraw. A menu that closed itself every frame would be
//! unusable, and a half-typed form that lost its buffer on a feed tick would be
//! worse than no form. The renderer is handed a `&RowMenu` and draws it; this
//! module owns what it means.
//!
//! Nothing here draws or performs anything: `handle` returns an [`Outcome`], and
//! the caller decides what running an action means. That keeps every rule in
//! here testable by pressing keys at a value.

use serde_json::Value;

use super::super::paint::ui::{FocusList, Select, TextInput};
use crate::node::schema::{ActionSpec, ParamSpec, ParamType};

/// One entry on the menu, wherever it came from.
///
/// The two sources are flattened into this on the way in, so the menu, the form
/// and the caller all see one shape. A menu that branched on where an offer came
/// from would grow that branch in three places.
#[derive(Debug, Clone, PartialEq)]
pub struct Offer {
    pub id: String,
    pub label: String,
    /// The event emitted when it is chosen.
    pub event: String,
    /// What the form asks for. Empty means there is no form.
    pub params: Vec<ParamSpec>,
    /// Ask first. A destructive action has to say so — a default of "confirm
    /// everything" trains an operator to dismiss prompts.
    pub confirm: bool,
    /// The node whose manifest declared it, if one did. `None` for an offer out
    /// of `actions.toml`, which belongs to no node.
    pub node: Option<String>,
}

impl Offer {
    fn from_spec(node: &str, a: &ActionSpec) -> Offer {
        Offer {
            id: a.id.clone(),
            label: if a.label.trim().is_empty() {
                a.id.clone()
            } else {
                a.label.clone()
            },
            event: a.id.clone(),
            params: a.params.clone(),
            confirm: a.confirm,
            node: Some(node.to_string()),
        }
    }

    fn from_action(a: &super::action::Action) -> Offer {
        Offer {
            id: a.id.clone(),
            label: a.label().to_string(),
            event: a.event().to_string(),
            params: Vec::new(),
            confirm: false,
            node: None,
        }
    }

    /// What the menu draws to the right of the label — where this came from, so
    /// an operator can tell a feed's own verb from a console-wide one.
    pub fn detail(&self) -> String {
        match &self.node {
            Some(n) => n.clone(),
            None => String::new(),
        }
    }
}

/// Everything on offer for a row: the node's own actions, then the console's.
pub fn offers(
    node: Option<&str>,
    declared: &[ActionSpec],
    own: &[super::action::Action],
) -> Vec<Offer> {
    let mut out: Vec<Offer> = match node {
        Some(n) => declared.iter().map(|a| Offer::from_spec(n, a)).collect(),
        None => Vec::new(),
    };
    // By ID, the same rule `action::merge` follows: a console-wide offer whose
    // id a node has already claimed is not shown twice, and the node's wins
    // because it is the one that knows what it does here.
    for a in own {
        if !out.iter().any(|o| o.id == a.id) {
            out.push(Offer::from_action(a));
        }
    }
    out
}

/// How one param is being answered.
///
/// Three shapes, not twelve. The declared [`ParamType`]s collapse to "type
/// something", "pick one" and "on or off" — which is what a terminal can
/// actually offer — and the coercion back to the declared type happens once, on
/// submit, in [`Field::value`].
#[derive(Debug, Clone)]
pub enum Input {
    Text(TextInput),
    Choice(Select),
    Toggle(bool),
}

/// One row of the form.
#[derive(Debug, Clone)]
pub struct Field {
    pub spec: ParamSpec,
    pub input: Input,
}

impl Field {
    fn new(spec: &ParamSpec) -> Field {
        let initial = spec
            .default
            .as_ref()
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        let input = match spec.ty {
            ParamType::Bool => Input::Toggle(
                spec.default
                    .as_ref()
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ),
            ParamType::Enum => {
                let at = spec.of.iter().position(|o| *o == initial).unwrap_or(0);
                Input::Choice(Select::new(spec.of.clone(), at))
            }
            _ => Input::Text(TextInput::new(initial)),
        };
        Field {
            spec: spec.clone(),
            input,
        }
    }

    /// What the operator called it.
    pub fn label(&self) -> &str {
        self.spec.label.as_deref().unwrap_or(&self.spec.id)
    }

    /// What is currently in it, as text.
    pub fn shown(&self) -> String {
        match &self.input {
            Input::Text(t) => t.value().to_string(),
            Input::Choice(s) => s.value().unwrap_or("—").to_string(),
            Input::Toggle(b) => (if *b { "yes" } else { "no" }).to_string(),
        }
    }

    /// The answer, coerced to the DECLARED type.
    ///
    /// A number goes as a number and a bool as a bool, because the node declared
    /// them that way and a node that has to guess whether `"5"` means five is a
    /// node whose params are strings with extra steps. A number that will not
    /// parse goes as TEXT rather than as zero — the node refuses it and says
    /// which field, which is a better answer than silently sending a value the
    /// operator did not type.
    pub fn value(&self) -> Value {
        match &self.input {
            Input::Toggle(b) => Value::Bool(*b),
            Input::Choice(s) => Value::String(s.value().unwrap_or_default().to_string()),
            Input::Text(t) => {
                let raw = t.value().trim();
                match self.spec.ty {
                    ParamType::Integer | ParamType::Duration => raw
                        .parse::<i64>()
                        .map(|n| Value::Number(n.into()))
                        .unwrap_or_else(|_| Value::String(raw.to_string())),
                    ParamType::Float => {
                        serde_json::Number::from_f64(raw.parse::<f64>().unwrap_or(f64::NAN))
                            .map(Value::Number)
                            .unwrap_or_else(|| Value::String(raw.to_string()))
                    }
                    // A DECIMAL stays a string all the way through, which is the
                    // whole point of the type: a price that has been through a
                    // float cannot be made exact again.
                    _ => Value::String(raw.to_string()),
                }
            }
        }
    }
}

/// The form for one action's params.
#[derive(Debug, Clone)]
pub struct Form {
    /// Which offer it is filling in.
    pub offer: usize,
    pub fields: Vec<Field>,
    /// Which field the keys go to.
    pub focus: FocusList,
}

impl Form {
    fn new(offer: usize, params: &[ParamSpec]) -> Form {
        Form {
            offer,
            fields: params.iter().map(Field::new).collect(),
            focus: FocusList::new(params.len()),
        }
    }

    fn collect(&self) -> serde_json::Map<String, Value> {
        self.fields
            .iter()
            .map(|f| (f.spec.id.clone(), f.value()))
            .collect()
    }
}

/// The menu open on a row, and the form it may have opened.
#[derive(Debug, Clone)]
pub struct RowMenu {
    /// The pane it belongs to. A menu is per pane, so moving the focus to
    /// another pane cannot leave it driving one the operator is not looking at.
    pub pane: u64,
    /// The row's SERIES key — its stable identity, not its position. A feed
    /// that reorders under an open menu must not move the menu onto a different
    /// row, and a key is the only thing that survives that.
    pub row_key: String,
    /// Where the row was drawn, so the dropdown can hang off it.
    pub row_y: u16,
    pub offers: Vec<Offer>,
    pub sel: usize,
    pub top: usize,
    pub form: Option<Form>,
}

/// What the caller should do about a key.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Not this surface's key. The caller's own bindings resume.
    Ignored,
    /// Handled; the menu stays open.
    Consumed,
    /// Dismissed. The caller drops the menu.
    Closed,
    /// Run it.
    Run(Submission),
}

/// A chosen action, ready to perform.
#[derive(Debug, Clone, PartialEq)]
pub struct Submission {
    pub node: Option<String>,
    pub action: String,
    pub event: String,
    /// Which row it was chosen on.
    pub row_key: String,
    pub params: serde_json::Map<String, Value>,
}

impl RowMenu {
    pub fn open(pane: u64, row_key: String, row_y: u16, offers: Vec<Offer>) -> RowMenu {
        RowMenu {
            pane,
            row_key,
            row_y,
            offers,
            sel: 0,
            top: 0,
            form: None,
        }
    }

    /// The labels the dropdown draws.
    pub fn labels(&self) -> Vec<String> {
        self.offers.iter().map(|o| o.label.clone()).collect()
    }

    /// Where each offer came from, drawn beside it.
    pub fn details(&self) -> Vec<String> {
        self.offers.iter().map(Offer::detail).collect()
    }

    /// Choose the offer at `i` — open its form, or run it if it has no params.
    pub fn choose(&mut self, i: usize) -> Outcome {
        let Some(o) = self.offers.get(i) else {
            return Outcome::Consumed;
        };
        self.sel = i;
        if o.params.is_empty() {
            return Outcome::Run(Submission {
                node: o.node.clone(),
                action: o.id.clone(),
                event: o.event.clone(),
                row_key: self.row_key.clone(),
                params: serde_json::Map::new(),
            });
        }
        self.form = Some(Form::new(i, &o.params));
        Outcome::Consumed
    }

    /// One key.
    ///
    /// The FORM is asked first when it is open, because it owns the keyboard
    /// above the menu: a list that is behind a form must not take the arrows,
    /// or the operator moves the selection under a form they thought they were
    /// typing into. Same rule, and the same reason, as the config editor's
    /// source dropdown sitting above its rail.
    pub fn handle(&mut self, k: &crossterm::event::KeyEvent) -> Outcome {
        use crossterm::event::{KeyCode as K, KeyModifiers};
        // A window chord is never this surface's. The editor learnt this the
        // hard way: arms that matched on the CODE alone swallowed every `Alt-`
        // shortcut the operator's mod key spells with a letter a form uses.
        const WINDOW: KeyModifiers = KeyModifiers::ALT
            .union(KeyModifiers::SUPER)
            .union(KeyModifiers::CONTROL);
        if k.modifiers.intersects(WINDOW) {
            // Except the readline edits, which belong to whatever is being
            // typed into. `TextInput` decides; anything it refuses falls
            // through to the window layer.
            let typing = self.form.as_ref().is_some_and(|f| {
                matches!(
                    f.fields.get(f.focus.focused()).map(|x| &x.input),
                    Some(Input::Text(_))
                )
            });
            if !(typing && k.modifiers.contains(KeyModifiers::CONTROL)) {
                return Outcome::Ignored;
            }
        }

        if self.form.is_some() {
            return self.form_key(k);
        }

        match k.code {
            // ONE level. Esc closes the menu; it does not also close whatever
            // the pane was doing.
            K::Esc => Outcome::Closed,
            K::Up | K::Char('k') => {
                self.step(-1);
                Outcome::Consumed
            }
            K::Down | K::Char('j') => {
                self.step(1);
                Outcome::Consumed
            }
            K::Home => {
                self.sel = 0;
                Outcome::Consumed
            }
            K::End => {
                self.sel = self.offers.len().saturating_sub(1);
                Outcome::Consumed
            }
            K::Enter => self.choose(self.sel),
            _ => Outcome::Consumed,
        }
    }

    fn step(&mut self, dir: i32) {
        if self.offers.is_empty() {
            return;
        }
        let n = self.offers.len() as i32;
        self.sel = (self.sel as i32 + dir).rem_euclid(n) as usize;
    }

    /// One key, with the form open.
    fn form_key(&mut self, k: &crossterm::event::KeyEvent) -> Outcome {
        use crossterm::event::KeyCode as K;
        let Some(form) = self.form.as_mut() else {
            return Outcome::Ignored;
        };
        match k.code {
            // **Cancels and closes the FORM** — one level, back to the menu it
            // was opened from. Pressing it again closes the menu. That is the
            // console's rule everywhere: `Esc` ascends exactly one level, so it
            // has a knowable end.
            K::Esc => {
                self.form = None;
                Outcome::Consumed
            }
            K::Tab | K::Down => {
                form.focus.cycle(1);
                Outcome::Consumed
            }
            K::BackTab | K::Up => {
                form.focus.cycle(-1);
                Outcome::Consumed
            }
            // **`Enter` SUBMITS**, from any field.
            //
            // There is no submit button. One was drawn as the last focusable
            // row, and it was a row of chrome every operator had to Tab past to
            // do the only thing the form is for — in a terminal, the key IS the
            // button. `Tab` still walks the fields and the footer names both,
            // so nothing is discoverable only by guessing.
            K::Enter => {
                let params = form.collect();
                let o = &self.offers[form.offer];
                let sub = Submission {
                    node: o.node.clone(),
                    action: o.id.clone(),
                    event: o.event.clone(),
                    row_key: self.row_key.clone(),
                    params,
                };
                self.form = None;
                Outcome::Run(sub)
            }
            _ => {
                let at = form.focus.focused();
                let Some(field) = form.fields.get_mut(at) else {
                    return Outcome::Consumed;
                };
                match &mut field.input {
                    Input::Text(t) => {
                        t.handle_key(k);
                    }
                    Input::Toggle(b) => {
                        if matches!(k.code, K::Char(' ') | K::Left | K::Right) {
                            *b = !*b;
                        }
                    }
                    Input::Choice(s) => match k.code {
                        K::Left => s.cycle(-1),
                        K::Right | K::Char(' ') => s.cycle(1),
                        _ => {}
                    },
                }
                Outcome::Consumed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn spec(json: serde_json::Value) -> ActionSpec {
        serde_json::from_value(json).expect("a well-formed action")
    }

    fn menu(actions: serde_json::Value) -> RowMenu {
        let declared: Vec<ActionSpec> = serde_json::from_value(actions).expect("actions");
        RowMenu::open(
            1,
            "market,symbol=AAPL".into(),
            5,
            offers(Some("gen"), &declared, &[]),
        )
    }

    /// **An action with no params runs straight off the menu.**
    #[test]
    fn a_paramless_action_runs_on_enter() {
        let mut m = menu(serde_json::json!([{"id": "pause", "label": "Pause"}]));
        match m.handle(&key(KeyCode::Enter)) {
            Outcome::Run(s) => {
                assert_eq!(s.action, "pause");
                assert_eq!(s.row_key, "market,symbol=AAPL", "it carries the row");
                assert!(s.params.is_empty());
                assert_eq!(
                    s.node.as_deref(),
                    Some("gen"),
                    "and the node that offered it"
                );
            }
            other => panic!("expected a run, got {other:?}"),
        }
        assert!(m.form.is_none(), "no params, no form");
    }

    /// **An action WITH params opens a form instead of running.**
    ///
    /// The distinction the whole feature turns on: running an action that
    /// declares required input, without asking for it, is the bug.
    #[test]
    fn an_action_with_params_opens_a_form_and_does_not_run() {
        let mut m = menu(serde_json::json!([
            {"id": "rate", "label": "Set rate", "params": [{"id": "ticks", "type": "integer"}]}
        ]));
        assert_eq!(m.handle(&key(KeyCode::Enter)), Outcome::Consumed);
        let f = m.form.as_ref().expect("a form opened");
        assert_eq!(f.fields.len(), 1);
        assert_eq!(f.fields[0].label(), "ticks");
        assert_eq!(f.focus.focused(), 0, "the first field takes the keys");
    }

    /// **Typing, then submit, sends the typed values coerced to their types.**
    #[test]
    fn a_submitted_form_sends_its_fields_in_the_declared_types() {
        let mut m = menu(serde_json::json!([{
            "id": "config", "label": "Configure",
            "params": [
                {"id": "ticks", "type": "integer"},
                {"id": "px", "type": "decimal"},
                {"id": "live", "type": "bool"},
                {"id": "mode", "type": "enum", "of": ["fast", "slow"]}
            ]
        }]));
        m.handle(&key(KeyCode::Enter));

        for c in "200".chars() {
            m.handle(&key(KeyCode::Char(c)));
        }
        m.handle(&key(KeyCode::Tab));
        for c in "1.50".chars() {
            m.handle(&key(KeyCode::Char(c)));
        }
        m.handle(&key(KeyCode::Tab)); // bool
        m.handle(&key(KeyCode::Char(' ')));
        m.handle(&key(KeyCode::Tab)); // enum
        m.handle(&key(KeyCode::Right));

        match m.handle(&key(KeyCode::Enter)) {
            Outcome::Run(s) => {
                assert_eq!(
                    s.params["ticks"],
                    serde_json::json!(200),
                    "an integer, not \"200\""
                );
                assert_eq!(
                    s.params["px"],
                    serde_json::json!("1.50"),
                    "a DECIMAL stays a string, trailing zero and all"
                );
                assert_eq!(s.params["live"], serde_json::json!(true));
                assert_eq!(s.params["mode"], serde_json::json!("slow"));
            }
            other => panic!("expected a run, got {other:?}"),
        }
        assert!(m.form.is_none(), "submitting closes the form");
    }

    /// **Esc cancels the form and closes it — one level, back to the menu.**
    ///
    /// Then Esc again closes the menu. `Esc` ascends exactly one level
    /// everywhere in this console, which is what gives it a knowable end.
    #[test]
    fn esc_closes_the_form_then_the_menu() {
        let mut m = menu(serde_json::json!([
            {"id": "rate", "label": "Rate", "params": [{"id": "n", "type": "integer"}]}
        ]));
        m.handle(&key(KeyCode::Enter));
        for c in "99".chars() {
            m.handle(&key(KeyCode::Char(c)));
        }
        assert_eq!(m.handle(&key(KeyCode::Esc)), Outcome::Consumed);
        assert!(m.form.is_none(), "the form closed");
        assert_eq!(
            m.handle(&key(KeyCode::Esc)),
            Outcome::Closed,
            "then the menu"
        );

        // And it CANCELLED: reopening starts from the default, not from `99`.
        let mut m = menu(serde_json::json!([
            {"id": "rate", "label": "Rate", "params": [{"id": "n", "type": "integer"}]}
        ]));
        m.handle(&key(KeyCode::Enter));
        for c in "99".chars() {
            m.handle(&key(KeyCode::Char(c)));
        }
        m.handle(&key(KeyCode::Esc));
        m.handle(&key(KeyCode::Enter));
        assert_eq!(
            m.form.as_ref().expect("reopened").fields[0].shown(),
            "",
            "a cancelled form kept what was typed into it"
        );
    }

    /// **`Enter` submits from any field, and `Tab` walks them.**
    ///
    /// There is no submit button: it was a row of chrome every operator had to
    /// Tab past to do the only thing the form is for. In a terminal the key IS
    /// the button, and the form's footer names both.
    #[test]
    fn enter_submits_from_any_field_and_tab_walks_them() {
        let mut m = menu(serde_json::json!([{
            "id": "x", "label": "X",
            "params": [{"id": "a", "type": "text"}, {"id": "b", "type": "text"}]
        }]));
        m.handle(&key(KeyCode::Enter));
        // Tab moves between the two fields and never lands on anything else.
        for _ in 0..4 {
            let f = m.form.as_ref().expect("still open");
            assert!(
                f.focus.focused() < f.fields.len(),
                "Tab reached a row that is not a field"
            );
            m.handle(&key(KeyCode::Tab));
        }
        // And Enter submits from where the cursor happens to be.
        match m.handle(&key(KeyCode::Enter)) {
            Outcome::Run(s) => assert_eq!(s.action, "x"),
            other => panic!("expected a run, got {other:?}"),
        }
    }

    /// **A window chord is never the menu's**, so the operator can always leave.
    #[test]
    fn a_window_chord_falls_through() {
        let mut m = menu(serde_json::json!([{"id": "a", "label": "A"}, {"id": "b", "label": "B"}]));
        let alt_j = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT);
        assert_eq!(m.handle(&alt_j), Outcome::Ignored);
        assert_eq!(m.sel, 0, "and it did not also move the selection");
    }

    /// **A node's offers come first, and its id wins over a console-wide one.**
    #[test]
    fn node_offers_lead_and_win_by_id() {
        let declared: Vec<ActionSpec> =
            serde_json::from_value(serde_json::json!([{"id": "open", "label": "Open in feed"}]))
                .expect("actions");
        let own = vec![
            super::super::action::Action {
                id: "open".into(),
                label: Some("Open".into()),
                event: None,
            },
            super::super::action::Action {
                id: "copy".into(),
                label: Some("Copy".into()),
                event: None,
            },
        ];
        let o = offers(Some("gen"), &declared, &own);
        assert_eq!(o.len(), 3 - 1, "`open` is not offered twice");
        assert_eq!(o[0].label, "Open in feed", "the node's wins, and leads");
        assert_eq!(o[0].node.as_deref(), Some("gen"));
        assert_eq!(o[1].id, "copy");
        assert_eq!(o[1].node, None, "a console-wide offer belongs to no node");
    }

    /// With no node, only the console-wide offers are on the menu.
    #[test]
    fn a_pane_with_no_node_still_offers_the_console_wide_actions() {
        let own = vec![super::super::action::Action {
            id: "copy".into(),
            label: None,
            event: None,
        }];
        let o = offers(None, &[], &own);
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].label, "copy", "the label falls back to the id");
    }

    /// The selection wraps, so a long menu is reachable from either end.
    #[test]
    fn the_selection_wraps_at_both_ends() {
        let mut m = menu(
            serde_json::json!([{"id": "a", "label": "A"}, {"id": "b", "label": "B"}, {"id": "c", "label": "C"}]),
        );
        m.handle(&key(KeyCode::Up));
        assert_eq!(m.sel, 2, "up from the first reaches the last");
        m.handle(&key(KeyCode::Down));
        assert_eq!(m.sel, 0);
    }

    /// A declared default fills the field in, so the common case is one Enter.
    #[test]
    fn a_declared_default_is_already_in_the_field() {
        let s = spec(serde_json::json!({
            "id": "rate", "label": "Rate",
            "params": [{"id": "n", "type": "integer", "default": 20}]
        }));
        let f = Form::new(0, &s.params);
        assert_eq!(f.fields[0].shown(), "20");
        assert_eq!(f.fields[0].value(), serde_json::json!(20));
    }
}
