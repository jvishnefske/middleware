#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_model::{Severity, parse, parse_with_diags};

const ROBOT: &str = include_str!("../../../models/robot.toml");

#[test]
fn robot_model_parses_clean() {
    let (model, diags) = parse_with_diags(ROBOT);
    assert!(diags.is_empty(), "expected zero diags, got: {diags:#?}");
    let m = model.expect("robot model must parse");
    assert_eq!(m.schema_version, 1);
    assert_eq!(m.name, "diffdrive_go_to_goal");
    assert_eq!(m.components.len(), 2);
    assert_eq!(m.components[0].name, "plant");
    assert_eq!(m.components[0].kind, "plant");
    assert_eq!(m.components[1].name, "controller");
    assert_eq!(m.connections.len(), 5);
    assert_eq!(m.scenarios.len(), 4);
    assert_eq!(m.scenarios[0].name, "tc1_nominal");
    assert!((m.scenarios[0].t_end_s - 15.0).abs() < f64::EPSILON);
    // Goal is a scenario INPUT (RL-011): set for TC-2 only.
    assert_eq!(m.scenarios[0].goal, None);
    assert_eq!(m.scenarios[1].goal, Some((-1.5, -1.0)));
    // All ports log by default.
    assert!(
        m.components
            .iter()
            .all(|c| c.inputs.iter().chain(c.outputs.iter()).all(|p| p.log))
    );
    assert!(parse(ROBOT).is_ok());
}

#[test]
fn unknown_key_yields_spanned_warning() {
    let src = "schema_version = 1\nname = \"m\"\nbogus_key = 3\n";
    let (model, diags) = parse_with_diags(src);
    assert!(model.is_some(), "warnings alone must not fail the parse");
    let w = diags
        .iter()
        .find(|d| d.code == "unknown-key")
        .expect("expected an unknown-key diag");
    assert_eq!(w.severity, Severity::Warning);
    let span = w.span.clone().expect("unknown-key diag must carry a span");
    assert!(
        src[span.clone()].contains("bogus_key"),
        "span {span:?} should cover the unknown key, got {:?}",
        &src[span.clone()]
    );
    // parse() still succeeds: Err iff any Error-severity diag.
    assert!(parse(src).is_ok());
}

#[test]
fn missing_required_key_yields_spanned_error() {
    // Component missing its required `kind`.
    let src = "schema_version = 1\nname = \"m\"\n\n[[components]]\nname = \"plant\"\n";
    let diags = parse(src).expect_err("missing key must be an error");
    let e = diags
        .iter()
        .find(|d| d.code == "missing-key")
        .expect("expected a missing-key diag");
    assert_eq!(e.severity, Severity::Error);
    assert!(e.span.is_some(), "missing-key diag must carry a span");
    assert!(e.msg.contains("kind"), "msg should name the key: {}", e.msg);
}

#[test]
fn dangling_connection_is_error() {
    let src = r#"
schema_version = 1
name = "m"

[[components]]
name = "a"
kind = "plant"
outputs = [{ name = "o" }]

[[components]]
name = "b"
kind = "controller"
inputs = [{ name = "i" }]

[[connections]]
from = "a.nope"
to = "b.i"

[[connections]]
from = "a.o"
to = "ghost.i"
"#;
    let diags = parse(src).expect_err("dangling endpoints must be errors");
    let dangling: Vec<_> = diags
        .iter()
        .filter(|d| d.code == "dangling-connection")
        .collect();
    assert_eq!(dangling.len(), 2, "both bad endpoints reported: {diags:#?}");
    assert!(dangling.iter().all(|d| d.severity == Severity::Error));
    assert!(dangling.iter().all(|d| d.span.is_some()));
}

#[test]
fn duplicate_signal_name_is_error() {
    let src = r#"
schema_version = 1
name = "m"

[[components]]
name = "a"
kind = "plant"
outputs = [{ name = "o1" }, { name = "o2" }]

[[components]]
name = "b"
kind = "controller"
inputs = [{ name = "i1" }, { name = "i2" }]

[[connections]]
from = "a.o1"
to = "b.i1"
signal = "s"

[[connections]]
from = "a.o2"
to = "b.i2"
signal = "s"
"#;
    let diags = parse(src).expect_err("duplicate signal names must be errors");
    let e = diags
        .iter()
        .find(|d| d.code == "signal-collision")
        .expect("expected a signal-collision diag");
    assert_eq!(e.severity, Severity::Error);
}

#[test]
fn type_error_yields_spanned_error() {
    let src = "schema_version = 1\nname = 42\n";
    let diags = parse(src).expect_err("type error must fail");
    let e = diags
        .iter()
        .find(|d| d.code == "type-error")
        .expect("expected a type-error diag");
    assert!(e.span.is_some());
    let span = e.span.clone().unwrap();
    assert!(src[span].contains("42"));
}

#[test]
fn all_diags_are_collected_not_first_only() {
    // One unknown key (warning), one missing name (error), one bad version (error).
    let src = "schema_version = 7\nmystery = true\n";
    let diags = parse(src).expect_err("errors present");
    assert!(diags.iter().any(|d| d.code == "schema-version"));
    assert!(diags.iter().any(|d| d.code == "missing-key"));
    assert!(diags.iter().any(|d| d.code == "unknown-key"));
}

#[test]
fn uppercase_signal_name_warns() {
    // SIG-09 (RL-010): channel-bound identifiers must match [a-z0-9_]{1,24};
    // other identifiers should. The parser warns (the must/error case lands
    // with lowering, M2).
    let src = r#"
schema_version = 1
name = "m"

[[components]]
name = "plant"
kind = "plant"
params = [{ name = "Kv", value = 0.8 }]
outputs = [{ name = "wL_cmd" }]

[[components]]
name = "ctl"
kind = "controller"
inputs = [{ name = "i1" }]

[[connections]]
from = "plant.wL_cmd"
to = "ctl.i1"
signal = "Speed"
"#;
    let (model, diags) = parse_with_diags(src);
    assert!(
        model.is_some(),
        "identifier warnings alone must not fail the parse"
    );
    let warns: Vec<_> = diags
        .iter()
        .filter(|d| d.code == "identifier-charset")
        .collect();
    assert!(
        warns.iter().all(|d| d.severity == Severity::Warning),
        "{warns:#?}"
    );
    // One each for the param `Kv`, the port `wL_cmd`, and the signal `Speed`.
    assert_eq!(warns.len(), 3, "{warns:#?}");
    assert!(warns.iter().any(|d| d.msg.contains("`Kv`")));
    assert!(warns.iter().any(|d| d.msg.contains("`wL_cmd`")));
    assert!(warns.iter().any(|d| d.msg.contains("`Speed`")));
    for w in &warns {
        assert!(w.span.is_some(), "identifier-charset diags carry spans");
    }
    // Clean lowercase names stay silent: the robot model has zero diags
    // (asserted in robot_model_parses_clean).
    assert!(parse(src).is_ok(), "warnings alone must not fail parse()");
}

#[test]
fn param_unit_parses_and_survives() {
    // Units are schema data (PDR 1a): optional on params and ports, `None`
    // when absent.
    let src = r#"
schema_version = 1
name = "m"
params = [{ name = "g", value = 9.81, unit = "m/s^2" }]

[[components]]
name = "plant"
kind = "plant"
params = [
  { name = "r", value = 0.05, unit = "m" },
  { name = "bare", value = 1.0 },
]
outputs = [
  { name = "x", unit = "m" },
  { name = "flag" },
]
"#;
    let (model, diags) = parse_with_diags(src);
    assert!(diags.is_empty(), "expected zero diags, got: {diags:#?}");
    let m = model.expect("model must parse");
    assert_eq!(m.params[0].unit.as_deref(), Some("m/s^2"));
    let c = &m.components[0];
    assert_eq!(c.params[0].unit.as_deref(), Some("m"));
    assert_eq!(
        c.params[1].unit, None,
        "plain entries stay valid, unit = None"
    );
    assert_eq!(c.outputs[0].unit.as_deref(), Some("m"));
    assert_eq!(c.outputs[1].unit, None);

    // The annotated robot model carries its units as data now.
    let (model, diags) = parse_with_diags(ROBOT);
    assert!(
        diags.is_empty(),
        "robot model must stay diag-free: {diags:#?}"
    );
    let m = model.expect("robot model must parse");
    let plant = &m.components[0];
    assert_eq!(plant.params[0].name, "r");
    assert_eq!(plant.params[0].unit.as_deref(), Some("m"));
    let theta = plant.outputs.iter().find(|p| p.name == "theta").unwrap();
    assert_eq!(theta.unit.as_deref(), Some("rad"));
}

#[test]
fn compact_params_equivalent_to_verbose() {
    // PDR 1c: `params` may be a plain table of `name = value` pairs. The
    // compact form cannot express units, so it is unit-free by construction;
    // modulo units it must produce the same Model as the verbose form.
    let verbose = r#"
schema_version = 1
name = "m"

[[components]]
name = "controller"
kind = "controller"
params = [
  { name = "kv", value = 0.8 },
  { name = "kw", value = 3.0 },
]
"#;
    let compact = r#"
schema_version = 1
name = "m"

[[components]]
name = "controller"
kind = "controller"
params = { kv = 0.8, kw = 3.0 }
"#;
    let (mv, dv) = parse_with_diags(verbose);
    let (mc, dc) = parse_with_diags(compact);
    assert!(dv.is_empty(), "{dv:#?}");
    assert!(dc.is_empty(), "compact form must parse diag-free: {dc:#?}");
    assert_eq!(
        mv.expect("verbose parses"),
        mc.expect("compact parses"),
        "compact and verbose forms must produce the same Model"
    );

    // The compact form also works as a dotted sub-table, and model-scoped.
    let dotted = r#"
schema_version = 1
name = "m"
params = { g = 9.81 }

[[components]]
name = "controller"
kind = "controller"

[components.params]
kv = 0.8
kw = 3.0
"#;
    let (md, dd) = parse_with_diags(dotted);
    let md = md.expect("dotted compact form parses");
    assert!(dd.is_empty(), "{dd:#?}");
    assert_eq!(md.params[0].name, "g");
    assert_eq!(md.components[0].params.len(), 2);
    assert!((md.components[0].params[0].value - 0.8).abs() < f64::EPSILON);

    // Non-numeric compact values are spanned type errors.
    let bad = "schema_version = 1\nname = \"m\"\nparams = { kv = \"fast\" }\n";
    let diags = parse(bad).expect_err("string param value must fail");
    let e = diags
        .iter()
        .find(|d| d.code == "type-error")
        .expect("type-error");
    assert!(e.span.is_some());
    assert!(e.msg.contains("kv"), "msg names the param: {}", e.msg);
}

#[test]
fn mixed_param_forms_is_spanned_error() {
    // A table nested inside the compact form is the two forms mixed for one
    // component: a spanned `mixed-param-forms` error.
    let src = r#"
schema_version = 1
name = "m"

[[components]]
name = "controller"
kind = "controller"
params = { kv = 0.8, r = { name = "r", value = 0.05, unit = "m" } }
"#;
    let diags = parse(src).expect_err("mixed param forms must fail");
    let e = diags
        .iter()
        .find(|d| d.code == "mixed-param-forms")
        .expect("expected a mixed-param-forms diag");
    assert_eq!(e.severity, Severity::Error);
    let span = e.span.clone().expect("mixed-param-forms carries a span");
    assert!(
        src[span.clone()].contains("r"),
        "span {span:?} should cover the offending entry, got {:?}",
        &src[span.clone()]
    );
    assert!(e.msg.contains("compact"), "{}", e.msg);
}

#[test]
fn connection_unit_mismatch_warns() {
    // PDR 3: both endpoints declare units and they differ -> WARNING, not an
    // error (the model still parses and simulates).
    let src = r#"
schema_version = 1
name = "m"

[[components]]
name = "a"
kind = "plant"
outputs = [{ name = "theta", unit = "rad" }]

[[components]]
name = "b"
kind = "controller"
inputs = [{ name = "theta", unit = "deg" }]

[[connections]]
from = "a.theta"
to = "b.theta"
"#;
    let (model, diags) = parse_with_diags(src);
    assert!(model.is_some(), "unit mismatch is a warning, not an error");
    let w = diags
        .iter()
        .find(|d| d.code == "unit-mismatch")
        .expect("expected a unit-mismatch diag");
    assert_eq!(w.severity, Severity::Warning);
    let span = w
        .span
        .clone()
        .expect("unit-mismatch carries the connection span");
    assert!(
        src[span].contains("a.theta"),
        "span should cover the connection"
    );
    for needle in ["rad", "deg", "a.theta", "b.theta"] {
        assert!(
            w.msg.contains(needle),
            "msg must name `{needle}`: {}",
            w.msg
        );
    }
    assert!(parse(src).is_ok(), "warnings alone must not fail parse()");
}

#[test]
fn connection_without_units_is_silent() {
    // Units are opt-in: one (or both) ends without a unit -> no diag at all.
    let src = r#"
schema_version = 1
name = "m"

[[components]]
name = "a"
kind = "plant"
outputs = [
  { name = "o_unitless" },
  { name = "o_m", unit = "m" },
]

[[components]]
name = "b"
kind = "controller"
inputs = [
  { name = "i_rad", unit = "rad" },
  { name = "i_unitless" },
  { name = "i_m", unit = "m" },
]

[[connections]]
from = "a.o_unitless"
to = "b.i_rad"

[[connections]]
from = "a.o_m"
to = "b.i_unitless"

[[connections]]
from = "a.o_m"
to = "b.i_m"
"#;
    let (model, diags) = parse_with_diags(src);
    assert!(model.is_some());
    assert!(
        diags.is_empty(),
        "missing or matching units must stay silent: {diags:#?}"
    );
}

// ------------------------------------------------------------------- sweeps
// PDR 2b: optional [[sweeps]] batch-run declarations (schema v1 addition).

#[test]
fn robot_model_sweeps_parse() {
    use aluda_model::{AxisSpec, SweepMode};
    let m = parse(ROBOT).expect("robot model must parse");
    assert_eq!(m.sweeps.len(), 2);

    let grid = &m.sweeps[0];
    assert_eq!(grid.name, "kv_kw_grid");
    assert_eq!(grid.scenario, "tc1_nominal");
    assert_eq!(grid.mode, SweepMode::Grid);
    assert_eq!(grid.runs, None);
    assert_eq!(grid.seed, None);
    assert_eq!(grid.axes.len(), 2);
    assert_eq!(grid.axes[0].param, "controller.kv");
    assert_eq!(grid.axes[0].spec, AxisSpec::Values(vec![0.6, 0.8, 1.0]));
    assert_eq!(grid.axes[1].spec, AxisSpec::Values(vec![2.0, 3.0]));

    let mc = &m.sweeps[1];
    assert_eq!(mc.name, "kv_monte_carlo");
    assert_eq!(mc.mode, SweepMode::MonteCarlo);
    assert_eq!(mc.runs, Some(8));
    assert_eq!(mc.seed, Some(42));
    assert_eq!(mc.axes.len(), 1);
    assert_eq!(mc.axes[0].spec, AxisSpec::Range { min: 0.5, max: 1.0 });
}

/// Minimal valid model prefix with one scenario `tc1` to hang sweeps off.
const SWEEP_PREFIX: &str = r#"
schema_version = 1
name = "m"

[[scenarios]]
name = "tc1"
t_end_s = 1.0
"#;

fn sweep_errors(sweep_toml: &str) -> Vec<aluda_model::Diag> {
    let src = format!("{SWEEP_PREFIX}{sweep_toml}");
    parse(&src).expect_err("sweep must fail to parse")
}

#[test]
fn sweep_unknown_scenario_is_spanned_error() {
    let diags = sweep_errors(
        r#"
[[sweeps]]
name = "s"
scenario = "nope"
axes = [ { param = "controller.kv", values = [1.0] } ]
"#,
    );
    let e = diags
        .iter()
        .find(|d| d.code == "sweep-unknown-scenario")
        .expect("expected sweep-unknown-scenario");
    assert_eq!(e.severity, Severity::Error);
    assert!(e.span.is_some(), "diag must carry a span");
}

#[test]
fn monte_carlo_sweep_requires_seed_and_runs() {
    let diags = sweep_errors(
        r#"
[[sweeps]]
name = "s"
scenario = "tc1"
mode = "monte_carlo"
axes = [ { param = "controller.kv", min = 0.5, max = 1.0 } ]
"#,
    );
    assert!(diags.iter().any(|d| d.code == "sweep-missing-seed"));
    assert!(diags.iter().any(|d| d.code == "sweep-missing-runs"));
}

#[test]
fn grid_axis_rejects_range_form_and_vice_versa() {
    // Range form on a grid axis.
    let diags = sweep_errors(
        r#"
[[sweeps]]
name = "s"
scenario = "tc1"
axes = [ { param = "controller.kv", min = 0.5, max = 1.0 } ]
"#,
    );
    assert!(diags.iter().any(|d| d.code == "sweep-axis-form"));

    // Values form on a monte_carlo axis.
    let diags = sweep_errors(
        r#"
[[sweeps]]
name = "s"
scenario = "tc1"
mode = "monte_carlo"
runs = 4
seed = 1
axes = [ { param = "controller.kv", values = [0.5] } ]
"#,
    );
    assert!(diags.iter().any(|d| d.code == "sweep-axis-form"));
}

#[test]
fn runs_and_seed_on_grid_sweep_are_errors() {
    let diags = sweep_errors(
        r#"
[[sweeps]]
name = "s"
scenario = "tc1"
runs = 4
seed = 1
axes = [ { param = "controller.kv", values = [1.0] } ]
"#,
    );
    assert_eq!(
        diags.iter().filter(|d| d.code == "sweep-grid-key").count(),
        2,
        "both runs and seed must be rejected on a grid sweep: {diags:#?}"
    );
}

#[test]
fn empty_axes_and_empty_values_are_errors() {
    let diags = sweep_errors(
        r#"
[[sweeps]]
name = "s"
scenario = "tc1"
axes = []
"#,
    );
    assert!(diags.iter().any(|d| d.code == "sweep-empty-axes"));

    let diags = sweep_errors(
        r#"
[[sweeps]]
name = "s"
scenario = "tc1"
axes = [ { param = "controller.kv", values = [] } ]
"#,
    );
    assert!(diags.iter().any(|d| d.code == "sweep-axis-form"));
}

#[test]
fn monte_carlo_axis_requires_min_below_max() {
    let diags = sweep_errors(
        r#"
[[sweeps]]
name = "s"
scenario = "tc1"
mode = "monte_carlo"
runs = 4
seed = 1
axes = [ { param = "controller.kv", min = 1.0, max = 1.0 } ]
"#,
    );
    assert!(diags.iter().any(|d| d.code == "sweep-axis-range"));
}
