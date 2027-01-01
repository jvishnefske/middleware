//! The parts of the schema that say what a component *does*: equations,
//! contracts, sample times, port ranges, and the scenario values that go
//! with them.
//!
//! Everything here is an addition within schema version 1. A model without
//! these keys parses exactly as it did before.
//!
//! ```toml
//! functions = ["wrap(a) = atan2(sin(a), cos(a))"]
//!
//! [[components]]
//! name = "controller"
//! kind = "controller"
//! sample_ms = 10
//! params  = [{ name = "kp", value = 0.8, range = [0.1, 2.0] }]
//! inputs  = [{ name = "speed", unit = "m/s", range = [-5, 5] }]
//! outputs = [{ name = "duty", range = [-1, 1], safe = 0 }]
//! equations = '''
//! err  = 2 - speed
//! duty = clamp(kp * err, -1, 1)
//! '''
//! requires = ["abs(speed) <= 5"]
//! ensures  = ["abs(duty) <= 1"]
//!
//! [[scenarios]]
//! name = "step"
//! t_end_s = 5.0
//! inputs = { setpoint.target = 2.0 }
//! expect = ["abs(plant.speed - 2) < 0.1"]
//! ```
//!
//! This crate keeps the expressions as text with the place they came from
//! ([`SourceText`]); `aluda-ir` reads them.

use core::ops::Range;

use serde::{Deserialize, Serialize};
use toml_edit::{Item, TableLike, Value};

use crate::{Diag, as_f64, parse_f64_array};

/// A piece of text inside the model and where it starts in the source.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SourceText {
    pub text: String,
    /// The string's own span in the source, quotes included.
    #[serde(default)]
    pub span: Option<Range<usize>>,
    /// Byte offset of `text` in the source, when the source holds it
    /// literally. A string with escapes does not, and then a position
    /// inside it is reported as the whole string.
    #[serde(default)]
    pub offset: Option<usize>,
}

impl SourceText {
    fn new(text: &str, span: Option<Range<usize>>) -> Self {
        Self {
            text: text.to_owned(),
            span,
            offset: None,
        }
    }

    /// Where the bytes `inner` of the text are in the model source.
    #[must_use]
    pub fn locate(&self, inner: &Range<usize>) -> Option<Range<usize>> {
        match self.offset {
            Some(at) if inner.end <= self.text.len() => Some(at + inner.start..at + inner.end),
            _ => self.span.clone(),
        }
    }

    /// Finds the text inside its own span of `src`.
    pub(crate) fn anchor(&mut self, src: &str) {
        let Some(span) = self.span.clone() else {
            return;
        };
        self.offset = src
            .get(span.clone())
            .and_then(|raw| raw.find(&self.text))
            .map(|at| span.start + at);
    }
}

/// A scenario's value for one port that no connection drives (or that a
/// `source` component offers): `component.port = value`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputValue {
    /// Dotted `component.port`.
    pub path: String,
    pub value: f64,
    /// Where the value is in the source.
    #[serde(default)]
    pub span: Option<Range<usize>>,
}

/// An array of strings under `key`, each with its place.
pub(crate) fn texts(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    key: &str,
    ctx: &str,
    fallback: &Range<usize>,
) -> Vec<SourceText> {
    let Some((_, item)) = t.get_key_value(key) else {
        return Vec::new();
    };
    let Some(array) = item.as_array() else {
        diags.push(Diag::error(
            "type-error",
            item.span().or_else(|| Some(fallback.clone())),
            format!("`{key}` in {ctx} must be an array of strings"),
        ));
        return Vec::new();
    };
    let mut out = Vec::new();
    for v in array {
        match v {
            Value::String(s) => out.push(SourceText::new(s.value(), v.span())),
            other => diags.push(Diag::error(
                "type-error",
                other.span().or_else(|| Some(fallback.clone())),
                format!("each entry of `{key}` in {ctx} must be a string"),
            )),
        }
    }
    out
}

/// A string under `key`, with its place.
pub(crate) fn text(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    key: &str,
    ctx: &str,
) -> Option<SourceText> {
    let (_, item) = t.get_key_value(key)?;
    if let Some(s) = item.as_str() {
        return Some(SourceText::new(s, item.span()));
    }
    diags.push(Diag::error(
        "type-error",
        item.span(),
        format!("`{key}` in {ctx} must be a string"),
    ));
    None
}

/// `range = [lo, hi]`: two ordinary numbers in order.
pub(crate) fn range(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    ctx: &str,
    fallback: &Range<usize>,
) -> Option<(f64, f64)> {
    let (_, item) = t.get_key_value("range")?;
    let values = parse_f64_array(diags, item, &format!("{ctx} `range`"), fallback)?;
    match values[..] {
        [lo, hi] if lo.is_finite() && hi.is_finite() && lo <= hi => Some((lo, hi)),
        _ => {
            diags.push(Diag::error(
                "range",
                item.span().or_else(|| Some(fallback.clone())),
                format!("{ctx} `range` is two numbers, the smaller first: [lo, hi]"),
            ));
            None
        }
    }
}

/// A number or a bool (1 or 0) under `key`.
pub(crate) fn number(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    key: &str,
    ctx: &str,
) -> Option<f64> {
    let (_, item) = t.get_key_value(key)?;
    let value = scalar(item).filter(|v| v.is_finite());
    if value.is_none() {
        diags.push(Diag::error(
            "type-error",
            item.span(),
            format!("`{key}` in {ctx} must be an ordinary number"),
        ));
    }
    value
}

fn scalar(item: &Item) -> Option<f64> {
    as_f64(item).or_else(|| item.as_bool().map(|b| if b { 1.0 } else { 0.0 }))
}

/// A sample time in milliseconds: whole, because the plant is integrated
/// in steps of one millisecond and the node schedules in milliseconds.
pub(crate) fn sample_ms(diags: &mut Vec<Diag>, t: &dyn TableLike, ctx: &str) -> Option<u32> {
    let (_, item) = t.get_key_value("sample_ms")?;
    let whole = item
        .as_integer()
        .or_else(|| {
            item.as_float()
                .filter(|v| v.fract() == 0.0 && (1.0..=3.6e6).contains(v))
                .map(|v| v as i64)
        })
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| (1..=3_600_000).contains(v));
    if whole.is_none() {
        diags.push(Diag::error(
            "sample-time",
            item.span(),
            format!("`sample_ms` in {ctx} is a whole number of milliseconds, 1 to 3600000"),
        ));
    }
    whole
}

/// `type = "bool"` or `type = "real"`.
pub(crate) fn is_bool(diags: &mut Vec<Diag>, t: &dyn TableLike, ctx: &str) -> bool {
    let Some((_, item)) = t.get_key_value("type") else {
        return false;
    };
    match item.as_str() {
        Some("bool") => true,
        Some("real") => false,
        _ => {
            diags.push(Diag::error(
                "type-error",
                item.span(),
                format!("`type` in {ctx} is \"real\" or \"bool\""),
            ));
            false
        }
    }
}

/// A scenario's `inputs = { component.port = value }`, which TOML reads as
/// a table of tables.
pub(crate) fn inputs(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    fallback: &Range<usize>,
) -> Vec<InputValue> {
    let Some((_, item)) = t.get_key_value("inputs") else {
        return Vec::new();
    };
    let shape = |diags: &mut Vec<Diag>, span: Option<Range<usize>>| {
        diags.push(Diag::error(
            "scenario-input",
            span.or_else(|| Some(fallback.clone())),
            "scenario `inputs` are written `{ component.port = number }`".to_owned(),
        ));
    };
    let Some(components) = item.as_table_like() else {
        shape(diags, item.span());
        return Vec::new();
    };
    let mut out = Vec::new();
    for (component, ports) in components.iter() {
        let Some(ports) = ports.as_table_like() else {
            shape(diags, ports.span());
            continue;
        };
        for (port, value) in ports.iter() {
            match scalar(value).filter(|v| v.is_finite()) {
                Some(v) => out.push(InputValue {
                    path: format!("{component}.{port}"),
                    value: v,
                    span: value.span(),
                }),
                None => shape(diags, value.span()),
            }
        }
    }
    out
}
