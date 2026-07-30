//! What a node declares about itself: its tags, fields, params and actions.
//!
//! A node's schema, retained on the bus, is its **manifest**, and the set of
//! them is the registry. The config UI is *generated* from it, which is the
//! whole point of the redesign — before this, adding a feed meant writing a
//! widget, a config tab and a recompile.
//!
//! **Both type vocabularies are closed.** Written as a small profile of JSON
//! Schema — familiar names, fixed subset — because an open schema language
//! guarantees a node eventually hands the form renderer something it cannot
//! draw, and the failure shows up as a blank pane in front of an operator
//! rather than as an error anyone can act on.
//!
//! Fields and params are separate lists because they are different jobs: a
//! **field** is a value the grid renders and compares; a **param** is an input
//! the form collects. They overlap and are not the same set — a `secret` is
//! never a column, a `timestamp` is never typed into a box.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::point::{Decimal, FieldValue, Point};

/// The type of a value a node emits. Closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    Text,
    Integer,
    Float,
    /// Exact, carried as a string. See [`Decimal`] for why this is not `Float`.
    Decimal,
    Bool,
    /// Epoch nanoseconds.
    Timestamp,
    /// Nanoseconds.
    Duration,
    /// One of a declared set — `of` on the [`FieldSpec`].
    Enum,
    /// A document. Keeps entity records and config blobs on one envelope
    /// instead of inventing a second one beside the point.
    Json,
}

impl FieldType {
    /// Can a chart plot it? This is what makes the offered views derivable from
    /// the schema instead of declared by the node — see [`Schema::views`].
    pub fn is_numeric(self) -> bool {
        matches!(
            self,
            FieldType::Integer | FieldType::Float | FieldType::Decimal
        )
    }
}

/// The type of an input the generated form collects. Closed, and deliberately
/// not the same list as [`FieldType`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ParamType {
    Text,
    Integer,
    Float,
    Decimal,
    Bool,
    Duration,
    Enum,
    MultiEnum,
    List,
    /// Collected, stored out of the layout file, and never rendered back.
    Secret,
    /// Free text in a declared language — `lang` on the [`ParamSpec`].
    Query,
    /// A reference to another node or topic.
    Ref,
}

/// A tag: low-cardinality identity, always a string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagSpec {
    pub id: String,
}

/// One declared field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldSpec {
    pub id: String,
    #[serde(rename = "type")]
    pub ty: FieldType,
    /// Digits after the point, for [`FieldType::Decimal`]. Advisory for
    /// display: a value carrying MORE precision is not truncated, because
    /// silently dropping digits off a price is the class this type exists to
    /// avoid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// The permitted values, for [`FieldType::Enum`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub of: Vec<String>,
    /// Shown by default. Absent means shown — a node should not have to opt
    /// every field in, or a new field arrives invisible and looks like a feed
    /// that stopped working.
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub visible: bool,
}

fn yes() -> bool {
    true
}
fn is_yes(b: &bool) -> bool {
    *b
}

/// One declared parameter, which becomes one control on the generated form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamSpec {
    pub id: String,
    #[serde(rename = "type")]
    pub ty: ParamType,
    /// The choices, for `enum` / `multi-enum`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub of: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// The language of a `query` param, so the box can say what it expects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Something the operator can ask the node to do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionSpec {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<ParamSpec>,
    /// Ask first. Absent means no — a destructive action has to say so, and a
    /// default of "confirm everything" trains an operator to dismiss prompts.
    #[serde(default, skip_serializing_if = "is_no")]
    pub confirm: bool,
}

fn is_no(b: &bool) -> bool {
    !*b
}

/// How much of a topic the bus keeps, and in which reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Retain {
    #[serde(default)]
    pub mode: RetainMode,
    /// Distinct series kept. The console caps this regardless of what a node
    /// asks for — a node is not trusted to bound the console's memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_max: Option<usize>,
    /// Points kept per series, for [`RetainMode::Window`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<usize>,
}

/// Last-point-per-series is the tabular reading; a time range is the windowed
/// one. Same stream, two readings — which is what the old
/// `Batch::Replace`/`Append` was reaching for without a principled name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RetainMode {
    #[default]
    Last,
    Window,
}

impl Default for Retain {
    fn default() -> Retain {
        Retain {
            mode: RetainMode::Last,
            series_max: None,
            window: None,
        }
    }
}

/// A node's manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Schema {
    /// Bumped by the node when the shape changes, so a cached manifest can be
    /// told from a current one without comparing the whole thing.
    #[serde(default)]
    pub version: u32,
    pub measurement: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<TagSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<ParamSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ActionSpec>,
    #[serde(default)]
    pub retain: Retain,
}

/// A view the console can offer for a schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum View {
    Grid,
    Json,
    Sparkline,
    Bars,
    Gauge,
    Heatmap,
    Text,
}

impl View {
    /// The one spelling of a view's name.
    ///
    /// On the type rather than beside each caller: the validator prints these,
    /// the config UI offers them, and a pane's config stores one. Three copies
    /// of a seven-arm match is how `bars` becomes `bar` in one of them.
    pub fn as_str(self) -> &'static str {
        match self {
            View::Grid => "grid",
            View::Json => "json",
            View::Sparkline => "sparkline",
            View::Bars => "bars",
            View::Gauge => "gauge",
            View::Heatmap => "heatmap",
            View::Text => "text",
        }
    }

    /// A stored name back to a view, or `None` if nothing answers to it.
    ///
    /// `None` rather than a fallback to `Grid`: a pane whose config names a
    /// view this build does not know has not asked for a grid, and silently
    /// giving it one is how a layout file quietly loses what it said.
    pub fn parse(name: &str) -> Option<View> {
        [
            View::Grid,
            View::Json,
            View::Sparkline,
            View::Bars,
            View::Gauge,
            View::Heatmap,
            View::Text,
        ]
        .into_iter()
        .find(|v| v.as_str() == name)
    }

    /// Can the console actually DRAW this yet?
    ///
    /// Only the grid, today. Said out loud because a dropdown that offers six
    /// visualizations and draws one is the "control that lies" this codebase
    /// keeps repairing — the picker shows what a node supports AND marks what
    /// the console cannot yet do with it, which are different facts.
    pub fn is_drawn(self) -> bool {
        matches!(self, View::Grid)
    }
}

/// Why a point was refused.
///
/// Refused and REPORTED, never silently mixed into a column. A field that is an
/// integer in one point and a string in the next is InfluxDB's long-standing
/// pain, and it is exactly the bug the deleted mock's contract test caught:
/// `position` was a decimal serialised as a string, the widget read it as a
/// number, and every row rendered `—`.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeError {
    /// Dotted path to the offending value, e.g. `fields.last`. The same `path`
    /// the wire's error object carries, so the generated form can mark the
    /// field that caused it rather than showing a message beside the pane.
    pub path: String,
    pub message: String,
}

impl std::fmt::Display for TypeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

impl FieldSpec {
    /// Coerce a JSON value to this field's declared type.
    ///
    /// **The declared type is authoritative.** This is the enforcement point
    /// for "a field's type is stable" — the rule is worth nothing as a note to
    /// node authors, because the node that breaks it is precisely the one that
    /// did not read the note.
    ///
    /// Deliberately narrow: a JSON number is not accepted for a `decimal`,
    /// because by the time it is a JSON number it has already been through an
    /// f64 and the exactness this codebase is protecting is gone. A `text`
    /// field does not accept a number either — silently stringifying is how a
    /// column ends up sorting `10` before `9`.
    pub fn coerce(&self, v: &Value) -> Result<FieldValue, TypeError> {
        let bad = |what: &str| {
            Err(TypeError {
                path: format!("fields.{}", self.id),
                message: format!(
                    "declared {:?}, got {what} — the declared type is authoritative",
                    self.ty
                ),
            })
        };
        match self.ty {
            FieldType::Text => match v.as_str() {
                Some(s) => Ok(FieldValue::Text(s.to_string())),
                None => bad(&kind_of(v)),
            },
            FieldType::Integer => match v.as_i64() {
                Some(n) => Ok(FieldValue::Integer(n)),
                None => bad(&kind_of(v)),
            },
            FieldType::Float => match v.as_f64() {
                Some(x) => Ok(FieldValue::Float(x)),
                None => bad(&kind_of(v)),
            },
            FieldType::Decimal => match v.as_str() {
                Some(s) => Decimal::parse(s)
                    .map(FieldValue::Decimal)
                    .map_err(|e| TypeError {
                        path: format!("fields.{}", self.id),
                        message: e.to_string(),
                    }),
                // The message names the fix, because this is the mistake a node
                // author makes by default in every language with JSON numbers.
                None => Err(TypeError {
                    path: format!("fields.{}", self.id),
                    message: format!(
                        "a decimal must be a STRING, got {} — a JSON number has \
                         already been through a float and cannot be made exact again",
                        kind_of(v)
                    ),
                }),
            },
            FieldType::Bool => match v.as_bool() {
                Some(b) => Ok(FieldValue::Bool(b)),
                None => bad(&kind_of(v)),
            },
            FieldType::Timestamp => match v.as_i64() {
                Some(n) => Ok(FieldValue::Timestamp(n)),
                None => bad(&kind_of(v)),
            },
            FieldType::Duration => match v.as_i64() {
                Some(n) => Ok(FieldValue::Duration(n)),
                None => bad(&kind_of(v)),
            },
            FieldType::Enum => match v.as_str() {
                Some(s) if self.of.is_empty() || self.of.iter().any(|o| o == s) => {
                    Ok(FieldValue::Enum(s.to_string()))
                }
                Some(s) => Err(TypeError {
                    path: format!("fields.{}", self.id),
                    message: format!("`{s}` is not one of {:?}", self.of),
                }),
                None => bad(&kind_of(v)),
            },
            // A document is whatever it is; that is the point of the type.
            FieldType::Json => Ok(FieldValue::Json(v.clone())),
        }
    }
}

/// Epoch nanoseconds, with RFC3339 accepted on input.
///
/// Nanos are the stored form because they are line-protocol native and cost
/// nothing to read on the hot path. RFC3339 is accepted because a node written
/// in a hurry emits `datetime.now().isoformat()`, and refusing it would push
/// every author into timestamp arithmetic they have no reason to want. It is
/// converted here, at the edge, exactly once.
///
/// Absent means "now" is NOT assumed. A point with no time gets 0, and the bus
/// stamps it — inventing a clock reading here would make a replayed capture
/// silently become live data.
fn decode_time(v: Option<&Value>) -> Result<i64, TypeError> {
    let bad = |what: String| TypeError {
        path: "data.time".into(),
        message: what,
    };
    match v {
        None | Some(Value::Null) => Ok(0),
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                return Ok(i);
            }
            // A float here is a seconds-since-epoch reading from a language
            // where that is the default (`time.time()`), already past f64's
            // integer precision at nanosecond scale. Named rather than
            // truncated, because truncating produces a timestamp that is
            // plausible and wrong.
            Err(bad(format!(
                "`{n}` is not an integer — epoch NANOSECONDS as an integer, or \
                 an RFC3339 string; a float loses precision before it arrives"
            )))
        }
        Some(Value::String(s)) => chrono::DateTime::parse_from_rfc3339(s)
            .map_err(|e| bad(format!("`{s}` is not RFC3339: {e}")))?
            .timestamp_nanos_opt()
            .ok_or_else(|| bad(format!("`{s}` is outside the range nanoseconds can hold"))),
        Some(other) => Err(bad(format!(
            "a time is an integer or an RFC3339 string, got {}",
            kind_of(other)
        ))),
    }
}

fn kind_of(v: &Value) -> String {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a bool",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
    .to_string()
}

impl Schema {
    /// The field with this id, if it is declared.
    pub fn field(&self, id: &str) -> Option<&FieldSpec> {
        self.fields.iter().find(|f| f.id == id)
    }

    /// Which views the console can offer for this shape.
    ///
    /// **Derived, not declared.** A node does not have to know what a view is,
    /// and a pane cannot be set to a chart for data that has no numbers in it —
    /// which is a configuration error the old design could only discover at
    /// draw time, as an empty chart.
    pub fn views(&self) -> Vec<View> {
        let mut out = vec![View::Grid, View::Json];
        let numeric = self.fields.iter().filter(|f| f.ty.is_numeric()).count();
        if numeric >= 1 {
            // Every point carries a time, so a numeric field is always plottable
            // against it — there is no "has a time field" to check.
            out.push(View::Sparkline);
            out.push(View::Bars);
        }
        if numeric == 1 {
            out.push(View::Gauge);
        }
        if self.tags.len() >= 2 && numeric >= 1 {
            out.push(View::Heatmap);
        }
        if self.fields.iter().any(|f| f.ty == FieldType::Json) {
            out.push(View::Text);
        }
        out.sort();
        out
    }

    /// Turn a wire `data` payload into a typed [`Point`].
    ///
    /// This is where the manifest stops being documentation and starts being
    /// enforcement: every value is coerced against its declared type, and a
    /// point that contradicts the schema is refused whole rather than landing
    /// half-typed.
    ///
    /// Three decisions worth knowing, because each has an obvious-looking
    /// alternative that is wrong:
    ///
    /// - **An undeclared field refuses the point**, naming the field. The
    ///   tempting alternative is to carry it untyped, which reintroduces the
    ///   exact defect the declared types exist to stop — a field that is an
    ///   integer in one point and a string in the next. Dropping it silently is
    ///   worse still: a column that vanishes with nobody told is this
    ///   codebase's most-repeated bug class. A node that adds a field re-sends
    ///   its schema; losing the points in between is loud and recoverable.
    /// - **A declared field may be absent.** Sparse points are normal, not an
    ///   error — an InfluxDB point carries what it has.
    /// - **A tag must be a string**, and a JSON number is refused rather than
    ///   stringified. `1` and `"1"` stringify alike, so accepting both would
    ///   let two different series collapse into one row.
    pub fn decode_point(&self, data: &Value) -> Result<Point, TypeError> {
        let obj = data.as_object().ok_or_else(|| TypeError {
            path: "data".into(),
            message: format!("a point is an object, got {}", kind_of(data)),
        })?;

        // The measurement is the node's own unless the point overrides it, so a
        // node emitting one shape does not repeat itself on every line.
        let measurement = match obj.get("measurement") {
            Some(Value::String(s)) => s.clone(),
            None => self.measurement.clone(),
            Some(other) => {
                return Err(TypeError {
                    path: "data.measurement".into(),
                    message: format!("a measurement is a string, got {}", kind_of(other)),
                })
            }
        };

        let mut tags = std::collections::BTreeMap::new();
        if let Some(t) = obj.get("tags") {
            let m = t.as_object().ok_or_else(|| TypeError {
                path: "data.tags".into(),
                message: format!("tags are an object, got {}", kind_of(t)),
            })?;
            for (k, v) in m {
                let s = v.as_str().ok_or_else(|| TypeError {
                    path: format!("tags.{k}"),
                    message: format!(
                        "a tag is a string, got {} — `1` and `\"1\"` stringify alike, \
                         so accepting both merges two series into one row",
                        kind_of(v)
                    ),
                })?;
                tags.insert(k.clone(), s.to_string());
            }
        }

        let mut fields = std::collections::BTreeMap::new();
        if let Some(f) = obj.get("fields") {
            let m = f.as_object().ok_or_else(|| TypeError {
                path: "data.fields".into(),
                message: format!("fields are an object, got {}", kind_of(f)),
            })?;
            for (k, v) in m {
                let spec = self.field(k).ok_or_else(|| TypeError {
                    path: format!("fields.{k}"),
                    message: format!(
                        "`{k}` is not a declared field — re-send the schema before \
                         emitting it, or the column it belongs in cannot be typed"
                    ),
                })?;
                fields.insert(k.clone(), spec.coerce(v)?);
            }
        }

        Ok(Point {
            measurement,
            tags,
            fields,
            time: decode_time(obj.get("time"))?,
        })
    }

    /// Structural problems a node's own manifest can have.
    ///
    /// Checked because **the manifest is untrusted input** — it arrives from a
    /// process the console did not write. A duplicate id would give the
    /// generated form two controls writing one key; an id shared between a tag
    /// and a field would make the grid draw one column for two different
    /// things.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.measurement.trim().is_empty() {
            out.push("the measurement has no name".to_string());
        }
        let mut seen: Vec<&str> = Vec::new();
        let dup = |what: &str, id: &str, out: &mut Vec<String>, seen: &mut Vec<&str>| {
            if id.trim().is_empty() {
                out.push(format!("a {what} has no id"));
            }
            if seen.contains(&id) {
                out.push(format!("`{id}` is declared twice ({what})"));
            }
        };
        for t in &self.tags {
            dup("tag", &t.id, &mut out, &mut seen);
            seen.push(&t.id);
        }
        for f in &self.fields {
            dup("field", &f.id, &mut out, &mut seen);
            seen.push(&f.id);
            if f.ty == FieldType::Enum && f.of.is_empty() {
                out.push(format!("`{}` is an enum with no values", f.id));
            }
        }
        // Params share a namespace with nothing else — they are a different
        // job — but must not collide with each other.
        let mut pseen: Vec<&str> = Vec::new();
        for p in &self.params {
            if pseen.contains(&p.id.as_str()) {
                out.push(format!("`{}` is declared twice (param)", p.id));
            }
            pseen.push(&p.id);
            if matches!(p.ty, ParamType::Enum | ParamType::MultiEnum) && p.of.is_empty() {
                out.push(format!("`{}` is an enum param with no choices", p.id));
            }
        }
        let mut aseen: Vec<&str> = Vec::new();
        for a in &self.actions {
            if aseen.contains(&a.id.as_str()) {
                out.push(format!("`{}` is declared twice (action)", a.id));
            }
            aseen.push(&a.id);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn field(id: &str, ty: FieldType) -> FieldSpec {
        FieldSpec {
            id: id.into(),
            ty,
            scale: None,
            unit: None,
            of: Vec::new(),
            visible: true,
        }
    }

    /// The example from the design doc parses, whole. If the wire format and
    /// these types ever disagree, this is where it shows.
    #[test]
    fn the_documented_schema_line_parses() {
        let raw = json!({
            "version": 1,
            "measurement": "quote",
            "tags": [{"id":"symbol"},{"id":"venue"},{"id":"class"}],
            "fields": [
                {"id":"last","type":"decimal","scale":2,"unit":"USD","visible":true},
                {"id":"bid","type":"decimal","scale":2},
                {"id":"size","type":"float"}
            ],
            "params": [
                {"id":"venue","type":"enum","of":["XCME","XNAS"],"default":"XCME"},
                {"id":"query","type":"query","lang":"sql"}
            ],
            "actions": [{"id":"resubscribe","label":"Resubscribe","params":[],"confirm":false}],
            "retain": {"mode":"last","series_max":2000}
        });
        let s: Schema = serde_json::from_value(raw).expect("the documented shape parses");
        assert_eq!(s.measurement, "quote");
        assert_eq!(s.tags.len(), 3);
        assert_eq!(s.field("last").expect("last").ty, FieldType::Decimal);
        assert_eq!(s.field("last").expect("last").scale, Some(2));
        assert_eq!(s.retain.series_max, Some(2000));
        assert_eq!(s.params[1].lang.as_deref(), Some("sql"));
        assert!(s.problems().is_empty(), "{:?}", s.problems());
    }

    /// A field absent `visible` is SHOWN. The opposite default means a node
    /// that adds a field ships it invisible, which reads as a feed that stopped
    /// working rather than as a new column.
    #[test]
    fn a_field_is_visible_unless_it_says_otherwise() {
        let f: FieldSpec =
            serde_json::from_value(json!({"id":"x","type":"integer"})).expect("parses");
        assert!(f.visible);
    }

    /// The enforcement point for "a field's type is stable".
    #[test]
    fn a_value_that_contradicts_its_declared_type_is_refused() {
        let n = field("n", FieldType::Integer);
        assert!(n.coerce(&json!(7)).is_ok());
        assert!(n.coerce(&json!("7")).is_err(), "a string is not an integer");
        assert!(n.coerce(&json!(null)).is_err());

        let t = field("t", FieldType::Text);
        assert!(
            t.coerce(&json!(7)).is_err(),
            "stringifying silently sorts 10 before 9"
        );

        // The error names the field, in the same dotted form the wire's error
        // object uses, so the form can mark the control that caused it.
        let e = n.coerce(&json!("7")).expect_err("refused");
        assert_eq!(e.path, "fields.n");
    }

    /// The exact bug the deleted mock's contract test caught: a decimal
    /// serialised as a string, read as a number, every row rendering `—`.
    #[test]
    fn a_decimal_must_arrive_as_a_string_and_says_why() {
        let d = field("last", FieldType::Decimal);
        assert_eq!(
            d.coerce(&json!("64101.85")).expect("a string is right"),
            FieldValue::Decimal(Decimal::parse("64101.85").unwrap())
        );
        let e = d.coerce(&json!(64101.85)).expect_err("a number is refused");
        assert!(
            e.message.contains("STRING") && e.message.contains("float"),
            "the message has to name the fix, because this is the default \
             mistake in every language with JSON numbers: {}",
            e.message
        );
    }

    #[test]
    fn an_enum_field_refuses_a_value_outside_its_set() {
        let mut e = field("venue", FieldType::Enum);
        e.of = vec!["XCME".into(), "XNAS".into()];
        assert!(e.coerce(&json!("XCME")).is_ok());
        let err = e.coerce(&json!("kracken")).expect_err("not in the set");
        assert!(err.message.contains("kracken"));
    }

    /// Views are DERIVED, so a pane cannot be set to a chart for data with no
    /// numbers in it.
    #[test]
    fn the_offered_views_follow_from_the_shape() {
        let empty = Schema {
            version: 1,
            measurement: "m".into(),
            tags: vec![],
            fields: vec![field("s", FieldType::Text)],
            params: vec![],
            actions: vec![],
            retain: Retain::default(),
        };
        assert_eq!(
            empty.views(),
            vec![View::Grid, View::Json],
            "nothing to plot"
        );

        let one_number = Schema {
            fields: vec![field("n", FieldType::Float)],
            ..empty.clone()
        };
        let v = one_number.views();
        assert!(
            v.contains(&View::Gauge),
            "exactly one number is a gauge: {v:?}"
        );
        assert!(v.contains(&View::Sparkline));
        assert!(
            !v.contains(&View::Heatmap),
            "a heatmap needs two tags: {v:?}"
        );

        let two_numbers = Schema {
            fields: vec![field("a", FieldType::Float), field("b", FieldType::Integer)],
            ..empty.clone()
        };
        assert!(
            !two_numbers.views().contains(&View::Gauge),
            "two numbers is not a gauge — it would have to pick one silently"
        );

        let heat = Schema {
            tags: vec![TagSpec { id: "x".into() }, TagSpec { id: "y".into() }],
            fields: vec![field("n", FieldType::Float)],
            ..empty.clone()
        };
        assert!(heat.views().contains(&View::Heatmap));

        let doc = Schema {
            fields: vec![field("body", FieldType::Json)],
            ..empty
        };
        assert!(doc.views().contains(&View::Text));
    }

    /// The manifest is untrusted input — it comes from a process this codebase
    /// did not write.
    #[test]
    fn a_malformed_manifest_is_reported_rather_than_trusted() {
        let s = Schema {
            version: 1,
            measurement: "  ".into(),
            tags: vec![TagSpec { id: "a".into() }],
            fields: vec![
                // Collides with the tag: the grid would draw one column for two
                // different things.
                field("a", FieldType::Text),
                field("dup", FieldType::Integer),
                field("dup", FieldType::Integer),
                field("e", FieldType::Enum),
            ],
            params: vec![],
            actions: vec![],
            retain: Retain::default(),
        };
        let p = s.problems();
        assert!(p.iter().any(|m| m.contains("no name")), "{p:?}");
        assert!(
            p.iter().any(|m| m.contains("`a` is declared twice")),
            "{p:?}"
        );
        assert!(
            p.iter().any(|m| m.contains("`dup` is declared twice")),
            "{p:?}"
        );
        assert!(p.iter().any(|m| m.contains("enum with no values")), "{p:?}");
    }

    fn quote() -> Schema {
        let mut last = field("last", FieldType::Decimal);
        last.scale = Some(2);
        Schema {
            version: 1,
            measurement: "quote".into(),
            tags: vec![TagSpec {
                id: "symbol".into(),
            }],
            fields: vec![last, field("size", FieldType::Float)],
            params: vec![],
            actions: vec![],
            retain: Retain::default(),
        }
    }

    /// The documented point line, end to end.
    #[test]
    fn the_documented_point_decodes_against_its_schema() {
        let p = quote()
            .decode_point(&json!({
                "measurement":"quote",
                "tags":{"symbol":"BTC-USD"},
                "fields":{"last":"64101.85","size":0.5},
                "time":1785283200000000000i64
            }))
            .expect("the documented shape decodes");
        assert_eq!(p.series_key(), "quote,symbol=BTC-USD");
        assert_eq!(p.time, 1785283200000000000);
        assert_eq!(
            p.fields["last"],
            FieldValue::Decimal(Decimal::parse("64101.85").unwrap())
        );
    }

    /// Sparse points are normal; an undeclared field is not.
    #[test]
    fn a_point_may_omit_a_field_but_may_not_invent_one() {
        let s = quote();
        let sparse = s
            .decode_point(&json!({"tags":{"symbol":"X"},"fields":{"last":"1.00"}}))
            .expect("a point carries what it has");
        assert!(!sparse.fields.contains_key("size"));
        // The measurement defaults to the node's own, so a node emitting one
        // shape does not repeat itself on every line.
        assert_eq!(sparse.measurement, "quote");

        let e = s
            .decode_point(&json!({"fields":{"surprise":1}}))
            .expect_err("an undeclared field is refused");
        assert_eq!(e.path, "fields.surprise");
        assert!(
            e.message.contains("re-send the schema"),
            "the message says how to fix it: {}",
            e.message
        );
    }

    /// `1` and `"1"` stringify alike, so accepting both would merge two series.
    #[test]
    fn a_tag_must_be_a_string() {
        let e = quote()
            .decode_point(&json!({"tags":{"symbol":1}}))
            .expect_err("a numeric tag is refused");
        assert_eq!(e.path, "tags.symbol");
    }

    #[test]
    fn time_is_nanoseconds_with_rfc3339_accepted() {
        let s = quote();
        let nanos = |v: Value| s.decode_point(&json!({"time": v})).map(|p| p.time);
        assert_eq!(
            nanos(json!(1785283200000000000i64)).expect("nanos"),
            1785283200000000000
        );
        assert_eq!(
            nanos(json!("2026-07-29T00:00:00Z")).expect("rfc3339"),
            1785283200000000000
        );
        // Absent is 0, NOT "now" — inventing a clock reading here would make a
        // replayed capture silently become live data.
        assert_eq!(s.decode_point(&json!({})).expect("no time").time, 0);

        // A float seconds-since-epoch (`time.time()`) is named, not truncated:
        // truncating produces a timestamp that is plausible and wrong.
        let e = nanos(json!(1785283200.5)).expect_err("a float is refused");
        assert!(e.message.contains("NANOSECONDS"), "{}", e.message);
        assert!(nanos(json!("not a date")).is_err());
    }

    /// Both vocabularies are CLOSED: an unknown type name is refused at the
    /// door rather than reaching the form renderer, which could only respond by
    /// drawing nothing.
    #[test]
    fn an_unknown_type_name_is_refused() {
        assert!(serde_json::from_value::<FieldSpec>(json!({"id":"x","type":"blob"})).is_err());
        assert!(serde_json::from_value::<ParamSpec>(json!({"id":"x","type":"colour"})).is_err());
        // And the two vocabularies really are different lists.
        assert!(serde_json::from_value::<FieldSpec>(json!({"id":"x","type":"secret"})).is_err());
        assert!(serde_json::from_value::<ParamSpec>(json!({"id":"x","type":"timestamp"})).is_err());
        // `multi-enum` is kebab-case on the wire.
        let p: ParamSpec = serde_json::from_value(json!({"id":"x","type":"multi-enum","of":["a"]}))
            .expect("kebab-case");
        assert_eq!(p.ty, ParamType::MultiEnum);
    }
}
