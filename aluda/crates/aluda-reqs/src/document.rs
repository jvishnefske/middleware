//! Loading a model and its requirements from one JSON document.
//!
//! One file holds both, because a model and the requirements it satisfies
//! are only meaningful together:
//!
//! ```json
//! {
//!   "elements":     [{"id": "..", "kind": "..", "name": "?", "attrs": {}}],
//!   "relations":    [{"source": "..", "kind": "..", "target": ".."}],
//!   "requirements": [{"id": "..", "text": "..", "parent": null, "attrs": {}}],
//!   "traces":       [{"source": "..", "kind": "satisfies", "requirement": ".."}]
//! }
//! ```
//!
//! Every key is optional and defaults to an empty array. Load order is
//! fixed: elements before relations (a relation checks both endpoints), and
//! requirements before traces (a trace checks the requirement end).

use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::model::{Attrs, Element, Model, ModelError};
use crate::requirements::{Requirement, RequirementError, RequirementSet, TraceKind};

/// A document of the wrong shape: not JSON, a missing key, a number where a
/// name goes, an array where an object goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentError(String);

impl fmt::Display for DocumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DocumentError {}

/// Why a document did not load.
#[derive(Debug)]
pub enum LoadError {
    /// The document's shape is wrong.
    Document(DocumentError),
    /// The model refused an element or relation.
    Model(ModelError),
    /// The requirement set refused a requirement or trace.
    Requirement(RequirementError),
    /// The path resolves outside the directory it may come from.
    OutsideRoot {
        /// The path as given.
        path: PathBuf,
        /// The resolved root.
        root: PathBuf,
    },
    /// The file could not be resolved or read.
    Io {
        /// The path as given.
        path: PathBuf,
        /// What went wrong.
        source: std::io::Error,
    },
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Document(e) => e.fmt(f),
            Self::Model(e) => e.fmt(f),
            Self::Requirement(e) => e.fmt(f),
            Self::OutsideRoot { path, root } => {
                write!(f, "'{}' is outside {}", path.display(), root.display())
            }
            Self::Io { path, source } => write!(f, "cannot read {}: {source}", path.display()),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<DocumentError> for LoadError {
    fn from(e: DocumentError) -> Self {
        Self::Document(e)
    }
}

impl From<ModelError> for LoadError {
    fn from(e: ModelError) -> Self {
        Self::Model(e)
    }
}

impl From<RequirementError> for LoadError {
    fn from(e: RequirementError) -> Self {
        Self::Requirement(e)
    }
}

fn shape(message: String) -> DocumentError {
    DocumentError(message)
}

/// The objects under `key`, or the reason they are not a list of objects.
fn records<'a>(
    doc: &'a Map<String, Value>,
    key: &str,
) -> Result<Vec<&'a Map<String, Value>>, DocumentError> {
    match doc.get(key) {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                item.as_object()
                    .ok_or_else(|| shape(format!("{key}[{index}] must be a JSON object")))
            })
            .collect(),
        Some(_) => Err(shape(format!("'{key}' must be a JSON array"))),
    }
}

/// A string field; missing is an error unless there is a default.
fn text(
    raw: &Map<String, Value>,
    at: &str,
    key: &str,
    default: Option<&str>,
) -> Result<String, DocumentError> {
    match raw.get(key) {
        None => default
            .map(str::to_owned)
            .ok_or_else(|| shape(format!("{at} has no '{key}'"))),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(shape(format!("{at}.{key} must be a string"))),
    }
}

fn attrs(raw: &Map<String, Value>, at: &str) -> Result<Attrs, DocumentError> {
    match raw.get("attrs") {
        None => Ok(Attrs::new()),
        Some(Value::Object(map)) => Ok(map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
        Some(_) => Err(shape(format!("{at}.attrs must be a JSON object"))),
    }
}

/// Parses a model document.
///
/// # Errors
///
/// [`LoadError`] for a document of the wrong shape or one the model or the
/// requirement set refuses. Every refusal is an error value: nothing in a
/// document makes this panic.
pub fn loads(src: &str) -> Result<(Model, RequirementSet), LoadError> {
    let doc: Value = serde_json::from_str(src)
        .map_err(|e| shape(format!("model document is not valid JSON: {e}")))?;
    let Value::Object(doc) = doc else {
        return Err(shape("model document must be a JSON object".to_owned()).into());
    };

    let mut model = Model::new();
    for (index, raw) in records(&doc, "elements")?.into_iter().enumerate() {
        let at = format!("elements[{index}]");
        model.add(Element::new(
            text(raw, &at, "id", None)?,
            text(raw, &at, "kind", None)?,
            text(raw, &at, "name", Some(""))?,
            attrs(raw, &at)?,
        )?)?;
    }
    for (index, raw) in records(&doc, "relations")?.into_iter().enumerate() {
        let at = format!("relations[{index}]");
        model.relate(
            text(raw, &at, "source", None)?,
            text(raw, &at, "kind", None)?,
            text(raw, &at, "target", None)?,
        )?;
    }

    let mut requirements = RequirementSet::new();
    for (index, raw) in records(&doc, "requirements")?.into_iter().enumerate() {
        let at = format!("requirements[{index}]");
        let parent = match raw.get("parent") {
            None | Some(Value::Null) => None,
            Some(Value::String(p)) => Some(p.clone()),
            Some(_) => return Err(shape(format!("{at}.parent must be a string or null")).into()),
        };
        requirements.add(Requirement::new(
            text(raw, &at, "id", None)?,
            text(raw, &at, "text", None)?,
            parent,
            attrs(raw, &at)?,
        )?)?;
    }
    for (index, raw) in records(&doc, "traces")?.into_iter().enumerate() {
        let at = format!("traces[{index}]");
        let kind: TraceKind = text(raw, &at, "kind", None)?.parse()?;
        requirements.trace(
            text(raw, &at, "source", None)?,
            kind,
            text(raw, &at, "requirement", None)?,
        )?;
    }

    Ok((model, requirements))
}

fn attrs_value(attrs: &Attrs) -> Value {
    Value::Object(attrs.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
}

fn object(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// Serialises back to the same schema: `loads(&dumps(..))` gives the same
/// model, and dumping that again gives the same text.
#[must_use]
pub fn dumps(model: &Model, requirements: &RequirementSet) -> String {
    let doc = object(vec![
        (
            "elements",
            Value::Array(
                model
                    .elements()
                    .iter()
                    .map(|e| {
                        object(vec![
                            ("id", e.id().into()),
                            ("kind", e.kind().into()),
                            ("name", e.name().into()),
                            ("attrs", attrs_value(e.attrs())),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "relations",
            Value::Array(
                model
                    .relations()
                    .iter()
                    .map(|r| {
                        object(vec![
                            ("source", r.source().into()),
                            ("kind", r.kind().into()),
                            ("target", r.target().into()),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "requirements",
            Value::Array(
                requirements
                    .requirements()
                    .iter()
                    .map(|r| {
                        object(vec![
                            ("id", r.id().into()),
                            ("text", r.text().into()),
                            ("parent", r.parent().map_or(Value::Null, Value::from)),
                            ("attrs", attrs_value(r.attrs())),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "traces",
            Value::Array(
                requirements
                    .traces()
                    .iter()
                    .map(|t| {
                        object(vec![
                            ("source", t.source().into()),
                            ("kind", t.kind().as_str().into()),
                            ("requirement", t.requirement().into()),
                        ])
                    })
                    .collect(),
            ),
        ),
    ]);
    let mut out = serde_json::to_string_pretty(&doc).unwrap_or_default();
    out.push('\n');
    out
}

/// Reads a model document from a file below `root`.
///
/// A relative `path` is taken relative to `root`. Both are resolved first
/// (symlinks followed, `..` collapsed), and the check is on whole leading
/// path components, so neither `../../etc/passwd`, nor a link out of the
/// tree, nor a sibling sharing a prefix (`/srv/ab/x` is not below
/// `/srv/a`) is opened.
///
/// # Errors
///
/// [`LoadError::OutsideRoot`] for a path that resolves outside `root`,
/// [`LoadError::Io`] for one that cannot be resolved or read, and whatever
/// [`loads`] returns for its contents.
pub fn load(path: &Path, root: &Path) -> Result<(Model, RequirementSet), LoadError> {
    let io = |source| LoadError::Io {
        path: path.to_path_buf(),
        source,
    };
    let base = root.canonicalize().map_err(io)?;
    let target = base.join(path).canonicalize().map_err(io)?;
    if !target.starts_with(&base) || target == base {
        return Err(LoadError::OutsideRoot {
            path: path.to_path_buf(),
            root: base,
        });
    }
    let src = std::fs::read_to_string(&target).map_err(io)?;
    loads(&src)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    const DOC: &str = r#"{
      "elements": [
        {"id": "c1", "kind": "component", "name": "Sensor"},
        {"id": "t1", "kind": "test"}
      ],
      "relations": [{"source": "c1", "kind": "flows_to", "target": "t1"}],
      "requirements": [{"id": "R1", "text": "The system shall sense."}],
      "traces": [
        {"source": "c1", "kind": "satisfies", "requirement": "R1"},
        {"source": "t1", "kind": "verifies", "requirement": "R1"}
      ]
    }"#;

    /// AL-REQ-08: a document survives a round trip, and the second dump
    /// is byte-identical to the first.
    #[test]
    fn a_document_round_trips_to_the_same_text() {
        let (model, reqs) = loads(DOC).unwrap();
        let once = dumps(&model, &reqs);
        let (again_model, again_reqs) = loads(&once).unwrap();
        assert_eq!(again_model, model);
        assert_eq!(again_reqs, reqs);
        assert_eq!(dumps(&again_model, &again_reqs), once);
        assert_eq!(again_reqs.traces()[0].kind(), TraceKind::Satisfies);
    }

    fn err(src: &str) -> String {
        loads(src).unwrap_err().to_string()
    }

    #[test]
    fn a_document_of_the_wrong_shape_is_an_error_value() {
        assert!(err("[]").contains("must be a JSON object"));
        assert!(err("{").contains("not valid JSON"));
        assert_eq!(
            err(r#"{"elements": {}}"#),
            "'elements' must be a JSON array"
        );
        assert_eq!(
            err(r#"{"elements": [1]}"#),
            "elements[0] must be a JSON object"
        );
        assert_eq!(
            err(r#"{"elements": [{"kind": "c"}]}"#),
            "elements[0] has no 'id'"
        );
        assert_eq!(
            err(r#"{"elements": [{"id": 3, "kind": "c"}]}"#),
            "elements[0].id must be a string"
        );
        assert_eq!(
            err(r#"{"elements": [{"id": "a", "kind": "c", "attrs": []}]}"#),
            "elements[0].attrs must be a JSON object"
        );
        assert_eq!(
            err(r#"{"requirements": [{"id": "R1", "text": "t", "parent": 1}]}"#),
            "requirements[0].parent must be a string or null"
        );
        assert!(
            err(r#"{"requirements": [{"id": "R1", "text": "t"}], "traces": [{"source": "a", "kind": "owns", "requirement": "R1"}]}"#)
                .contains("not a trace kind")
        );
    }

    #[test]
    fn structural_refusals_surface_from_loading() {
        assert_eq!(
            err(r#"{"elements": [{"id": "a", "kind": "c"}, {"id": "a", "kind": "c"}]}"#),
            "duplicate element id 'a'"
        );
        assert!(
            err(r#"{"relations": [{"source": "a", "kind": "k", "target": "b"}]}"#)
                .contains("unknown element 'a'")
        );
        assert_eq!(
            err(r#"{"traces": [{"source": "a", "kind": "satisfies", "requirement": "R1"}]}"#),
            "unknown requirement 'R1'"
        );
    }

    #[test]
    fn a_deeply_nested_document_is_refused_not_a_crash() {
        let deep = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
        assert!(err(&deep).contains("not valid JSON"));
    }

    #[test]
    fn missing_keys_are_empty() {
        let (model, reqs) = loads("{}").unwrap();
        assert!(model.is_empty());
        assert!(reqs.is_empty());
    }
}
