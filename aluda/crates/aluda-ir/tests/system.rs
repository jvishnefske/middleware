//! Models with equations, resolved into a system.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_ir::system::{Probe, System, Wire, build};
use aluda_ir::{check, lower};
use aluda_model::{Diag, Severity, parse};

/// Two sampled components in a ring, with the equations of each.
fn ring(a: &str, b: &str) -> String {
    format!(
        r#"
schema_version = 1
name = "ring"

[[components]]
name = "a"
kind = "controller"
sample_ms = 10
inputs = [{{ name = "u" }}]
outputs = [{{ name = "y" }}]
equations = """
{a}
"""

[[components]]
name = "b"
kind = "controller"
sample_ms = 20
inputs = [{{ name = "y" }}]
outputs = [{{ name = "u" }}]
equations = """
{b}
"""

[[connections]]
from = "a.y"
to = "b.y"

[[connections]]
from = "b.u"
to = "a.u"
"#
    )
}

fn built(toml: &str) -> (Option<System>, Vec<Diag>) {
    build(&parse(toml).unwrap_or_else(|d| panic!("{d:#?}")))
}

/// The one error of a model, with the text it points at.
fn error(toml: &str) -> (String, String, String) {
    let (system, diags) = built(toml);
    assert!(system.is_none());
    let d = diags
        .iter()
        .find(|d| d.severity == Severity::Error)
        .expect("an error");
    let at = d.span.clone().map_or("", |s| &toml[s]);
    (d.code.clone(), d.msg.clone(), at.to_owned())
}

#[test]
fn a_loop_through_a_state_runs_and_the_state_goes_first() {
    let toml = ring("y = u + 1", "state z = 2\nnext z = y\nu = z");
    let (system, diags) = built(&toml);
    assert!(diags.is_empty(), "{diags:#?}");
    let system = system.unwrap();
    assert_eq!(system.order, [1, 0]);
    assert_eq!(system.units[0].wires, [Wire::From { unit: 1, port: 0 }]);
    assert_eq!(system.sampled().count(), 2);
    // The structural lowering agrees, although neither is a plant.
    assert!(lower(&parse(&toml).unwrap()).is_ok());
}

#[test]
fn a_loop_without_a_state_is_refused_with_its_ports() {
    let toml = ring("y = u + 1", "u = y * 2");
    let (code, msg, _) = error(&toml);
    assert_eq!(code, "algebraic-loop");
    assert!(msg.contains("a.u") && msg.contains("b.y"), "{msg}");
    // Both lowerings see it; the model shows it once.
    let checked = check(&parse(&toml).unwrap());
    assert!(checked.ir.is_none() && checked.system.is_none());
    assert_eq!(checked.diags.len(), 1, "{:#?}", checked.diags);
}

#[test]
fn a_problem_points_at_its_place_in_the_model_file() {
    for (equations, code, at) in [
        ("y = u + gain", "eq-unknown-name", "gain"),
        ("y = u +* 2", "eq-syntax", "*"),
        ("y = foo(u)", "eq-unknown-function", "foo(u)"),
    ] {
        let (got, msg, place) = error(&ring(equations, "u = 1"));
        assert_eq!((got.as_str(), place.as_str()), (code, at), "{msg}");
        assert!(msg.starts_with("a: "), "{msg}");
    }
}

const PAIR: &str = r#"
schema_version = 1
name = "pair"
functions = ["twice(x) = 2 * x"]

[[components]]
name = "src"
kind = "source"
outputs = [{ name = "level", unit = "m" }]

[[components]]
name = "sink"
kind = "controller"
sample_ms = 10
params = [{ name = "gain", value = 2.0 }]
inputs = [{ name = "level", unit = "m" }, { name = "extra" }]
outputs = [{ name = "out", unit = "m" }, { name = "high", type = "bool" }]
equations = """
state held = 0
next held = level
out = twice(level) * gain
high = level > 1
"""

[[connections]]
from = "src.level"
to = "sink.level"

[[scenarios]]
name = "one"
t_end_s = 1.0
inputs = { src.level = 3.0, sink.extra = 1.0 }
overrides = [{ path = "sink.gain", value = 4.0 }]
expect = ["sink.out == 24", "sink.held == src.level", "sink.high"]
"#;

#[test]
fn scenarios_resolve_what_they_set_and_expect() {
    let (system, diags) = built(PAIR);
    assert!(diags.is_empty(), "{diags:#?}");
    let system = system.unwrap();
    let case = system.case("one").unwrap();
    assert_eq!(case.overrides, [(1, 0, 4.0)]);
    assert_eq!(
        case.settings,
        [
            (Probe::Output { unit: 0, port: 0 }, 3.0),
            (Probe::Input { unit: 1, port: 1 }, 1.0),
        ]
    );
    assert_eq!(case.expect.len(), 3);
    assert_eq!(
        case.expect[1].reads,
        [
            Probe::State { unit: 1, state: 0 },
            Probe::Output { unit: 0, port: 0 },
        ]
    );
    assert_eq!(system.unit("sink").unwrap().param_values(), [2.0]);
    assert!(system.unit("nobody").is_none());
}

#[test]
fn scenarios_cannot_reach_what_is_not_theirs() {
    for (from, to, code) in [
        ("src.level = 3.0", "sink.level = 3.0", "scenario-input"),
        ("src.level = 3.0", "sink.held = 3.0", "scenario-input"),
        ("src.level = 3.0", "src.nothing = 3.0", "scenario-input"),
        ("sink.out == 24", "sink.nothing == 24", "eq-unknown-name"),
        ("sink.out == 24", "sink.out", "eq-type"),
        ("sink.out == 24", "sink.out ==", "eq-syntax"),
        ("value = 4.0", "value = nan", "param-value"),
        ("gain\", value = 2.0", "gain\", value = inf", "param-value"),
    ] {
        let (got, msg, _) = error(&PAIR.replace(from, to));
        assert_eq!(got, code, "{to}: {msg}");
    }
}

#[test]
fn every_output_needs_something_that_computes_it() {
    let (code, msg, _) = error(&PAIR.replace("kind = \"source\"", "kind = \"plant\""));
    assert_eq!(code, "no-behavior");
    assert!(msg.contains("`src`"), "{msg}");
}

#[test]
fn a_condition_does_not_drive_a_number() {
    let toml = PAIR.replace(
        "outputs = [{ name = \"level\", unit = \"m\" }]",
        "outputs = [{ name = \"level\", type = \"bool\" }]",
    );
    let (code, msg, _) = error(&toml);
    assert_eq!(code, "type-mismatch");
    assert!(
        msg.contains("is a bool") && msg.contains("is a number"),
        "{msg}"
    );
}

#[test]
fn a_broken_function_is_reported_once_at_the_function() {
    let toml = PAIR.replace("twice(x) = 2 * x", "twice(x) = 2 * y");
    let (code, _, at) = error(&toml);
    assert_eq!((code.as_str(), at.as_str()), ("fn-name", "y"));
    assert_eq!(built(&toml).1.len(), 1, "{:#?}", built(&toml).1);
}

#[test]
fn a_model_without_equations_has_no_system() {
    let robot = include_str!("../../../models/robot.toml");
    assert_eq!(built(robot), (None, Vec::new()));
    let checked = check(&parse(robot).unwrap());
    assert!(checked.ir.is_some() && checked.system.is_none());
}
