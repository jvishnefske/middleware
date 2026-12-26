//! A small model-based systems engineering core: a typed element/relation
//! model, requirement traceability, and the consistency checks worth running
//! over the pair.
//!
//! This is the Rust port of the requirements core of `model-based`
//! (`jvishnefske/rust_embedded_project_helper`, Python): `model.py`,
//! `requirements.py`, `findings.py`, `validate.py`, `io.py` and the `mbse`
//! command, which is `aluda reqs` here. The document format is unchanged, so
//! a model written for `mbse` loads here and reports the same findings.
//!
//! - [`Model`]: typed [`Element`]s joined by typed [`Relation`]s. An
//!   element's `kind` is free text on purpose: a fixed metamodel is the thing
//!   most likely to be wrong on day one. What the model does enforce is
//!   referential integrity, refused at insertion ([`ModelError`]).
//! - [`RequirementSet`]: [`Requirement`]s, their hierarchy through `parent`,
//!   and [`Trace`] links, each an explicit claim, never an inference.
//! - [`validate`]: the checks that report rather than refuse, as sorted
//!   [`Finding`]s.
//! - [`loads`], [`dumps`], [`load`]: one JSON document holding both halves,
//!   read only from below a root directory.
//! - [`run`]: the `aluda reqs` command, as a function a test can call.

#![forbid(unsafe_code)]

mod document;
mod findings;
mod model;
mod requirements;
mod validate;

pub use document::{DocumentError, LoadError, dumps, load, loads};
pub use findings::{Finding, Severity, sort_findings};
pub use model::{Element, Model, ModelError, Relation};
pub use requirements::{Requirement, RequirementError, RequirementSet, Trace, TraceKind};
pub use validate::validate;

use std::path::Path;

/// What `aluda reqs` prints and the exit status it ends with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// One line per finding, then a blank line and the summary.
    pub stdout: String,
    /// The reason a document could not be read, when it could not.
    pub stderr: String,
    /// 0: no errors (and, with `strict`, no warnings). 1: errors, or
    /// warnings under `strict`. 2: the document could not be read or loaded.
    pub code: u8,
}

/// Validates the document at `path` (below `root`) and reports its findings.
///
/// A warning alone does not fail by default, because an incomplete model is
/// the normal state of a system under design; `strict` makes it fail. An
/// unreadable document (code 2) is distinguishable from a failing one (1).
#[must_use]
pub fn run(path: &Path, root: &Path, strict: bool) -> Report {
    let (model, requirements) = match load(path, root) {
        Ok(loaded) => loaded,
        Err(err) => {
            return Report {
                stdout: String::new(),
                stderr: format!("error: {err}\n"),
                code: 2,
            };
        }
    };
    let findings = validate(&model, &requirements);
    let mut stdout = String::new();
    for finding in &findings {
        stdout.push_str(&finding.to_string());
        stdout.push('\n');
    }
    let errors = findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .count();
    let warnings = findings.len() - errors;
    stdout.push_str(&format!(
        "\n{} elements, {} requirements: {errors} error(s), {warnings} warning(s)\n",
        model.len(),
        requirements.len()
    ));
    let code = if errors > 0 || (strict && warnings > 0) {
        1
    } else {
        0
    };
    Report {
        stdout,
        stderr: String::new(),
        code,
    }
}
