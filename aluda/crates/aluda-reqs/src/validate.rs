//! The consistency questions worth asking of a model and its requirements.
//!
//! Every check here reports rather than refuses. The structural errors that
//! make a model meaningless (duplicate ids, dangling relation endpoints) are
//! already refused at insertion; what is left is what a project needs to see
//! and then decide about.

use std::collections::BTreeSet;

use crate::findings::{Finding, Severity, sort_findings};
use crate::model::Model;
use crate::requirements::{RequirementSet, TraceKind};

/// Every finding, errors first, then by code and subject.
///
/// - `dangling-trace` (error): a trace whose source names no element (or,
///   for `refines`, no requirement). It is a false claim, not a gap: it looks
///   like coverage in any count that does not check the endpoint.
/// - `unknown-parent` (error): a parent nobody wrote breaks the hierarchy
///   the coverage roll-up walks.
/// - `unsatisfied` and `unverified` (warnings): a leaf requirement must be
///   satisfied and verified directly; a parent may be covered by its
///   children, so it is reported only when it has no children.
/// - `untraced-element` (warning): an element tracing to no requirement is
///   unjustified scope, the mirror of an unsatisfied requirement.
#[must_use]
pub fn validate(model: &Model, requirements: &RequirementSet) -> Vec<Finding> {
    let mut findings = Vec::new();

    for trace in requirements.traces() {
        if trace.kind() == TraceKind::Refines {
            if !requirements.contains(trace.source()) {
                findings.push(Finding::new(
                    Severity::Error,
                    "dangling-trace",
                    trace.source(),
                    format!(
                        "refines '{}' but is not a known requirement",
                        trace.requirement()
                    ),
                ));
            }
        } else if !model.contains(trace.source()) {
            findings.push(Finding::new(
                Severity::Error,
                "dangling-trace",
                trace.source(),
                format!(
                    "{} '{}' but is not a known model element",
                    trace.kind().as_str(),
                    trace.requirement()
                ),
            ));
        }
    }

    for requirement in requirements.requirements() {
        if let Some(parent) = requirement.parent()
            && !requirements.contains(parent)
        {
            findings.push(Finding::new(
                Severity::Error,
                "unknown-parent",
                requirement.id(),
                format!("parent '{parent}' does not exist"),
            ));
        }
    }

    for requirement in requirements.requirements() {
        let id = requirement.id();
        let has_children = requirements.children(id).next().is_some();
        if has_children {
            continue;
        }
        if requirements
            .traces_to(id, Some(TraceKind::Satisfies))
            .next()
            .is_none()
        {
            findings.push(Finding::new(
                Severity::Warning,
                "unsatisfied",
                id,
                "no element satisfies it and it has no children to inherit from".to_owned(),
            ));
        }
        if requirements
            .traces_to(id, Some(TraceKind::Verifies))
            .next()
            .is_none()
        {
            findings.push(Finding::new(
                Severity::Warning,
                "unverified",
                id,
                "nothing verifies it".to_owned(),
            ));
        }
    }

    let traced: BTreeSet<&str> = requirements.traces().iter().map(|t| t.source()).collect();
    for element in model.elements() {
        if !traced.contains(element.id()) {
            findings.push(Finding::new(
                Severity::Warning,
                "untraced-element",
                element.id(),
                format!("{} satisfies no requirement", element.kind()),
            ));
        }
    }

    sort_findings(&mut findings);
    findings
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use crate::model::{Attrs, Element};
    use crate::requirements::Requirement;

    fn codes(findings: &[Finding]) -> BTreeSet<(Severity, &'static str, String)> {
        findings
            .iter()
            .map(|f| (f.severity, f.code, f.subject.clone()))
            .collect()
    }

    fn el(model: &mut Model, id: &str, kind: &str) {
        model
            .add(Element::new(id, kind, "", Attrs::new()).unwrap())
            .unwrap();
    }

    fn req(reqs: &mut RequirementSet, id: &str, text: &str, parent: Option<&str>) {
        reqs.add(Requirement::new(id, text, parent.map(str::to_owned), Attrs::new()).unwrap())
            .unwrap();
    }

    #[test]
    fn a_clean_model_has_no_findings() {
        let mut model = Model::new();
        el(&mut model, "c1", "component");
        el(&mut model, "t1", "test");
        let mut reqs = RequirementSet::new();
        req(&mut reqs, "R1", "The system shall do the thing.", None);
        reqs.trace("c1", TraceKind::Satisfies, "R1").unwrap();
        reqs.trace("t1", TraceKind::Verifies, "R1").unwrap();
        assert_eq!(validate(&model, &reqs), []);
    }

    /// AL-REQ-04: an incomplete model warns, it does not error.
    #[test]
    fn unsatisfied_and_unverified_are_warnings_not_errors() {
        let mut reqs = RequirementSet::new();
        req(&mut reqs, "R1", "Nobody built this.", None);
        let findings = validate(&Model::new(), &reqs);
        assert_eq!(
            codes(&findings),
            BTreeSet::from([
                (Severity::Warning, "unsatisfied", "R1".to_owned()),
                (Severity::Warning, "unverified", "R1".to_owned()),
            ])
        );
    }

    /// AL-REQ-05: a parent with satisfied children is covered by them.
    #[test]
    fn a_parent_is_covered_by_its_children() {
        let mut model = Model::new();
        el(&mut model, "c1", "component");
        el(&mut model, "t1", "test");
        let mut reqs = RequirementSet::new();
        req(&mut reqs, "R1", "High level.", None);
        req(&mut reqs, "R1.1", "Specific.", Some("R1"));
        reqs.trace("c1", TraceKind::Satisfies, "R1.1").unwrap();
        reqs.trace("t1", TraceKind::Verifies, "R1.1").unwrap();
        assert!(validate(&model, &reqs).iter().all(|f| f.subject != "R1"));
    }

    /// AL-REQ-06: a trace from an element nobody defined is an error.
    #[test]
    fn a_trace_from_an_unknown_element_is_an_error() {
        let mut reqs = RequirementSet::new();
        req(&mut reqs, "R1", "Something.", None);
        reqs.trace("ghost", TraceKind::Satisfies, "R1").unwrap();
        reqs.trace("nobody", TraceKind::Refines, "R1").unwrap();
        let found = codes(&validate(&Model::new(), &reqs));
        assert!(found.contains(&(Severity::Error, "dangling-trace", "ghost".to_owned())));
        assert!(found.contains(&(Severity::Error, "dangling-trace", "nobody".to_owned())));
    }

    #[test]
    fn a_refinement_from_a_known_requirement_is_not_dangling() {
        let mut reqs = RequirementSet::new();
        req(&mut reqs, "R1", "General.", None);
        req(&mut reqs, "R2", "Narrower.", None);
        reqs.trace("R2", TraceKind::Refines, "R1").unwrap();
        assert!(
            validate(&Model::new(), &reqs)
                .iter()
                .all(|f| f.code != "dangling-trace")
        );
    }

    #[test]
    fn an_untraced_element_is_reported() {
        let mut model = Model::new();
        el(&mut model, "orphan", "component");
        let findings = validate(&model, &RequirementSet::new());
        assert!(codes(&findings).contains(&(
            Severity::Warning,
            "untraced-element",
            "orphan".to_owned()
        )));
        assert_eq!(
            findings.first().map(|f| f.message.as_str()),
            Some("component satisfies no requirement")
        );
    }

    #[test]
    fn an_unknown_parent_is_an_error() {
        let mut reqs = RequirementSet::new();
        req(&mut reqs, "R1", "Child of nothing.", Some("R0"));
        assert!(codes(&validate(&Model::new(), &reqs)).contains(&(
            Severity::Error,
            "unknown-parent",
            "R1".to_owned()
        )));
    }

    /// AL-REQ-07: findings come out in one order, errors first.
    #[test]
    fn findings_are_deterministically_ordered_errors_first() {
        let mut model = Model::new();
        for id in ["z", "a", "m"] {
            el(&mut model, id, "component");
        }
        let mut reqs = RequirementSet::new();
        req(&mut reqs, "R2", "two", None);
        req(&mut reqs, "R1", "one", Some("R0"));
        let first: Vec<String> = validate(&model, &reqs)
            .iter()
            .map(ToString::to_string)
            .collect();
        let second: Vec<String> = validate(&model, &reqs)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(first, second);
        let severities: Vec<Severity> =
            validate(&model, &reqs).iter().map(|f| f.severity).collect();
        let mut sorted = severities.clone();
        sorted.sort();
        assert_eq!(severities, sorted);
        assert_eq!(severities.first(), Some(&Severity::Error));
        let untraced: Vec<String> = validate(&model, &reqs)
            .into_iter()
            .filter(|f| f.code == "untraced-element")
            .map(|f| f.subject)
            .collect();
        assert_eq!(untraced, ["a", "m", "z"]);
    }
}
