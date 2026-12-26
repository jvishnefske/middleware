//! M6 state-machine schema tests: the ported thermostat model parses
//! clean and lowers to a `state_table::Machine` whose `check()` is
//! issue-free; deliberate defects surface as mirrored `SM-*` diags.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_model::{Severity, parse_with_diags, sm::Lowered};

const THERMOSTAT: &str = include_str!("../../../models/thermostat.toml");

#[test]
fn thermostat_model_parses_clean() {
    let (model, diags) = parse_with_diags(THERMOSTAT);
    assert!(diags.is_empty(), "expected zero diags, got: {diags:#?}");
    let model = model.expect("thermostat model must parse");
    assert_eq!(model.name, "thermostat_hvac");
    assert_eq!(model.components.len(), 4);
    assert_eq!(model.connections.len(), 9);

    let thermostat = model
        .components
        .iter()
        .find(|c| c.name == "thermostat")
        .expect("thermostat component");
    let sm = thermostat
        .state_machine
        .as_ref()
        .expect("thermostat state machine");
    // The reference table captured in docs/python-parity.md.
    assert_eq!(sm.initial, "off");
    assert_eq!(sm.states.len(), 3);
    assert_eq!(sm.events.len(), 8);
    assert_eq!(sm.rows.len(), 12);
    // The other components carry no machine.
    assert!(
        model
            .components
            .iter()
            .filter(|c| c.name != "thermostat")
            .all(|c| c.state_machine.is_none())
    );

    // Lower to a state_table::Machine; its check() must be clean too
    // (parse mirrors these, but assert against state-table directly).
    let lowered = Lowered::new(&thermostat.name, sm);
    let issues = lowered.with_machine(|machine, pins| {
        assert_eq!(machine.states.len(), 3);
        assert_eq!(machine.events.len(), 8);
        assert_eq!(machine.rows.len(), 12);
        let machines = [machine];
        let mut issues = Vec::new();
        state_table::check(
            &machines,
            pins,
            |_: &str| Ok::<(), state_table::KeyProblem>(()),
            &mut |issue| issues.push(format!("{issue:?}")),
        );
        issues
    });
    assert!(issues.is_empty(), "state-table issues: {issues:#?}");
}

#[test]
fn sm_check_issue_mirrors_to_diag() {
    // An unreachable state: state_table::check warns, and the parse
    // mirrors it as a spanned SM-unreachable Diag.
    let src = r#"
schema_version = 1
name = "broken"

[[components]]
name = "ctl"
kind = "controller"

[components.state_machine]
initial = "idle"
events = ["go"]
states = [
  { name = "idle", entry = [] },
  { name = "orphan", entry = [] },
]
rows = [
  { state = "idle", event = "go", next = "idle", actions = [] },
]
"#;
    let (model, diags) = parse_with_diags(src);
    assert!(model.is_some(), "warnings alone must not fail the parse");
    let diag = diags
        .iter()
        .find(|d| d.code == "SM-unreachable")
        .unwrap_or_else(|| panic!("no SM-unreachable diag in {diags:#?}"));
    assert_eq!(diag.severity, Severity::Warning);
    assert!(diag.span.is_some(), "mirrored diag must carry a span");
    assert!(diag.msg.contains("orphan"), "msg: {}", diag.msg);
}

#[test]
fn sm_unknown_event_mirrors_as_error() {
    let src = r#"
schema_version = 1
name = "broken"

[[components]]
name = "ctl"
kind = "controller"

[components.state_machine]
initial = "idle"
events = ["go"]
states = [{ name = "idle", entry = [] }]
rows = [
  { state = "idle", event = "nope", next = "idle", actions = [] },
]
"#;
    let (model, diags) = parse_with_diags(src);
    assert!(model.is_none(), "an SM error must fail the parse");
    let diag = diags
        .iter()
        .find(|d| d.code == "SM-unknown-event")
        .unwrap_or_else(|| panic!("no SM-unknown-event diag in {diags:#?}"));
    assert_eq!(diag.severity, Severity::Error);
    assert!(diag.span.is_some());
    assert!(diag.msg.contains("nope"), "msg: {}", diag.msg);
    // The now-unhandled declared event is warned about as well.
    assert!(diags.iter().any(|d| d.code == "SM-dead-event"));
}

#[test]
fn sm_guard_and_port_problems_are_spanned_aluda_diags() {
    let src = r#"
schema_version = 1
name = "broken"

[[components]]
name = "ctl"
kind = "controller"
inputs = [{ name = "ready" }]

[components.state_machine]
initial = "idle"
inputs = ["ready", "missing_port"]
events = ["go"]
states = [{ name = "idle", entry = [] }]
rows = [
  { state = "idle", event = "go", guard = "ready &", next = "idle", actions = [] },
]
"#;
    let (model, diags) = parse_with_diags(src);
    assert!(model.is_none());
    assert!(
        diags.iter().any(|d| d.code == "sm-port-unknown"),
        "diags: {diags:#?}"
    );
    let guard = diags
        .iter()
        .find(|d| d.code == "sm-guard-syntax")
        .unwrap_or_else(|| panic!("no sm-guard-syntax diag in {diags:#?}"));
    assert_eq!(guard.severity, Severity::Error);
    assert!(guard.span.is_some());
}

/// A guard nested deeper, or larger, than the parser's bounds is refused
/// with an `sm-guard-syntax` error, not parsed by unbounded recursion: a
/// model file is untrusted input, and a deep enough `!!!…`, `(((…` or
/// `a&a&…` used to overflow the stack (the browser tab or CLI loading it
/// aborted). Found by fuzzing (`fuzz/`, target `model`).
#[test]
fn sm_deeply_nested_guard_is_refused_not_a_stack_overflow() {
    for (guard, why) in [
        (format!("{}ready", "!".repeat(200_000)), "nested"),
        (
            format!("{}ready{}", "(".repeat(200_000), ")".repeat(200_000)),
            "nested",
        ),
        // A flat chain builds a tree as deep as it is long.
        (format!("ready{}", "&ready".repeat(200_000)), "terms"),
    ] {
        let src = format!(
            r#"
schema_version = 1
name = "deep"

[[components]]
name = "ctl"
kind = "controller"
inputs = [{{ name = "ready" }}]

[components.state_machine]
initial = "idle"
inputs = ["ready"]
events = ["go"]
states = [{{ name = "idle", entry = [] }}]
rows = [
  {{ state = "idle", event = "go", guard = "{guard}", next = "idle", actions = [] }},
]
"#
        );
        let (model, diags) = parse_with_diags(&src);
        assert!(model.is_none());
        let diag = diags
            .iter()
            .find(|d| d.code == "sm-guard-syntax")
            .unwrap_or_else(|| panic!("no sm-guard-syntax diag in {diags:#?}"));
        assert_eq!(diag.severity, Severity::Error);
        assert!(diag.msg.contains(why), "msg: {}", diag.msg);
    }
}
