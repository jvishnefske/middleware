//! Components written in equations, compiled and run in the device
//! runtime beside their simulation (rung C3).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_ir::system::{System, build};
use aluda_lower::{LowerError, lower};
use aluda_model::parse;
use aluda_sil::PlantDevice;
use aluda_sil::component::{ComponentError, ComponentRun, run_component};
use middleware::Key;
use middleware::loader::binding::Binding;
use wasm_host::{Compiled, Limits, Payload};

const SPEED: &str = include_str!("../../../models/speed_control.toml");
const HEATER: &str = include_str!("../../../models/heater.toml");
const ROBOT: &str = include_str!("../../../models/robot_equations.toml");

fn system(toml: &str) -> System {
    let (system, diags) = build(&parse(toml).unwrap_or_else(|d| panic!("{d:#?}")));
    system.unwrap_or_else(|| panic!("{diags:#?}"))
}

fn run_all(toml: &str, component: &str) -> Vec<ComponentRun> {
    let s = system(toml);
    s.cases
        .iter()
        .map(|c| run_component(&s, c, component).unwrap_or_else(|e| panic!("{}: {e}", c.name)))
        .collect()
}

#[test]
fn a_deployed_component_computes_what_was_simulated_bit_for_bit() {
    for (toml, component, samples) in [
        (SPEED, "controller", 301),
        (HEATER, "thermostat", 1201),
        (ROBOT, "controller", 1501),
    ] {
        for r in run_all(toml, component) {
            assert!(r.run.passed());
            assert_eq!(r.samples, samples, "{}", r.run.scenario);
            assert!(
                r.max_fuel > 0 && r.image.wasm.len() < 8192,
                "{}",
                r.image.wasm.len()
            );
        }
    }
}

/// Every operation and function, over inputs that reach their corners: the
/// waves of a continuous component drive a sampled one.
#[test]
fn every_function_agrees_between_simulation_and_payload() {
    let outputs = [
        "x + y",
        "x - y",
        "x * y",
        "x / (abs(y) + 1)",
        "-x",
        "x ^ 3",
        "abs(x)",
        "min(x, y)",
        "max(x, y, 0)",
        "sqrt(abs(x))",
        "floor(x)",
        "ceil(x)",
        "round(x * 3)",
        "sign(x)",
        "sin(x)",
        "cos(y)",
        "tan(x / 3)",
        "asin(clamp(x, -1, 1))",
        "acos(clamp(y, -1, 1))",
        "atan(x)",
        "atan2(x, y)",
        "tanh(x)",
        "exp(x)",
        "ln(abs(x) + 0.01)",
        "log10(y * y + 1)",
        "hypot(x, y)",
        "mod(x, 0.7)",
        "pow(abs(x) + 0.1, y)",
        "deadzone(x, 0.5)",
        "lerp(x, y, 0.25)",
        "table(x, -2, 1, 0, 0, 2, 5)",
        "if x > y and not (x < 0 or y == 0) then x else n",
    ];
    for group in outputs.chunks(8) {
        let ports: Vec<String> = (0..group.len())
            .map(|i| format!("{{ name = \"o{i}\" }}"))
            .collect();
        let lines: Vec<String> = group
            .iter()
            .enumerate()
            .map(|(i, e)| format!("o{i} = {e}"))
            .collect();
        let toml = format!(
            "schema_version = 1\nname = \"all\"\n\
             [[components]]\nname = \"waves\"\nkind = \"plant\"\n\
             outputs = [{{ name = \"x\" }}, {{ name = \"y\" }}]\n\
             equations = '''\nstate a = 0\nder a = 3\nx = 3 * sin(a)\ny = 2 * cos(a * 1.7)\n'''\n\
             [[components]]\nname = \"all\"\nkind = \"controller\"\nsample_ms = 10\n\
             inputs = [{{ name = \"y\" }}, {{ name = \"x\" }}, {{ name = \"bias\" }}]\n\
             outputs = [{}]\n\
             equations = '''\nstate n = 0.5\nnext n = n * 0.9 + x + bias\n{}\n'''\n\
             [[connections]]\nfrom = \"waves.x\"\nto = \"all.x\"\n\
             [[connections]]\nfrom = \"waves.y\"\nto = \"all.y\"\n\
             [[scenarios]]\nname = \"go\"\nt_end_s = 5.0\ninputs = {{ all.bias = 0.1 }}\n",
            ports.join(", "),
            lines.join("\n"),
        );
        for r in run_all(&toml, "all") {
            assert_eq!(r.run.stopped, None);
            assert!(r.samples > 500);
            let names: Vec<&str> = r.image.inputs.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(names, ["waves", "bias"]);
        }
    }
}

/// A component outside its assumptions answers with its safe values on the
/// node too.
#[test]
fn the_payload_guards_itself_like_the_simulation() {
    let weak = SPEED.replace("range = [-400.0, 400.0]", "range = [-50.0, 50.0]");
    let s = system(&weak);
    let r = run_component(&s, s.case("step_to_120").unwrap(), "controller").unwrap();
    assert!(!r.run.passed());
    assert!(r.samples > 100);
}

#[test]
fn the_parameters_of_a_scenario_are_in_its_image() {
    let runs = run_all(SPEED, "controller");
    assert_ne!(runs[0].image.sha256, runs[2].image.sha256);
    assert_eq!(runs[0].image.sha256, runs[1].image.sha256);
    let s = system(SPEED);
    let params = s.unit("controller").unwrap().param_values();
    assert_eq!(lower(&s, "controller", &params).unwrap(), runs[0].image);
}

/// Nothing is published before every input has arrived, and a message of
/// the wrong length is not one.
#[test]
fn the_payload_waits_for_all_of_its_inputs() {
    let s = system(SPEED);
    let params = s.unit("controller").unwrap().param_values();
    let image = lower(&s, "controller", &params).unwrap();
    let keys: Vec<&str> = image.keys().iter().map(|k| k.1).collect();
    assert_eq!(
        keys,
        [
            "app/speed_control/operator",
            "app/speed_control/motor",
            "app/speed_control/controller"
        ]
    );
    let binding = Binding::decode(&image.binding).unwrap();
    let compiled = Compiled::new(&image.wasm, Limits::default()).unwrap();
    let mut p =
        Payload::instantiate_bound(compiled, PlantDevice::default(), Some(&binding)).unwrap();
    let message = |v: &[f64]| -> Vec<u8> { v.iter().flat_map(|x| x.to_le_bytes()).collect() };
    let tick = |p: &mut Payload<PlantDevice>, now: u32| {
        p.device().published.clear();
        p.tick(now).unwrap();
        p.device().published.len()
    };
    assert_eq!(tick(&mut p, 10), 0);
    p.deliver(Key::new(keys[0]).unwrap(), &message(&[100.0]))
        .unwrap();
    assert_eq!(tick(&mut p, 20), 0);
    p.deliver(Key::new(keys[1]).unwrap(), &message(&[0.0]))
        .unwrap();
    assert_eq!(tick(&mut p, 30), 0);
    p.deliver(Key::new(keys[1]).unwrap(), &message(&[0.0, 0.0]))
        .unwrap();
    assert_eq!(tick(&mut p, 40), 1);
    // It holds what it has.
    assert_eq!(tick(&mut p, 50), 1);
    assert_eq!(p.device().published[0].1.len(), 8);
}

#[test]
fn what_is_not_for_a_node_is_refused_with_the_reason() {
    let s = system(SPEED);
    let refuse = |name: &str| match run_component(&s, &s.cases[0], name) {
        Err(ComponentError::Lower(e)) => e,
        other => panic!("{other:?}"),
    };
    assert_eq!(refuse("motor"), LowerError::NotSampled("motor".to_owned()));
    assert_eq!(refuse("nobody"), LowerError::Unknown("nobody".to_owned()));
    let fast = system(&SPEED.replace("sample_ms = 10", "sample_ms = 5"));
    let params = fast.unit("controller").unwrap().param_values();
    let why = lower(&fast, "controller", &params).unwrap_err().to_string();
    assert!(why.contains("from 10 ms"), "{why}");
    assert!(matches!(
        lower(&s, "controller", &[1.0]),
        Err(LowerError::Parameters { wants: 3, got: 1 })
    ));
}
