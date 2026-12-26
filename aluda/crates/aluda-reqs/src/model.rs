//! The system structure: typed elements joined by typed relations.
//!
//! The metamodel is deliberately open: an element's `kind` is a free string
//! rather than a closed enum, because a fixed vocabulary is the thing most
//! likely to be wrong on day one, and widening one later breaks every stored
//! model. Validation reads `kind` and can be as strict as a project wants.
//!
//! What the model does enforce is referential integrity: a relation may not
//! name an element that does not exist, and an id may not be reused. Those
//! errors make every later query meaningless, so they are refused at
//! insertion rather than reported by the validator.

use std::collections::BTreeMap;
use std::fmt;

/// Free-form attributes of an element or a requirement, kept as the JSON
/// values the document holds.
pub type Attrs = BTreeMap<String, serde_json::Value>;

/// A structural violation the model refuses to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelError {
    /// An element with an empty id.
    EmptyId,
    /// An element with an empty kind.
    EmptyKind {
        /// The element's id.
        id: String,
    },
    /// A relation with an empty kind.
    EmptyRelationKind {
        /// The relation's source.
        source: String,
        /// The relation's target.
        target: String,
    },
    /// A second element with an id already in the model.
    DuplicateId(String),
    /// A relation naming an element the model does not hold.
    UnknownEndpoint {
        /// The relation's source.
        source: String,
        /// The relation's kind.
        kind: String,
        /// The relation's target.
        target: String,
        /// The endpoint that is missing.
        missing: String,
    },
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyId => f.write_str("element id must be non-empty"),
            Self::EmptyKind { id } => write!(f, "element '{id}' must have a kind"),
            Self::EmptyRelationKind { source, target } => {
                write!(f, "relation '{source}' -> '{target}' must have a kind")
            }
            Self::DuplicateId(id) => write!(f, "duplicate element id '{id}'"),
            Self::UnknownEndpoint {
                source,
                kind,
                target,
                missing,
            } => write!(
                f,
                "relation '{source}' -{kind}-> '{target}' names unknown element '{missing}'"
            ),
        }
    }
}

impl std::error::Error for ModelError {}

/// A node: a component, an interface, an actor, a function.
#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    id: String,
    kind: String,
    name: String,
    attrs: Attrs,
}

impl Element {
    /// An element. `id` and `kind` must be non-empty; `kind` is free text.
    ///
    /// # Errors
    ///
    /// [`ModelError::EmptyId`] or [`ModelError::EmptyKind`].
    pub fn new(
        id: impl Into<String>,
        kind: impl Into<String>,
        name: impl Into<String>,
        attrs: Attrs,
    ) -> Result<Self, ModelError> {
        let id = id.into();
        let kind = kind.into();
        if id.is_empty() {
            return Err(ModelError::EmptyId);
        }
        if kind.is_empty() {
            return Err(ModelError::EmptyKind { id });
        }
        Ok(Self {
            id,
            kind,
            name: name.into(),
            attrs,
        })
    }

    /// The element's id, unique in its model.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The element's kind, e.g. `component` or `test`.
    #[must_use]
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// A human-readable name, possibly empty.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Free-form attributes.
    #[must_use]
    pub fn attrs(&self) -> &Attrs {
        &self.attrs
    }
}

/// A directed edge between two elements, e.g. `contains` or `flows_to`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    source: String,
    kind: String,
    target: String,
}

impl Relation {
    /// The element the relation starts at.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The relation's kind.
    #[must_use]
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The element the relation ends at.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }
}

/// A set of elements and the relations between them, in insertion order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model {
    elements: Vec<Element>,
    relations: Vec<Relation>,
}

impl Model {
    /// An empty model.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `element`. A duplicate id is an error, not an overwrite:
    /// silently replacing would make the order of a merge significant.
    ///
    /// # Errors
    ///
    /// [`ModelError::DuplicateId`], with the model unchanged.
    pub fn add(&mut self, element: Element) -> Result<(), ModelError> {
        if self.contains(element.id()) {
            return Err(ModelError::DuplicateId(element.id));
        }
        self.elements.push(element);
        Ok(())
    }

    /// Relates two existing elements. A dangling endpoint is refused here
    /// rather than reported later, because a relation to a missing element
    /// makes every traversal through it wrong.
    ///
    /// # Errors
    ///
    /// [`ModelError::EmptyRelationKind`] or [`ModelError::UnknownEndpoint`],
    /// with the model unchanged.
    pub fn relate(
        &mut self,
        source: impl Into<String>,
        kind: impl Into<String>,
        target: impl Into<String>,
    ) -> Result<(), ModelError> {
        let source = source.into();
        let kind = kind.into();
        let target = target.into();
        for endpoint in [&source, &target] {
            if !self.contains(endpoint) {
                return Err(ModelError::UnknownEndpoint {
                    missing: endpoint.clone(),
                    source: source.clone(),
                    kind,
                    target: target.clone(),
                });
            }
        }
        if kind.is_empty() {
            return Err(ModelError::EmptyRelationKind { source, target });
        }
        self.relations.push(Relation {
            source,
            kind,
            target,
        });
        Ok(())
    }

    /// Whether an element with this id is in the model.
    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.elements.iter().any(|e| e.id == id)
    }

    /// The number of elements.
    #[must_use]
    pub fn len(&self) -> usize {
        self.elements.len()
    }

    /// Whether the model holds no element.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    /// Every element, in insertion order.
    #[must_use]
    pub fn elements(&self) -> &[Element] {
        &self.elements
    }

    /// Every relation, in insertion order.
    #[must_use]
    pub fn relations(&self) -> &[Relation] {
        &self.relations
    }

    /// The element with this id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Element> {
        self.elements.iter().find(|e| e.id == id)
    }

    /// The elements of one kind, in insertion order.
    pub fn of_kind<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.elements.iter().filter(move |e| e.kind == kind)
    }

    /// The relations leaving `id`, of `kind` when given.
    pub fn outgoing<'a>(
        &'a self,
        id: &'a str,
        kind: Option<&'a str>,
    ) -> impl Iterator<Item = &'a Relation> + 'a {
        self.relations
            .iter()
            .filter(move |r| r.source == id && kind.is_none_or(|k| r.kind == k))
    }

    /// The relations arriving at `id`, of `kind` when given.
    pub fn incoming<'a>(
        &'a self,
        id: &'a str,
        kind: Option<&'a str>,
    ) -> impl Iterator<Item = &'a Relation> + 'a {
        self.relations
            .iter()
            .filter(move |r| r.target == id && kind.is_none_or(|k| r.kind == k))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn el(id: &str, kind: &str) -> Element {
        Element::new(id, kind, "", Attrs::new()).unwrap()
    }

    /// AL-REQ-01: a duplicate id is refused, not an overwrite.
    #[test]
    fn a_duplicate_element_id_is_refused_not_overwritten() {
        let mut model = Model::new();
        model
            .add(Element::new("c1", "component", "Sensor", Attrs::new()).unwrap())
            .unwrap();
        let err = model
            .add(Element::new("c1", "component", "Other", Attrs::new()).unwrap())
            .unwrap_err();
        assert_eq!(err.to_string(), "duplicate element id 'c1'");
        assert_eq!(model.get("c1").unwrap().name(), "Sensor");
    }

    /// AL-REQ-02: a relation's endpoints must exist.
    #[test]
    fn a_relation_endpoint_must_exist() {
        let mut model = Model::new();
        model.add(el("c1", "component")).unwrap();
        let err = model.relate("c1", "flows_to", "c2").unwrap_err();
        assert!(err.to_string().contains("unknown element 'c2'"), "{err}");
        assert!(model.relations().is_empty());
    }

    #[test]
    fn an_element_needs_an_id_and_a_kind() {
        assert_eq!(
            Element::new("", "component", "", Attrs::new()),
            Err(ModelError::EmptyId)
        );
        assert!(matches!(
            Element::new("c1", "", "", Attrs::new()),
            Err(ModelError::EmptyKind { .. })
        ));
    }

    #[test]
    fn a_relation_needs_a_kind() {
        let mut model = Model::new();
        model.add(el("a", "component")).unwrap();
        model.add(el("b", "component")).unwrap();
        assert!(matches!(
            model.relate("a", "", "b"),
            Err(ModelError::EmptyRelationKind { .. })
        ));
    }

    #[test]
    fn queries_are_insertion_ordered_and_filterable() {
        let mut model = Model::new();
        model.add(el("a", "component")).unwrap();
        model.add(el("b", "interface")).unwrap();
        model.add(el("c", "component")).unwrap();
        model.relate("a", "contains", "b").unwrap();
        model.relate("a", "flows_to", "c").unwrap();

        let ids: Vec<_> = model.elements().iter().map(Element::id).collect();
        assert_eq!(ids, ["a", "b", "c"]);
        let comps: Vec<_> = model.of_kind("component").map(Element::id).collect();
        assert_eq!(comps, ["a", "c"]);
        let out: Vec<_> = model.outgoing("a", None).map(Relation::target).collect();
        assert_eq!(out, ["b", "c"]);
        let contains: Vec<_> = model
            .outgoing("a", Some("contains"))
            .map(Relation::target)
            .collect();
        assert_eq!(contains, ["b"]);
        let into_c: Vec<_> = model.incoming("c", None).map(Relation::source).collect();
        assert_eq!(into_c, ["a"]);
        assert_eq!(model.len(), 3);
        assert!(!model.is_empty());
    }
}
