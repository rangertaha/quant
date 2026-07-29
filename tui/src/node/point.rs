//! The point: measurement, tags, fields, time.
//!
//! Every payload that crosses the bus is one of these. The model is InfluxDB's
//! and deliberately not ours — the engine's kernel already orchestrates plugins
//! over one InfluxDB Event, so adopting it ends a second truth rather than
//! starting one.
//!
//! Two things here carry their weight and are worth reading before changing
//! anything:
//!
//! **Row identity is derived, never invented.** The series key — measurement
//! plus tags in sorted order — *is* the row key. Nobody assigns one. That
//! retires the largest bug class in this codebase's notes ("the cursor is a
//! row, not a position"; "a record with no `id` keyed every such row the same,
//! and two of them were one row as far as the grid could tell"). `tags` is a
//! [`BTreeMap`] rather than a `HashMap` so the sortedness is structural: there
//! is no order to get wrong, and two points with the same tags cannot produce
//! two different keys.
//!
//! **Money is not an f64.** InfluxDB's field model has f64/i64/bool/string and
//! no decimal, and adopting that naively re-imports the exact defect the engine
//! carries as backlog task #36. So [`Decimal`] is a first-class field value,
//! carried on the wire as a string, compared and sorted exactly, and never
//! rounded for display.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// An exact decimal, carried as text and never converted to a float.
///
/// The wire form is a string precisely so a price survives the trip: `0.1` is
/// not representable in binary floating point, and the engine already has a
/// breaking migration queued (task #36) for having learned that the expensive
/// way. Comparison is digit-by-digit, so it is exact at any magnitude and any
/// scale — there is no mantissa to overflow and no rounding to argue about.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Decimal {
    /// Canonical text: an optional `-`, then digits, then optionally `.` and
    /// more digits. No leading `+`, no exponent, no leading zeros beyond one,
    /// no trailing `.`. Canonicalised on construction so equality is string
    /// equality and `Hash` agrees with `Eq`.
    raw: String,
}

/// Why a decimal string was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecimalError(pub String);

impl std::fmt::Display for DecimalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "not a decimal: {}", self.0)
    }
}

impl std::error::Error for DecimalError {}

impl Decimal {
    /// Parse and canonicalise.
    ///
    /// Refuses exponents on purpose. `1e-7` is a float's spelling of a number,
    /// and accepting it would mean either carrying a form that cannot be
    /// compared digitwise or expanding it — which is a rounding decision this
    /// type exists to avoid making silently.
    pub fn parse(s: &str) -> Result<Decimal, DecimalError> {
        let t = s.trim();
        if t.is_empty() {
            return Err(DecimalError(s.to_string()));
        }
        let (neg, digits) = match t.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, t),
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return Err(DecimalError(s.to_string()));
        }
        let mut parts = digits.split('.');
        let int = parts.next().unwrap_or("");
        let frac = parts.next().unwrap_or("");
        // At most one `.`, and digits on at least one side of it.
        if parts.next().is_some() || (int.is_empty() && frac.is_empty()) {
            return Err(DecimalError(s.to_string()));
        }

        let int_trimmed = int.trim_start_matches('0');
        let frac_trimmed = frac.trim_end_matches('0');
        let int_c = if int_trimmed.is_empty() {
            "0"
        } else {
            int_trimmed
        };

        let mut raw = String::new();
        // `-0` is zero. Carrying the sign would make `Decimal::parse("-0.0")`
        // and `Decimal::parse("0")` compare equal under `cmp` but differ under
        // `Eq`, which is exactly the kind of disagreement that makes a sorted
        // grid drop a row.
        let is_zero = int_c == "0" && frac_trimmed.is_empty();
        if neg && !is_zero {
            raw.push('-');
        }
        raw.push_str(int_c);
        if !frac_trimmed.is_empty() {
            raw.push('.');
            raw.push_str(frac_trimmed);
        }
        Ok(Decimal { raw })
    }

    /// The canonical text, which is what goes back on the wire.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Digits after the point. The *declared* scale in a schema may be larger;
    /// this is what this value actually carries.
    pub fn scale(&self) -> usize {
        self.raw.split_once('.').map_or(0, |(_, f)| f.len())
    }

    fn is_negative(&self) -> bool {
        self.raw.starts_with('-')
    }

    /// `(integer digits, fraction digits)`, sign stripped.
    fn parts(&self) -> (&str, &str) {
        let unsigned = self.raw.strip_prefix('-').unwrap_or(&self.raw);
        match unsigned.split_once('.') {
            Some((i, f)) => (i, f),
            None => (unsigned, ""),
        }
    }
}

impl std::fmt::Display for Decimal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.raw)
    }
}

impl TryFrom<String> for Decimal {
    type Error = DecimalError;
    fn try_from(s: String) -> Result<Decimal, DecimalError> {
        Decimal::parse(&s)
    }
}

impl From<Decimal> for String {
    fn from(d: Decimal) -> String {
        d.raw
    }
}

impl Ord for Decimal {
    /// Exact, by digits. Never through `f64`, which is the whole point of the
    /// type: sorting a price column through a float is how two distinct prices
    /// compare equal.
    fn cmp(&self, other: &Decimal) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self.is_negative(), other.is_negative()) {
            (false, true) => return Ordering::Greater,
            (true, false) => return Ordering::Less,
            _ => {}
        }
        let (ai, af) = self.parts();
        let (bi, bf) = other.parts();
        // Longer integer part is larger in magnitude — both are canonical, so
        // neither has leading zeros and length alone decides.
        let mag = ai
            .len()
            .cmp(&bi.len())
            .then_with(|| ai.cmp(bi))
            .then_with(|| {
                // Compare fractions positionally, treating a missing digit as
                // zero: `0.5` against `0.45` is 5-vs-4 at the first place, not
                // a string compare of "5" against "45".
                let n = af.len().max(bf.len());
                for k in 0..n {
                    let a = af.as_bytes().get(k).copied().unwrap_or(b'0');
                    let b = bf.as_bytes().get(k).copied().unwrap_or(b'0');
                    match a.cmp(&b) {
                        Ordering::Equal => continue,
                        o => return o,
                    }
                }
                Ordering::Equal
            });
        // Among negatives the ordering flips: -9 is less than -1.
        if self.is_negative() {
            mag.reverse()
        } else {
            mag
        }
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Decimal) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// A typed field value, after coercion against the schema's declared type.
///
/// The grid compares and sorts THESE, never their renderings. That is the rule
/// `architecture.md` used to defend by convention ("rules compare values, not
/// renderings") and it is structural here: a field arrives as a number, so
/// nothing has to parse `+2.10%` back into one.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldValue {
    Text(String),
    Integer(i64),
    Float(f64),
    Decimal(Decimal),
    Bool(bool),
    /// Epoch nanoseconds, like [`Point::time`].
    Timestamp(i64),
    /// Nanoseconds.
    Duration(i64),
    /// One of a declared set. Carried apart from `Text` so a view can offer the
    /// set — a filter on an enum is a picker, on text it is a box.
    Enum(String),
    /// A document. Not everything is a time series: entity records, config
    /// blobs and errors are documents, and giving them a field type rather than
    /// a second envelope keeps one registry and one set of renderers.
    Json(Value),
}

impl FieldValue {
    /// Is this a number a chart could plot? Decides which views a schema can
    /// offer, so it is asked of the TYPE in `schema`, not usually of a value.
    pub fn is_numeric(&self) -> bool {
        matches!(
            self,
            FieldValue::Integer(_) | FieldValue::Float(_) | FieldValue::Decimal(_)
        )
    }
}

impl PartialOrd for FieldValue {
    /// Within a column every value shares the schema's declared type, so the
    /// same-variant arms are the ones that run. The cross-variant case returns
    /// `None` rather than inventing an order: two values of different types are
    /// not comparable, and a sort that pretended otherwise would reorder rows
    /// by something the operator cannot see.
    fn partial_cmp(&self, other: &FieldValue) -> Option<std::cmp::Ordering> {
        use FieldValue as V;
        match (self, other) {
            (V::Text(a), V::Text(b)) | (V::Enum(a), V::Enum(b)) => Some(a.cmp(b)),
            (V::Integer(a), V::Integer(b))
            | (V::Timestamp(a), V::Timestamp(b))
            | (V::Duration(a), V::Duration(b)) => Some(a.cmp(b)),
            // `total_cmp`, so a NaN sorts to one end instead of making the
            // comparator inconsistent and the sort order undefined.
            (V::Float(a), V::Float(b)) => Some(a.total_cmp(b)),
            (V::Decimal(a), V::Decimal(b)) => Some(a.cmp(b)),
            (V::Bool(a), V::Bool(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }
}

impl std::fmt::Display for FieldValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FieldValue::Text(s) | FieldValue::Enum(s) => f.write_str(s),
            FieldValue::Integer(n) | FieldValue::Timestamp(n) | FieldValue::Duration(n) => {
                write!(f, "{n}")
            }
            FieldValue::Float(x) => write!(f, "{x}"),
            FieldValue::Decimal(d) => f.write_str(d.as_str()),
            FieldValue::Bool(b) => write!(f, "{b}"),
            FieldValue::Json(v) => write!(f, "{v}"),
        }
    }
}

/// One observation: what it is about, which series it belongs to, and when.
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    /// What is being measured — `quote`, `order`, `perf`. Half of the topic.
    pub measurement: String,
    /// Low-cardinality identity. **A `BTreeMap` on purpose**: sorted order is
    /// what makes [`series_key`](Point::series_key) canonical, and making it
    /// structural means no caller can produce a second key for one row by
    /// building the tags in a different order.
    pub tags: BTreeMap<String, String>,
    /// The values, coerced against the schema's declared types.
    pub fields: BTreeMap<String, FieldValue>,
    /// Epoch nanoseconds. Line-protocol native, so no parse cost on the hot
    /// path; RFC3339 is accepted on input and converted at the edge.
    pub time: i64,
}

impl Point {
    /// The stable row key: measurement plus tags, in sorted order.
    ///
    /// **This is the only row identity there is.** Nothing assigns an `id`, so
    /// nothing can forget to, and two points about the same thing cannot land
    /// as two rows.
    ///
    /// Separators are escaped rather than trusted. A tag value containing a
    /// comma or an `=` would otherwise be able to spell another row's key —
    /// `{"a": "x,b=y"}` and `{"a": "x", "b": "y"}` produce the same string
    /// unescaped, which is a row collision an operator could not diagnose. This
    /// codebase has already fixed one escaping bug of exactly this shape (a raw
    /// newline in an InfluxDB key), so the cost of getting it wrong is known.
    pub fn series_key(&self) -> String {
        let mut out = String::with_capacity(self.measurement.len() + 16 * self.tags.len());
        escape_into(&mut out, &self.measurement);
        for (k, v) in &self.tags {
            out.push(',');
            escape_into(&mut out, k);
            out.push('=');
            escape_into(&mut out, v);
        }
        out
    }

    /// The topic this point belongs to: `<node>.<measurement>`.
    ///
    /// Ownership is answerable from the topic alone, so two nodes emitting the
    /// same measurement cannot collide and "who produced this row" never
    /// depends on a field somebody remembered to set.
    pub fn topic(&self, node: &str) -> String {
        format!("{node}.{}", self.measurement)
    }
}

/// Escape the series-key separators, and the whitespace that would let a key
/// span lines in a log or a file.
fn escape_into(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            ',' | '=' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(s: &str) -> Decimal {
        Decimal::parse(s).expect("a decimal")
    }

    #[test]
    fn a_decimal_is_canonical_so_equality_and_hashing_agree() {
        assert_eq!(dec("1.50"), dec("1.5"));
        assert_eq!(dec("01.5"), dec("1.5"));
        assert_eq!(dec("0.50"), dec(".5"));
        assert_eq!(dec("5."), dec("5"));
        // `-0` is zero, with no sign kept — a signed zero would compare equal
        // under `cmp` and unequal under `Eq`, which is how a sorted grid drops
        // a row.
        assert_eq!(dec("-0.00"), dec("0"));
        assert_eq!(dec("-0").as_str(), "0");
    }

    #[test]
    fn a_decimal_refuses_what_it_cannot_compare_exactly() {
        for bad in [
            "", "  ", "1e-7", "1.2.3", "+1", "abc", "1,5", ".", "-", "0x10",
        ] {
            assert!(
                Decimal::parse(bad).is_err(),
                "`{bad}` was accepted, and nothing downstream can compare it"
            );
        }
    }

    /// Sorting is the operation that matters, and it is where a float would
    /// silently be wrong.
    #[test]
    fn decimals_sort_exactly_at_any_scale_and_magnitude() {
        let mut v = [
            dec("0.45"),
            dec("-1"),
            dec("0.5"),
            dec("10"),
            dec("2"),
            dec("-9.5"),
            dec("0"),
            dec("0.1"),
        ];
        v.sort();
        let got: Vec<&str> = v.iter().map(Decimal::as_str).collect();
        assert_eq!(
            got,
            ["-9.5", "-1", "0", "0.1", "0.45", "0.5", "2", "10"],
            "negatives ascend toward zero, and 0.5 > 0.45 by PLACE not by length"
        );

        // The case a lexical compare gets wrong: more digits is not larger.
        assert!(dec("0.5") > dec("0.45"));
        // The case a float gets wrong: these differ, and `0.1 + 0.2 == 0.3` is
        // false in binary floating point.
        assert_ne!(dec("0.30000000000000004"), dec("0.3"));
        assert!(dec("0.30000000000000004") > dec("0.3"));
        // Magnitude beyond anything f64 or i128 holds exactly.
        assert!(dec("123456789012345678901234567890.5") > dec("123456789012345678901234567890.4"));
    }

    #[test]
    fn a_decimal_round_trips_through_json_as_a_string() {
        let d = dec("64101.85");
        let j = serde_json::to_string(&d).expect("serialises");
        assert_eq!(j, "\"64101.85\"", "a string on the wire, never a number");
        assert_eq!(serde_json::from_str::<Decimal>(&j).expect("parses"), d);
        // A JSON *number* is refused: accepting one would mean the value had
        // already been through an f64 before this type ever saw it.
        assert!(serde_json::from_str::<Decimal>("64101.85").is_err());
    }

    fn point(tags: &[(&str, &str)]) -> Point {
        Point {
            measurement: "quote".into(),
            tags: tags
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            fields: BTreeMap::new(),
            time: 0,
        }
    }

    /// The key is DERIVED, so the same row cannot arrive under two identities.
    #[test]
    fn the_series_key_does_not_depend_on_tag_order() {
        let a = point(&[("symbol", "BTC-USD"), ("venue", "XCME")]);
        let b = point(&[("venue", "XCME"), ("symbol", "BTC-USD")]);
        assert_eq!(a.series_key(), b.series_key());
        assert_eq!(a.series_key(), "quote,symbol=BTC-USD,venue=XCME");
    }

    /// A tag value must not be able to spell another row's key.
    #[test]
    fn separators_in_a_tag_cannot_forge_another_rows_key() {
        let forged = point(&[("a", "x,b=y")]);
        let real = point(&[("a", "x"), ("b", "y")]);
        assert_ne!(
            forged.series_key(),
            real.series_key(),
            "unescaped, these two collide and the grid shows one row for two things"
        );
        // And a newline cannot break the key across lines in a log or a file —
        // the shape of an escaping bug this codebase has already fixed once.
        let multiline = point(&[("a", "x\ny")]);
        assert!(!multiline.series_key().contains('\n'));
    }

    #[test]
    fn a_topic_names_the_node_that_produced_it() {
        assert_eq!(point(&[]).topic("gen"), "gen.quote");
        // Two nodes emitting the same measurement stay distinct.
        assert_ne!(point(&[]).topic("gen"), point(&[]).topic("news"));
    }

    /// Sorting a column of mixed types must not silently invent an order.
    #[test]
    fn values_of_different_types_are_not_comparable() {
        use FieldValue as V;
        assert_eq!(
            V::Integer(1).partial_cmp(&V::Text("1".into())),
            None,
            "an integer and a string have no order between them"
        );
        assert!(V::Integer(1) < V::Integer(2));
        assert!(V::Decimal(dec("0.5")) > V::Decimal(dec("0.45")));
        // NaN does not make the comparator inconsistent.
        assert!(V::Float(f64::NAN).partial_cmp(&V::Float(1.0)).is_some());
    }
}
