//! Requirements, and the trace links that connect them to the model.
//!
//! A trace link is an explicit claim ("this element satisfies that
//! requirement"), never an inference: nothing here derives satisfaction from
//! naming or containment, because a model that guesses at satisfaction hides
//! exactly the gap the discipline exists to expose.
//!
//! Requirements form a tree through `parent`, so a high-level requirement can
//! be covered by its children, which [`crate::validate`] treats as its own,
//! weaker kind of coverage.

use std::fmt;

use crate::model::Attrs;

/// A requirement-set violation refused at insertion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequirementError {
    /// A requirement with an empty id.
    EmptyId,
    /// A requirement with no text.
    EmptyText {
        /// The requirement's id.
        id: String,
    },
    /// A requirement naming itself as its parent.
    OwnParent {
        /// The requirement's id.
        id: String,
    },
    /// A second requirement with an id already in the set.
    DuplicateId(String),
    /// A trace to a requirement nobody wrote.
    UnknownRequirement(String),
    /// A trace kind other than `satisfies`, `verifies` or `refines`.
    UnknownTraceKind(String),
}

impl fmt::Display for RequirementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyId => f.write_str("requirement id must be non-empty"),
            Self::EmptyText { id } => write!(f, "requirement '{id}' must have text"),
            Self::OwnParent { id } => write!(f, "requirement '{id}' is its own parent"),
            Self::DuplicateId(id) => write!(f, "duplicate requirement id '{id}'"),
            Self::UnknownRequirement(id) => write!(f, "unknown requirement '{id}'"),
            Self::UnknownTraceKind(kind) => write!(
                f,
                "'{kind}' is not a trace kind (satisfies, verifies or refines)"
            ),
        }
    }
}

impl std::error::Error for RequirementError {}

/// The kinds of claim a trace link can make.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TraceKind {
    /// A model element implements the requirement.
    Satisfies,
    /// A test or analysis demonstrates the requirement holds.
    Verifies,
    /// One requirement makes another more specific.
    Refines,
}

impl TraceKind {
    /// The kind as the document spells it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Satisfies => "satisfies",
            Self::Verifies => "verifies",
            Self::Refines => "refines",
        }
    }
}

impl std::str::FromStr for TraceKind {
    type Err = RequirementError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "satisfies" => Ok(Self::Satisfies),
            "verifies" => Ok(Self::Verifies),
            "refines" => Ok(Self::Refines),
            other => Err(RequirementError::UnknownTraceKind(other.to_owned())),
        }
    }
}

/// One requirement.
#[derive(Debug, Clone, PartialEq)]
pub struct Requirement {
    id: String,
    text: String,
    parent: Option<String>,
    attrs: Attrs,
}

impl Requirement {
    /// A requirement. `id` and `text` must be non-empty, and a requirement
    /// may not be its own parent.
    ///
    /// # Errors
    ///
    /// [`RequirementError::EmptyId`], [`RequirementError::EmptyText`] or
    /// [`RequirementError::OwnParent`].
    pub fn new(
        id: impl Into<String>,
        text: impl Into<String>,
        parent: Option<String>,
        attrs: Attrs,
    ) -> Result<Self, RequirementError> {
        let id = id.into();
        let text = text.into();
        if id.is_empty() {
            return Err(RequirementError::EmptyId);
        }
        if text.is_empty() {
            return Err(RequirementError::EmptyText { id });
        }
        if parent.as_deref() == Some(id.as_str()) {
            return Err(RequirementError::OwnParent { id });
        }
        Ok(Self {
            id,
            text,
            parent,
            attrs,
        })
    }

    /// The requirement's id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// What the requirement says.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The requirement this one refines in the hierarchy, if any.
    #[must_use]
    pub fn parent(&self) -> Option<&str> {
        self.parent.as_deref()
    }

    /// Free-form attributes.
    #[must_use]
    pub fn attrs(&self) -> &Attrs {
        &self.attrs
    }
}

/// A claim linking a model element (or another requirement) to a requirement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trace {
    source: String,
    kind: TraceKind,
    requirement: String,
}

impl Trace {
    /// The element (or, for `refines`, the requirement) making the claim.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// What the claim is.
    #[must_use]
    pub fn kind(&self) -> TraceKind {
        self.kind
    }

    /// The requirement the claim is about.
    #[must_use]
    pub fn requirement(&self) -> &str {
        &self.requirement
    }
}

/// The requirements, their hierarchy, and the trace links into a model.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RequirementSet {
    requirements: Vec<Requirement>,
    traces: Vec<Trace>,
}

impl RequirementSet {
    /// An empty set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `requirement`; a duplicate id is refused.
    ///
    /// # Errors
    ///
    /// [`RequirementError::DuplicateId`], with the set unchanged.
    pub fn add(&mut self, requirement: Requirement) -> Result<(), RequirementError> {
        if self.contains(requirement.id()) {
            return Err(RequirementError::DuplicateId(requirement.id));
        }
        self.requirements.push(requirement);
        Ok(())
    }

    /// Records a claim. The requirement end must exist: a link to a
    /// requirement nobody wrote is a typo that would inflate coverage. The
    /// source end is checked against the model by [`crate::validate`],
    /// because a requirement set is useful before any model exists.
    ///
    /// # Errors
    ///
    /// [`RequirementError::UnknownRequirement`], with the set unchanged.
    pub fn trace(
        &mut self,
        source: impl Into<String>,
        kind: TraceKind,
        requirement: impl Into<String>,
    ) -> Result<(), RequirementError> {
        let requirement = requirement.into();
        if !self.contains(&requirement) {
            return Err(RequirementError::UnknownRequirement(requirement));
        }
        self.traces.push(Trace {
            source: source.into(),
            kind,
            requirement,
        });
        Ok(())
    }

    /// Whether a requirement with this id is in the set.
    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.requirements.iter().any(|r| r.id == id)
    }

    /// The number of requirements.
    #[must_use]
    pub fn len(&self) -> usize {
        self.requirements.len()
    }

    /// Whether the set holds no requirement.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.requirements.is_empty()
    }

    /// Every requirement, in insertion order.
    #[must_use]
    pub fn requirements(&self) -> &[Requirement] {
        &self.requirements
    }

    /// Every trace link, in insertion order.
    #[must_use]
    pub fn traces(&self) -> &[Trace] {
        &self.traces
    }

    /// The requirement with this id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Requirement> {
        self.requirements.iter().find(|r| r.id == id)
    }

    /// The requirements whose parent is `id`.
    pub fn children<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Requirement> + 'a {
        self.requirements
            .iter()
            .filter(move |r| r.parent.as_deref() == Some(id))
    }

    /// The trace links to `id`, of `kind` when given.
    pub fn traces_to<'a>(
        &'a self,
        id: &'a str,
        kind: Option<TraceKind>,
    ) -> impl Iterator<Item = &'a Trace> + 'a {
        self.traces
            .iter()
            .filter(move |t| t.requirement == id && kind.is_none_or(|k| t.kind == k))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn req(id: &str, parent: Option<&str>) -> Requirement {
        Requirement::new(id, "text", parent.map(str::to_owned), Attrs::new()).unwrap()
    }

    /// AL-REQ-03: a trace to a requirement nobody wrote is refused.
    #[test]
    fn a_trace_to_an_unknown_requirement_is_refused() {
        let mut reqs = RequirementSet::new();
        reqs.add(req("R1", None)).unwrap();
        assert_eq!(
            reqs.trace("c1", TraceKind::Satisfies, "R9"),
            Err(RequirementError::UnknownRequirement("R9".into()))
        );
        assert!(reqs.traces().is_empty());
    }

    #[test]
    fn a_requirement_is_not_its_own_parent_and_needs_text() {
        assert_eq!(
            Requirement::new("R1", "t", Some("R1".into()), Attrs::new()),
            Err(RequirementError::OwnParent { id: "R1".into() })
        );
        assert_eq!(
            Requirement::new("R1", "", None, Attrs::new()),
            Err(RequirementError::EmptyText { id: "R1".into() })
        );
        assert_eq!(
            Requirement::new("", "t", None, Attrs::new()),
            Err(RequirementError::EmptyId)
        );
    }

    #[test]
    fn a_duplicate_requirement_id_is_refused() {
        let mut reqs = RequirementSet::new();
        reqs.add(req("R1", None)).unwrap();
        assert_eq!(
            reqs.add(req("R1", None)),
            Err(RequirementError::DuplicateId("R1".into()))
        );
        assert_eq!(reqs.len(), 1);
    }

    #[test]
    fn trace_kinds_round_trip_through_their_spelling() {
        for kind in [
            TraceKind::Satisfies,
            TraceKind::Verifies,
            TraceKind::Refines,
        ] {
            assert_eq!(kind.as_str().parse::<TraceKind>(), Ok(kind));
        }
        assert!("implements".parse::<TraceKind>().is_err());
    }

    #[test]
    fn children_and_traces_are_filterable() {
        let mut reqs = RequirementSet::new();
        reqs.add(req("R1", None)).unwrap();
        reqs.add(req("R1.1", Some("R1"))).unwrap();
        reqs.trace("c1", TraceKind::Satisfies, "R1.1").unwrap();
        reqs.trace("t1", TraceKind::Verifies, "R1.1").unwrap();
        let kids: Vec<_> = reqs.children("R1").map(Requirement::id).collect();
        assert_eq!(kids, ["R1.1"]);
        assert_eq!(reqs.traces_to("R1.1", None).count(), 2);
        assert_eq!(reqs.traces_to("R1.1", Some(TraceKind::Verifies)).count(), 1);
        assert_eq!(reqs.get("R1.1").and_then(Requirement::parent), Some("R1"));
        assert!(!reqs.is_empty());
    }
}
