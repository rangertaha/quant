//! **A form over a manifest's `params`** — the one form builder in the console.
//!
//! A node declares what it can be asked for as a list of
//! [`ParamSpec`](crate::node::schema::ParamSpec), and every place the console
//! asks an operator for structured input is a list of those: the parameters of
//! a row action, and the settings of a node — which is
//! `console-plugins.md` §5, "a config UI generated from each node's manifest".
//!
//! Writing a second form engine for the config tabs is the duplication this
//! codebase keeps paying for, so there is one. The caller supplies the specs
//! and owns the layout; this owns what a field IS, what it currently holds, and
//! what it means when submitted.
//!
//! **Three shapes, not twelve.** The declared types collapse to "type
//! something", "pick one" and "on or off", which is what a terminal can
//! actually offer. Coercion back to the declared type happens once, on submit,
//! in [`Field::value`].

use serde_json::Value;

use super::super::paint::ui::{Select, TextInput};
use crate::node::schema::{ParamSpec, ParamType};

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
    pub fn new(spec: &ParamSpec) -> Field {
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

    /// One key into this field, whatever kind it is.
    ///
    /// The three shapes answer different keys — text takes characters and the
    /// readline edits, a choice takes left/right, a toggle takes space — and a
    /// caller that had to know which is a caller re-implementing this match.
    pub fn handle_key(&mut self, k: &crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode as K;
        match &mut self.input {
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
    }

    /// Is this field unanswered?
    pub fn is_blank(&self) -> bool {
        match &self.input {
            Input::Text(t) => t.value().trim().is_empty(),
            // A choice and a toggle always hold one of their values.
            Input::Choice(_) | Input::Toggle(_) => false,
        }
    }

    /// What is currently in it, as text.
    pub fn shown(&self) -> String {
        match &self.input {
            Input::Text(t) => t.value().to_string(),
            Input::Choice(s) => s.value().unwrap_or("—").to_string(),
            Input::Toggle(b) => (if *b { "yes" } else { "no" }).to_string(),
        }
    }

    /// Where the caret sits in a TEXT field, in characters — `None` for the
    /// ones with nothing to type into. Drawn through
    /// [`ui::input_at`](super::super::paint::ui::input_at), so the block is
    /// where the next character goes.
    pub fn caret(&self) -> Option<usize> {
        match &self.input {
            Input::Text(t) => Some(t.caret()),
            Input::Choice(_) | Input::Toggle(_) => None,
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

/// A whole form over a manifest's params, and its answers.
///
/// The caller draws it; this keeps the fields and turns them back into the
/// object a node is configured with.
#[derive(Debug, Clone)]
pub struct Form {
    pub fields: Vec<Field>,
}

impl Form {
    /// A form over `params`, pre-filled from `current` where it has an answer
    /// and from the manifest's own default where it does not.
    ///
    /// Pre-filling from BOTH is the difference between a config form and a
    /// blank one: an operator opening the settings of a running node should see
    /// what it is running with, not an empty box that will erase it on submit.
    pub fn new(params: &[ParamSpec], current: &serde_json::Map<String, Value>) -> Form {
        let fields = params
            .iter()
            .map(|p| {
                let mut spec = p.clone();
                if let Some(v) = current.get(&p.id) {
                    spec.default = Some(v.clone());
                }
                Field::new(&spec)
            })
            .collect();
        Form { fields }
    }

    /// The answers, as the object a node's `config.set` carries — see
    /// [`values_of`], which is the one place the rule lives.
    pub fn values(&self) -> serde_json::Map<String, Value> {
        values_of(&self.fields)
    }
}

/// **The answers on a set of fields, as the object a node is sent.**
///
/// A field left EMPTY is omitted rather than sent as `""`. An unanswered param
/// means "use the declared default", and sending an empty string instead would
/// overwrite that default with nothing — which is how a form that merely opened
/// and closed could change what a node does. Worse for a typed param: `""` does
/// not parse as an integer, so [`Field::value`] falls back to a STRING and the
/// node is handed `{"ticks": ""}` where it declared a number.
///
/// A free function, and both forms in the console call it. The row-action
/// menu's form had its own collector that sent every field including the blank
/// ones, so the same empty box meant "use the default" in the config tab and
/// "set me to nothing" on a row action. One rule, one implementation: a form
/// added later collects through here.
pub fn values_of(fields: &[Field]) -> serde_json::Map<String, Value> {
    fields
        .iter()
        .filter(|f| !f.is_blank())
        .map(|f| (f.spec.id.clone(), f.value()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(json: serde_json::Value) -> Vec<ParamSpec> {
        serde_json::from_value(json).expect("well-formed params")
    }

    /// **A form over a manifest shows what the node is running with.**
    ///
    /// Pre-filled from the stored answers where there are any and from the
    /// manifest's own default where there are not. A config form that opened
    /// blank would erase the running configuration the moment it was submitted.
    #[test]
    fn a_form_is_prefilled_from_the_stored_answers_then_the_defaults() {
        let ps = params(serde_json::json!([
            { "id": "rate", "type": "integer", "default": 20 },
            { "id": "slug", "type": "text" },
            { "id": "live", "type": "bool", "default": false },
        ]));
        let stored: serde_json::Map<String, Value> =
            serde_json::from_value(serde_json::json!({ "rate": 200 })).expect("object");

        let f = Form::new(&ps, &stored);
        assert_eq!(f.fields[0].shown(), "200", "the STORED answer wins");
        assert_eq!(f.fields[1].shown(), "", "no answer and no default is blank");
        assert_eq!(f.fields[2].shown(), "no", "the manifest's default fills in");
    }

    /// **Values come back in the DECLARED types, and blanks are omitted.**
    ///
    /// An unanswered param means "use the declared default". Sending `""` would
    /// overwrite that default with nothing — a form that merely opened and
    /// closed would change what the node does.
    #[test]
    fn submitting_sends_declared_types_and_omits_what_was_not_answered() {
        let ps = params(serde_json::json!([
            { "id": "rate", "type": "integer", "default": 20 },
            { "id": "px", "type": "decimal" },
            { "id": "slug", "type": "text" },
            { "id": "live", "type": "bool", "default": true },
            { "id": "mode", "type": "enum", "of": ["fast", "slow"] },
        ]));
        let mut f = Form::new(&ps, &Default::default());
        // `px` typed as an exact decimal; `slug` left alone.
        if let Input::Text(t) = &mut f.fields[1].input {
            for c in "1.50".chars() {
                t.handle_key(&crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Char(c),
                    crossterm::event::KeyModifiers::NONE,
                ));
            }
        }

        let v = f.values();
        assert_eq!(v["rate"], serde_json::json!(20), "an integer, not \"20\"");
        assert_eq!(
            v["px"],
            serde_json::json!("1.50"),
            "a DECIMAL stays a string, trailing zero and all"
        );
        assert!(
            !v.contains_key("slug"),
            "an unanswered field was sent, and would overwrite its default: {v:?}"
        );
        assert_eq!(v["live"], serde_json::json!(true));
        assert_eq!(v["mode"], serde_json::json!("fast"), "the first choice");
    }
}
