//! Deploying to a **fleet**: one deploy path, a selection of nodes, and
//! the evidence coming back from each member.
//!
//! # The selection is an explicit node-id list, and why
//!
//! A fleet view would list the enrolled nodes and let an operator pick
//! from them. There is no enumeration a tool in this repository can call:
//! `mw-wsgw` holds exactly one node id (`MW_WSGW_NODE`) and has no list
//! frame, the admin server issues certificates and keeps no queryable
//! registry of what it issued, and `mwctl scout` — the one real
//! enumeration, a wildcard query on `@mw/node/*/sys/info` — scouts with
//! `zenoh::Config::default()` and keeps only `tcp/` locators, so it
//! cannot run on a mutual-TLS mesh at all. `docs/fleet-rung.md` §12.1
//! records that with file and line, and names the two things that would
//! unblock it.
//!
//! So a selection here is **what the operator typed**: an ordered,
//! duplicate-free list of node ids, each validated as 16 lowercase hex
//! digits before anything is dialled. That is a real capability — a fleet
//! deploy of a signed image to twelve nodes, with twelve evidence records
//! back — and it is honest about the one thing it is not: discovery.
//!
//! # One deploy path, many nodes
//!
//! Nothing about the deploy is forked per member. [`FleetMember`] is the
//! seam, and the production implementation is [`RemoteFleet`], which
//! calls `crate::deploy_remote` once per node with only `node_id` and the
//! evidence tag changed. The `mwctl` argv a member runs therefore differs
//! from its neighbour's in exactly one token — the value after `--node` —
//! which `one_deploy_path_serves_a_fleet_differing_only_in_the_node_token`
//! pins, in the same spirit as `c5_argv_is_unchanged`.
//!
//! # A failure is a member's, not the fleet's
//!
//! [`deploy_fleet`] attempts **every** member and reports each one's own
//! outcome. Stopping at the first failure would leave the rest in an
//! unknown state, which is worse than a mixed report: an operator needs to
//! know which nodes took the image, not which node failed first. The
//! fleet's own verdict is the conjunction, so a mixed run fails.
//!
//! # Confirmation
//!
//! A multi-node deploy asks for confirmation of **the member count**, not
//! a bare `--yes`: [`Confirmation`] carries the number the operator saw,
//! and [`deploy_fleet`] refuses before touching a single node if it does
//! not match the selection. An edited node list therefore invalidates a
//! stale confirmation instead of silently deploying to a different fleet.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::HilError;
use crate::link::CtlLink;

/// An explicit, ordered, duplicate-free selection of node ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    ids: Vec<String>,
}

impl Selection {
    /// Builds a selection from what the operator typed: each element may
    /// itself be a comma-separated list, so both `--node a --node b` and
    /// `--node a,b` arrive here.
    ///
    /// Order is the operator's, and preserved: a fleet report read beside
    /// the command that produced it should list its members in the same
    /// order. A repeated id is dropped rather than deployed to twice —
    /// a second signed commit of the same image is a replay the node
    /// refuses (`docs/fleet-rung.md` §6.1).
    ///
    /// # Errors
    ///
    /// [`HilError::BadNodeId`] for anything that is not 16 lowercase hex
    /// digits, and [`HilError::EmptySelection`] when nothing is left.
    /// Both before any connection is attempted, like the rest of the C6
    /// preflight.
    pub fn parse<S: AsRef<str>>(specs: &[S]) -> Result<Self, HilError> {
        let mut ids: Vec<String> = Vec::new();
        for spec in specs {
            for raw in spec.as_ref().split(',') {
                let id = raw.trim();
                if id.is_empty() {
                    continue;
                }
                crate::mesh::check_node_id(id)?;
                if !ids.iter().any(|seen| seen == id) {
                    ids.push(id.to_owned());
                }
            }
        }
        if ids.is_empty() {
            return Err(HilError::EmptySelection);
        }
        Ok(Selection { ids })
    }

    /// The selected node ids, in the operator's order.
    #[must_use]
    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    /// How many nodes are selected.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether the selection is empty. It never is — [`Selection::parse`]
    /// refuses one — but clippy asks for the method beside `len`.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

/// The member count the operator confirmed (module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Confirmation {
    /// How many members the operator said they were deploying to.
    pub members: usize,
}

impl Confirmation {
    /// A confirmation for `members` nodes.
    #[must_use]
    pub fn of(members: usize) -> Self {
        Confirmation { members }
    }
}

/// What one member's deploy produced, as the fleet report records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberEvidence {
    /// The node id **the node itself reported**, beside the one that was
    /// asked for.
    pub node_id_reported: String,
    /// The wasm ABI the node reported.
    pub abi_version: u32,
    /// The digest the node reported for the image it is bound to, when it
    /// served `sys/payload/binding` at all. `None` is the common case on a
    /// node whose `MW_GATEWAY_SYS_ALLOW` does not list that key, and it
    /// stays `None` rather than being filled from the local file.
    pub payload_sha256_confirmed: Option<String>,
    /// Whether that member's own run passed its tolerance profile.
    pub verdict_pass: bool,
    /// Where that member's evidence record was written.
    pub evidence_path: PathBuf,
}

/// One member's place in the fleet report.
#[derive(Debug, Clone)]
pub struct MemberOutcome {
    /// The node id that was asked for.
    pub node_id: String,
    /// Its evidence, or the diagnosed failure as the operator would see
    /// it. The text is kept rather than the error, because a report is
    /// written after every member has been attempted and the errors are
    /// not all the same type of problem.
    pub result: Result<MemberEvidence, String>,
}

impl MemberOutcome {
    /// Whether this member took the image and passed its run.
    #[must_use]
    pub fn pass(&self) -> bool {
        self.result.as_ref().is_ok_and(|e| e.verdict_pass)
    }
}

/// Everything one fleet deploy produced.
#[derive(Debug, Clone)]
pub struct FleetReport {
    /// The rung each member was deployed at.
    pub rung: &'static str,
    /// The scenario every member ran.
    pub scenario: String,
    /// Per-member outcomes, in the selection's order.
    pub members: Vec<MemberOutcome>,
}

impl FleetReport {
    /// The fleet's verdict: every member took the image and passed.
    ///
    /// A conjunction, deliberately. "Eleven of twelve" is not a pass, and
    /// the per-member rows are there so that the one is nameable.
    #[must_use]
    pub fn pass(&self) -> bool {
        !self.members.is_empty() && self.members.iter().all(MemberOutcome::pass)
    }

    /// The members that did not pass, with their reasons.
    #[must_use]
    pub fn failures(&self) -> Vec<&MemberOutcome> {
        self.members.iter().filter(|m| !m.pass()).collect()
    }

    /// The fleet roll-up record: one row per member, with each member's
    /// own reported facts.
    ///
    /// This is the "evidence comes back from the fleet" half. It records
    /// nothing the members did not say: an absent digest stays `null` with
    /// the reason beside it, and the asked-for and reported node ids are
    /// both kept so that a mismatch is visible rather than collapsed.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let members: Vec<Value> = self
            .members
            .iter()
            .map(|m| match &m.result {
                Ok(e) => json!({
                    "node_id_asked": m.node_id,
                    "node_id_reported": e.node_id_reported,
                    "abi_version": e.abi_version,
                    "payload_sha256_confirmed": e.payload_sha256_confirmed,
                    "digest_absent_because": e.payload_sha256_confirmed.as_ref().map_or(
                        Value::String(
                            "a node serves sys/payload/binding only when its \
                             MW_GATEWAY_SYS_ALLOW lists the key".into(),
                        ),
                        |_| Value::Null,
                    ),
                    "verdict": if e.verdict_pass { "pass" } else { "fail" },
                    "evidence": e.evidence_path.display().to_string(),
                }),
                Err(why) => json!({
                    "node_id_asked": m.node_id,
                    "verdict": "not deployed",
                    "error": why,
                }),
            })
            .collect();
        json!({
            "record": "aluda fleet deploy",
            "rung": self.rung,
            "test_case": self.scenario,
            "selection": {
                "kind": "explicit node-id list",
                "why": "no enumeration a tool in this repository can call exists; see \
                        docs/fleet-rung.md §12.1",
                "members": self.members.iter().map(|m| m.node_id.clone()).collect::<Vec<_>>(),
            },
            "members": members,
            "overall": if self.pass() { "pass" } else { "fail" },
        })
    }
}

/// One member's deploy, as a seam.
///
/// A trait rather than an enum, unlike [`CtlLink`]: here the two
/// implementations really do differ in behaviour — one opens a mesh
/// session per node and the other is a test's script — and the fleet
/// logic (order, confirmation, per-member isolation, the roll-up) is what
/// needs to be testable without a router.
pub trait FleetMember {
    /// Deploys to `node_id` and runs the scenario against it.
    ///
    /// # Errors
    ///
    /// Any [`HilError`]; the caller keeps it as that member's reason and
    /// carries on to the next.
    fn deploy_and_run(&mut self, node_id: &str) -> Result<MemberEvidence, HilError>;

    /// The rung members are deployed at.
    fn rung(&self) -> &'static str;

    /// The scenario every member runs.
    fn scenario(&self) -> &str;
}

/// Deploys to every member of `selection` and reports each one.
///
/// `confirm` must name the selection's own member count (module docs); a
/// mismatch refuses before any node is touched.
///
/// # Errors
///
/// [`HilError::Unconfirmed`] when the confirmation does not match the
/// selection. A member's own failure is **not** an error here: it is that
/// member's row in the report, and the report's verdict is the
/// conjunction.
pub fn deploy_fleet(
    selection: &Selection,
    confirm: Confirmation,
    member: &mut dyn FleetMember,
) -> Result<FleetReport, HilError> {
    if confirm.members != selection.len() {
        return Err(HilError::Unconfirmed {
            confirmed: confirm.members,
            selected: selection.len(),
        });
    }
    let mut members = Vec::with_capacity(selection.len());
    for node_id in selection.ids() {
        let result = member.deploy_and_run(node_id).map_err(|e| format!("{e}"));
        members.push(MemberOutcome {
            node_id: node_id.clone(),
            result,
        });
    }
    Ok(FleetReport {
        rung: member.rung(),
        scenario: member.scenario().to_owned(),
        members,
    })
}

/// The fleet roll-up file name for `rung` and `test_case`.
#[must_use]
pub fn report_file_name(rung: &str, test_case: &str) -> String {
    format!("fleet-{}-{test_case}.json", rung.to_ascii_lowercase())
}

/// The production [`FleetMember`]: rung C6, one `crate::deploy_remote`
/// per node.
///
/// Holds the single-node options as a template and changes exactly two
/// things per member — the node id, and the evidence tag that keeps one
/// member's record from overwriting another's.
#[derive(Debug, Clone)]
pub struct RemoteFleet {
    /// The single-node options every member inherits. Its `node_id` and
    /// `evidence_tag` are replaced per member; everything else — router,
    /// credentials, signing key, scenario, image root — is shared, which
    /// is what makes this one deploy of one image to a fleet rather than
    /// several unrelated deploys.
    pub template: crate::RemoteDeploy,
}

impl FleetMember for RemoteFleet {
    fn deploy_and_run(&mut self, node_id: &str) -> Result<MemberEvidence, HilError> {
        let opts = crate::RemoteDeploy {
            node_id: node_id.to_owned(),
            // Per member, so twelve nodes leave twelve records.
            evidence_tag: Some(node_id.to_owned()),
            // One member's extra copy would overwrite the next one's; the
            // fleet's roll-up is the single-file answer.
            evidence_out: None,
            ..self.template.clone()
        };
        let outcome = crate::deploy_remote(&opts)?;
        Ok(MemberEvidence {
            node_id_reported: outcome.node_reported_id.clone(),
            abi_version: outcome.abi_version,
            payload_sha256_confirmed: outcome.payload_sha256_confirmed.clone(),
            verdict_pass: outcome.verdict.pass,
            evidence_path: outcome.evidence_paths[1].clone(),
        })
    }

    fn rung(&self) -> &'static str {
        // Derived from the link rather than written down a second time:
        // every member's deploy builds exactly this link with its own node
        // id, and the rung is a property of the transport, not of which
        // node is on the end of it. `CtlLink::rung` does not read the id,
        // which is why a placeholder is sound here and named as one.
        const ANY_NODE: &str = "0000000000000000";
        CtlLink::mesh(&self.template.router, &self.template.creds, ANY_NODE).rung()
    }

    fn scenario(&self) -> &str {
        &self.template.scenario
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccc";

    /// A scripted member: answers per node id, and records the order it
    /// was called in.
    struct Scripted {
        answers: Vec<(String, Result<MemberEvidence, HilError>)>,
        called: Vec<String>,
    }

    impl Scripted {
        fn ok(ids: &[&str]) -> Self {
            Scripted {
                answers: ids
                    .iter()
                    .map(|id| ((*id).to_owned(), Ok(evidence(id, true))))
                    .collect(),
                called: Vec::new(),
            }
        }
    }

    fn evidence(id: &str, pass: bool) -> MemberEvidence {
        MemberEvidence {
            node_id_reported: id.to_owned(),
            abi_version: 10,
            payload_sha256_confirmed: None,
            verdict_pass: pass,
            evidence_path: PathBuf::from(format!("/tmp/evidence-c6-tc1_nominal-{id}.json")),
        }
    }

    impl FleetMember for Scripted {
        fn deploy_and_run(&mut self, node_id: &str) -> Result<MemberEvidence, HilError> {
            self.called.push(node_id.to_owned());
            let found = self
                .answers
                .iter()
                .position(|(id, _)| id == node_id)
                .unwrap_or_else(|| panic!("unscripted node {node_id}"));
            match &self.answers[found].1 {
                Ok(e) => Ok(e.clone()),
                Err(_) => Err(HilError::NodeSilent {
                    node_id: node_id.to_owned(),
                    endpoint: "tls/127.0.0.1:7447".to_owned(),
                }),
            }
        }

        fn rung(&self) -> &'static str {
            "C6"
        }

        fn scenario(&self) -> &str {
            "tc1_nominal"
        }
    }

    /// AL-FLT-12. A selection is an explicit node-id list: the operator's
    /// order is kept, a repeat is dropped, and anything that is not a node
    /// id is refused before a router is dialled.
    #[test]
    fn a_fleet_selection_is_an_explicit_validated_node_list() {
        let sel = Selection::parse(&[format!("{B},{A}"), A.to_owned(), C.to_owned()]).unwrap();
        assert_eq!(sel.ids(), [B, A, C], "the operator's order, deduped");
        assert_eq!(sel.len(), 3);

        // The same validation the single-node path runs, and for the same
        // reason: on a shared mesh the id is a routing key.
        match Selection::parse(&["kd240-1".to_owned()]) {
            Err(HilError::BadNodeId(id)) => assert_eq!(id, "kd240-1"),
            other => panic!("expected BadNodeId, got {other:?}"),
        }
        match Selection::parse(&[format!("{A},"), String::new()]) {
            Ok(sel) => assert_eq!(sel.ids(), [A], "a trailing comma is not a member"),
            other => panic!("{other:?}"),
        }
        match Selection::parse::<String>(&[]) {
            Err(HilError::EmptySelection) => {}
            other => panic!("expected EmptySelection, got {other:?}"),
        }
    }

    /// AL-FLT-13. A fleet deploy needs a confirmation naming the member
    /// count, and a mismatch refuses **before any node is touched** — so
    /// an edited node list cannot be deployed under a stale confirmation.
    #[test]
    fn a_fleet_deploy_requires_a_confirmation_naming_the_member_count() {
        let sel = Selection::parse(&[format!("{A},{B},{C}")]).unwrap();
        let mut member = Scripted::ok(&[A, B, C]);
        match deploy_fleet(&sel, Confirmation::of(2), &mut member) {
            Err(HilError::Unconfirmed {
                confirmed,
                selected,
            }) => {
                assert_eq!((confirmed, selected), (2, 3));
            }
            other => panic!("expected Unconfirmed, got {other:?}"),
        }
        assert!(
            member.called.is_empty(),
            "no node may be touched before the count is confirmed"
        );
        let report = deploy_fleet(&sel, Confirmation::of(3), &mut member).unwrap();
        assert!(report.pass());
        assert_eq!(member.called, [A, B, C]);
    }

    /// AL-FLT-14. One member's failure is that member's row: every other
    /// member is still attempted, each one's reason is kept, and the
    /// fleet's verdict is the conjunction — "two of three" is not a pass.
    #[test]
    fn a_failing_member_does_not_stop_the_fleet_or_hide_its_reason() {
        let sel = Selection::parse(&[format!("{A},{B},{C}")]).unwrap();
        let mut member = Scripted {
            answers: vec![
                (A.to_owned(), Ok(evidence(A, true))),
                (
                    B.to_owned(),
                    Err(HilError::NodeSilent {
                        node_id: B.to_owned(),
                        endpoint: String::new(),
                    }),
                ),
                (C.to_owned(), Ok(evidence(C, true))),
            ],
            called: Vec::new(),
        };
        let report = deploy_fleet(&sel, Confirmation::of(3), &mut member).unwrap();
        assert_eq!(
            member.called,
            [A, B, C],
            "every member is attempted, including the ones after a failure"
        );
        assert!(!report.pass(), "a mixed fleet run is not a pass");
        let failures = report.failures();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].node_id, B);
        let why = failures[0].result.as_ref().unwrap_err();
        assert!(
            why.contains("did not answer"),
            "the member's own diagnosis is kept: {why}"
        );
        // And the ones that worked are still reported as having worked.
        assert!(report.members[0].pass() && report.members[2].pass());
    }

    /// AL-FLT-15. The roll-up carries each member's own reported facts,
    /// and an absent digest stays absent with the reason beside it rather
    /// than being filled in from the local file.
    #[test]
    fn a_fleet_report_carries_each_members_own_evidence() {
        let sel = Selection::parse(&[format!("{A},{B}")]).unwrap();
        let mut member = Scripted {
            answers: vec![
                (
                    A.to_owned(),
                    Ok(MemberEvidence {
                        payload_sha256_confirmed: Some("ab".repeat(32)),
                        ..evidence(A, true)
                    }),
                ),
                (B.to_owned(), Ok(evidence(B, false))),
            ],
            called: Vec::new(),
        };
        let report = deploy_fleet(&sel, Confirmation::of(2), &mut member).unwrap();
        let json = report.to_json();
        assert_eq!(json["overall"], "fail", "B's run failed its tolerances");
        assert_eq!(json["rung"], "C6");
        assert_eq!(json["selection"]["kind"], "explicit node-id list");
        assert_eq!(json["selection"]["members"][1], B);

        let a = &json["members"][0];
        assert_eq!(a["node_id_asked"], A);
        assert_eq!(a["node_id_reported"], A);
        assert_eq!(a["payload_sha256_confirmed"], "ab".repeat(32));
        assert_eq!(a["digest_absent_because"], Value::Null);
        assert_eq!(a["verdict"], "pass");

        let b = &json["members"][1];
        assert_eq!(b["payload_sha256_confirmed"], Value::Null);
        assert!(
            b["digest_absent_because"]
                .as_str()
                .unwrap()
                .contains("MW_GATEWAY_SYS_ALLOW"),
            "an absent digest says why it is absent"
        );
        assert_eq!(b["verdict"], "fail");
    }

    /// AL-FLT-16. One deploy path serves a fleet: the `mwctl` argv a
    /// member runs differs from its neighbour's in exactly one token, the
    /// value after `--node`. Pinned in the spirit of `c5_argv_is_unchanged`
    /// — a fleet deploy that drifted into a different verb sequence per
    /// node would not be the C6 deploy any more.
    #[test]
    fn one_deploy_path_serves_a_fleet_differing_only_in_the_node_token() {
        let creds = std::path::Path::new("/tmp/creds");
        let first = CtlLink::mesh("tls/example.com:7447", creds, A).prefix();
        let second = CtlLink::mesh("tls/example.com:7447", creds, B).prefix();
        assert_eq!(first.len(), second.len());
        let differing: Vec<usize> = first
            .iter()
            .zip(&second)
            .enumerate()
            .filter_map(|(i, (a, b))| (a != b).then_some(i))
            .collect();
        assert_eq!(differing.len(), 1, "{first:?} vs {second:?}");
        let at = differing[0];
        assert_eq!(first[at - 1], "--node");
        assert_eq!((first[at].as_str(), second[at].as_str()), (A, B));
    }

    /// The roll-up's file name is per rung and per test case, like the
    /// per-member records, because `target/aluda-hil` is shared by every
    /// run in this checkout.
    #[test]
    fn a_fleet_report_file_name_names_its_rung_and_case() {
        assert_eq!(
            report_file_name("C6", "tc1_nominal"),
            "fleet-c6-tc1_nominal.json"
        );
    }

    /// An empty fleet cannot pass by having nothing to fail.
    #[test]
    fn an_empty_fleet_report_is_not_a_pass() {
        let report = FleetReport {
            rung: "C6",
            scenario: "tc1_nominal".into(),
            members: Vec::new(),
        };
        assert!(!report.pass());
    }
}
