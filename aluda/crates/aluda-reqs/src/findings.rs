//! The one finding type the checks report.
//!
//! Severity is a two-value scale on purpose. `ERROR` means some claim in the
//! model is false; `WARNING` means the model is coherent but incomplete,
//! which is the normal state of a system under design and must not fail a
//! build by default.

use std::fmt;

/// How bad a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// Some claim in the model is false.
    Error,
    /// The model is coherent but incomplete.
    Warning,
}

impl Severity {
    /// The severity as reports spell it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warning => "WARNING",
        }
    }
}

/// One thing a check found, about one subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// How bad it is.
    pub severity: Severity,
    /// A stable, machine-readable code, e.g. `unsatisfied`.
    pub code: &'static str,
    /// The id of the element or requirement it is about.
    pub subject: String,
    /// What is wrong, for a person.
    pub message: String,
}

impl Finding {
    pub(crate) fn new(
        severity: Severity,
        code: &'static str,
        subject: &str,
        message: String,
    ) -> Self {
        Self {
            severity,
            code,
            subject: subject.to_owned(),
            message,
        }
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {}: {}: {}",
            self.severity.as_str(),
            self.code,
            self.subject,
            self.message
        )
    }
}

/// Sorts errors first, then by code and subject, keeping the relative order
/// of findings that tie. Deterministic, so two runs over the same input
/// produce identical, diffable output.
pub fn sort_findings(findings: &mut [Finding]) {
    findings.sort_by(|a, b| {
        (a.severity, a.code, a.subject.as_str()).cmp(&(b.severity, b.code, b.subject.as_str()))
    });
}
