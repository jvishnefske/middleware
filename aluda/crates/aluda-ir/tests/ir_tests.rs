#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_ir::{BlockId, lower};

const ROBOT: &str = include_str!("../../../models/robot.toml");

fn parse(src: &str) -> aluda_model::Model {
    aluda_model::parse(src).expect("model must parse")
}

#[test]
fn recorder_name_table_preserves_source_signal_names() {
    // Auto-naming: absent `signal` takes the SOURCE port name; an explicit
    // `signal` name is preserved verbatim.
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

[[connections]]
from = "a.o2"
to = "b.i2"
signal = "speed"
"#;
    let ir = lower(&parse(src)).expect("lowering must succeed");
    let names: Vec<&str> = ir.signals.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["o1", "speed"]);
    assert_eq!(ir.signals[0].source.1, "o1");
    assert_eq!(ir.signals[1].source.1, "o2");

    // The robot model's recorder name table preserves all source port names.
    let ir = lower(&parse(ROBOT)).expect("robot model must lower");
    let names: Vec<&str> = ir.signals.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["x", "y", "theta", "w_r", "w_l"]);
    for sig in &ir.signals {
        assert_eq!(sig.name, sig.source.1, "auto-named from source port");
    }
}

#[test]
fn block_order_is_stable_topological() {
    // Controller is declared FIRST, but the only ordering edge that survives
    // (plant -> controller; edges into the stateful plant are dropped) forces
    // the plant ahead of it.
    let src = r#"
schema_version = 1
name = "m"

[[components]]
name = "ctl"
kind = "controller"
inputs = [{ name = "x" }]
outputs = [{ name = "u" }]

[[components]]
name = "veh"
kind = "plant"
inputs = [{ name = "u" }]
outputs = [{ name = "x" }]

[[connections]]
from = "veh.x"
to = "ctl.x"

[[connections]]
from = "ctl.u"
to = "veh.u"
"#;
    let ir = lower(&parse(src)).expect("plant <-> controller cycle must lower");
    let order: Vec<&str> = ir.blocks.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(order, vec!["veh", "ctl"]);
    for (i, b) in ir.blocks.iter().enumerate() {
        assert_eq!(b.id, BlockId(i as u32), "ids match topological position");
    }

    // Ties (no ordering constraints) are broken by declaration order, and the
    // result is identical on repeated lowering (determinism).
    let src = r#"
schema_version = 1
name = "m"

[[components]]
name = "c"
kind = "controller"

[[components]]
name = "b"
kind = "controller"

[[components]]
name = "a"
kind = "controller"
"#;
    let model = parse(src);
    let ir1 = lower(&model).expect("must lower");
    let ir2 = lower(&model).expect("must lower");
    let order: Vec<&str> = ir1.blocks.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(
        order,
        vec!["c", "b", "a"],
        "ties broken by declaration order"
    );
    assert_eq!(ir1, ir2, "lowering is deterministic");

    // Robot model: plant before controller.
    let ir = lower(&parse(ROBOT)).expect("robot model must lower");
    let order: Vec<&str> = ir.blocks.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(order, vec!["plant", "controller"]);
}

#[test]
fn per_signal_log_flags_survive_lowering() {
    let src = r#"
schema_version = 1
name = "m"

[[components]]
name = "a"
kind = "plant"
outputs = [{ name = "hidden", log = false }, { name = "seen" }]

[[components]]
name = "b"
kind = "controller"
inputs = [{ name = "i1" }, { name = "i2" }]

[[connections]]
from = "a.hidden"
to = "b.i1"

[[connections]]
from = "a.seen"
to = "b.i2"
"#;
    let ir = lower(&parse(src)).expect("must lower");
    let hidden = ir.signals.iter().find(|s| s.name == "hidden").unwrap();
    let seen = ir.signals.iter().find(|s| s.name == "seen").unwrap();
    assert!(!hidden.log, "log = false survives lowering");
    assert!(seen.log, "default log = true survives lowering");

    // Robot model: every signal logs by default.
    let ir = lower(&parse(ROBOT)).expect("robot model must lower");
    assert!(ir.signals.iter().all(|s| s.log));
}

#[test]
fn algebraic_loop_between_stateless_blocks_is_error() {
    let src = r#"
schema_version = 1
name = "m"

[[components]]
name = "f"
kind = "controller"
inputs = [{ name = "in" }]
outputs = [{ name = "f_out" }]

[[components]]
name = "g"
kind = "controller"
inputs = [{ name = "in" }]
outputs = [{ name = "g_out" }]

[[connections]]
from = "f.f_out"
to = "g.in"

[[connections]]
from = "g.g_out"
to = "f.in"
"#;
    let diags = lower(&parse(src)).expect_err("stateless cycle must fail");
    assert!(
        diags.iter().any(|d| d.code == "algebraic-loop"),
        "{diags:#?}"
    );
}

#[test]
fn params_are_flattened_with_dotted_paths() {
    let ir = lower(&parse(ROBOT)).expect("robot model must lower");
    let lookup = |path: &str| -> f64 {
        ir.params
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, v)| *v)
            .unwrap_or(f64::NAN)
    };
    assert!((lookup("plant.r") - 0.05).abs() < 1e-12);
    assert!((lookup("plant.track") - 0.30).abs() < 1e-12);
    assert!((lookup("controller.kv") - 0.8).abs() < 1e-12);
    assert!((lookup("controller.kw") - 3.0).abs() < 1e-12);
    assert!((lookup("controller.vmax") - 0.5).abs() < 1e-12);
    assert!((lookup("controller.wmax") - 12.0).abs() < 1e-12);
    assert!((lookup("controller.rho_gate") - 0.05).abs() < 1e-12);
}

#[test]
fn signal_unit_propagates_from_port() {
    // PDR 1a/3a: the SOURCE port's declared unit rides along on the signal
    // so the app can label plots and group Scope axes by unit.
    let src = r#"
schema_version = 1
name = "m"

[[components]]
name = "a"
kind = "plant"
outputs = [
  { name = "x", unit = "m" },
  { name = "flag" },
]

[[components]]
name = "b"
kind = "controller"
inputs = [{ name = "i1" }, { name = "i2" }]

[[connections]]
from = "a.x"
to = "b.i1"
signal = "pos"

[[connections]]
from = "a.flag"
to = "b.i2"
"#;
    let ir = lower(&parse(src)).expect("must lower");
    let pos = ir.signals.iter().find(|s| s.name == "pos").unwrap();
    assert_eq!(
        pos.unit.as_deref(),
        Some("m"),
        "unit comes from the source port even under an explicit signal name"
    );
    let flag = ir.signals.iter().find(|s| s.name == "flag").unwrap();
    assert_eq!(flag.unit, None, "unitless ports lower to unit = None");

    // The annotated robot model: every signal carries its port's unit, and
    // the AL-IR-01 name-preservation table is unchanged.
    let ir = lower(&parse(ROBOT)).expect("robot model must lower");
    let names: Vec<&str> = ir.signals.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["x", "y", "theta", "w_r", "w_l"]);
    let unit = |n: &str| {
        ir.signals
            .iter()
            .find(|s| s.name == n)
            .and_then(|s| s.unit.as_deref())
    };
    assert_eq!(unit("x"), Some("m"));
    assert_eq!(unit("y"), Some("m"));
    assert_eq!(unit("theta"), Some("rad"));
    assert_eq!(unit("w_r"), Some("rad/s"));
    assert_eq!(unit("w_l"), Some("rad/s"));
}
