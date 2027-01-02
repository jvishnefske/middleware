//! Models written in equations, run by the generic engine.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_ir::system::{System, build};
use aluda_model::parse;
use aluda_sim::system::{SystemRun, run, sweep_cases};
use aluda_sim::{adapt, robot};

const SPEED: &str = include_str!("../../../models/speed_control.toml");
const HEATER: &str = include_str!("../../../models/heater.toml");
const ROBOT: &str = include_str!("../../../models/robot_equations.toml");

fn system(toml: &str) -> System {
    let model = parse(toml).unwrap_or_else(|d| panic!("{d:#?}"));
    let (system, diags) = build(&model);
    assert!(diags.is_empty(), "{diags:#?}");
    system.expect("a system")
}

fn run_all(toml: &str) -> Vec<SystemRun> {
    let s = system(toml);
    s.cases.iter().map(|c| run(&s, c)).collect()
}

/// A model of one component, with one scenario `go` of `seconds`.
fn one(head: &str, equations: &str, seconds: f64) -> String {
    format!(
        "schema_version = 1\nname = \"one\"\n\n[[components]]\nname = \"c\"\nkind = \"plant\"\n\
         {head}\nequations = \"\"\"\n{equations}\n\"\"\"\n\n\
         [[scenarios]]\nname = \"go\"\nt_end_s = {seconds:?}\n"
    )
}

#[test]
fn the_example_models_meet_every_expectation() {
    for toml in [SPEED, HEATER, ROBOT] {
        for r in run_all(toml) {
            assert!(
                r.passed(),
                "{}: {:#?} {:#?}",
                r.scenario,
                r.breaches,
                r.expect
            );
            assert_eq!(r.stopped, None);
        }
    }
}

/// The robot written in equations is the built-in kernel: the same pose,
/// to rounding, at every millisecond of every acceptance scenario.
#[test]
fn the_robot_in_equations_follows_the_reference_kernel() {
    let runs = run_all(ROBOT);
    for (ours, s) in runs.iter().zip(robot::reference_scenarios()) {
        assert_eq!(ours.scenario, s.name);
        let (_, reference) = robot::run_scenario(&s);
        for (name, as_named) in [("plant.x", "x"), ("plant.y", "y"), ("plant.theta", "theta")] {
            let (a, b) = (
                ours.recorder.trace(name).unwrap(),
                reference.trace(as_named).unwrap(),
            );
            assert_eq!(a.len(), b.len());
            let worst = a
                .iter()
                .zip(b)
                .map(|(p, q)| (p.1 - q.1).abs())
                .fold(0.0, f64::max);
            assert!(worst < 1e-9, "{} {name}: {worst}", s.name);
        }
    }
}

#[test]
fn a_run_is_reproduced_bit_for_bit() {
    let digests =
        |toml| -> Vec<u64> { run_all(toml).iter().map(|r| r.recorder.digest()).collect() };
    assert_eq!(digests(SPEED), digests(SPEED));
}

#[test]
fn a_continuous_component_is_integrated_to_fourth_order() {
    let toml = one(
        "outputs = [{ name = \"x\" }]",
        "state x = 1\nder x = -x",
        1.0,
    );
    let x = run_all(&toml)[0].last("c.x").unwrap();
    assert!((x - (-1.0f64).exp()).abs() < 1e-13, "{x}");
}

#[test]
fn a_sampled_component_holds_its_output_between_samples() {
    let toml = one(
        "sample_ms = 4\noutputs = [{ name = \"n\" }]",
        "state n = 0\nnext n = n + 1",
        0.01,
    );
    let run = &run_all(&toml)[0];
    let n: Vec<f64> = run
        .recorder
        .trace("c.n")
        .unwrap()
        .iter()
        .map(|p| p.1)
        .collect();
    assert_eq!(n, [0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0]);
}

/// The run says which promise broke and when; one that holds is not named.
#[test]
fn a_broken_contract_is_reported_with_its_first_time() {
    let toml = one(
        "outputs = [{ name = \"x\", range = [0.0, 0.5] }]\nensures = [\"x < 0.25\", \"x < 9\"]",
        "state x = 0\nder x = 1",
        1.0,
    );
    let run = &run_all(&toml)[0];
    assert!(!run.passed());
    let seen: Vec<(&str, f64)> = run
        .breaches
        .iter()
        .map(|b| (b.what.as_str(), b.first_s))
        .collect();
    assert_eq!(seen[0].0, "`x` within 0 and 0.5");
    assert_eq!(seen[1].0, "x < 0.25");
    assert_eq!(seen.len(), 2);
    assert!(
        (seen[0].1 - 0.501).abs() < 2e-3 && (seen[1].1 - 0.25).abs() < 2e-3,
        "{seen:?}"
    );
}

/// Outside its input range a sampled component gives its safe values and
/// keeps its state, and the run says so.
#[test]
fn a_component_outside_its_assumptions_is_safe_and_reported() {
    let weak = SPEED.replace("range = [-400.0, 400.0]", "range = [-50.0, 50.0]");
    let s = system(&weak);
    let r = run(&s, s.case("step_to_120").unwrap());
    let refused = &r.breaches[0];
    assert_eq!(refused.unit, "controller");
    assert!(refused.what.starts_with("takes its step"), "{refused:?}");
    let at = (refused.first_s * 1000.0).round() as usize;
    assert_eq!(r.recorder.trace("controller.volts").unwrap()[at].1, 0.0);
    assert!(!r.passed());
}

#[test]
fn a_value_that_runs_away_stops_the_run() {
    let toml = one(
        "outputs = [{ name = \"x\" }]",
        "state x = 1\nder x = x^3 * 10",
        1.0,
    );
    let run = &run_all(&toml)[0];
    let why = run.stopped.as_deref().unwrap();
    assert!(why.contains("`c.x` stopped being a number"), "{why}");
    assert!(run.t_end_s < 0.1);
    assert!(!run.passed());
}

#[test]
fn a_sweep_runs_one_case_per_cell() {
    let s = system(SPEED);
    let config = aluda_sim::sweep::SweepConfig::Grid(vec![aluda_sim::sweep::GridAxis {
        param: "controller.vmax".to_owned(),
        values: vec![1.0, 12.0],
    }]);
    let cells = sweep_cases(&s, "supply", s.case("step_to_120").unwrap(), &config);
    let names: Vec<&str> = cells.iter().map(|(c, _)| c.name.as_str()).collect();
    assert_eq!(names, ["supply#0", "supply#1"]);
    let passed: Vec<bool> = cells.iter().map(|(c, _)| run(&s, c).passed()).collect();
    assert_eq!(passed, [false, true]);
}

/// Editing a parameter of the robot model changes its simulation, the
/// plant's as much as the controller's.
#[test]
fn the_robot_kernel_runs_with_the_numbers_of_the_model() {
    const MODEL: &str = include_str!("../../../models/robot.toml");
    let report = |toml: &str| {
        let m = parse(toml).unwrap();
        assert!(adapt::is_robot(&m));
        robot::run_scenario(&adapt::scenario(&m, &m.scenarios[0])).0
    };
    let as_is = report(MODEL);
    let reference = robot::run_scenario(&robot::reference_scenarios()[0]).0;
    assert_eq!(as_is.digest, reference.digest);
    for (from, to) in [
        ("name = \"kv\", value = 0.8", "name = \"kv\", value = 0.4"),
        (
            "name = \"track\", value = 0.30",
            "name = \"track\", value = 0.20",
        ),
        ("name = \"x0\", value = 0.0", "name = \"x0\", value = 0.5"),
    ] {
        assert!(MODEL.contains(from));
        assert_ne!(
            report(&MODEL.replace(from, to)).digest,
            as_is.digest,
            "{to}"
        );
    }
    let thermostat = include_str!("../../../models/thermostat.toml");
    assert!(!adapt::is_robot(&parse(thermostat).unwrap()));
    assert!(!adapt::is_robot(&parse(SPEED).unwrap()));
}
