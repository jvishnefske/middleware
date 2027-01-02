//! Edits change what they are about and nothing else in the file.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_edit::{Contract, Editor, ParamView, PortView, Side, Starter, block_at};
use aluda_model::{Diag, Severity};

const SPEED: &str = include_str!("../../../models/speed_control.toml");
const HEATER: &str = include_str!("../../../models/heater.toml");
const ROBOT: &str = include_str!("../../../models/robot.toml");
const THERMOSTAT: &str = include_str!("../../../models/thermostat.toml");

fn open(source: &str) -> Editor {
    Editor::open(source).unwrap_or_else(|e| panic!("{e}"))
}

/// Everything wrong with a model file.
fn problems(source: &str) -> Vec<Diag> {
    let (model, mut diags) = aluda_model::parse_with_diags(source);
    if let Some(model) = &model {
        diags.extend(aluda_ir::check(model).diags);
    }
    diags
}

/// Makes one edit and gives the file and the lines that the edit took out
/// and put in.
fn edit(source: &str, make: impl FnOnce(&mut Editor)) -> (String, Vec<String>, Vec<String>) {
    let mut e = open(source);
    make(&mut e);
    let after = e.text();
    let mut old: Vec<&str> = source.lines().collect();
    let mut new: Vec<&str> = after.lines().collect();
    while old.first().is_some_and(|l| new.first() == Some(l)) {
        old.remove(0);
        new.remove(0);
    }
    while old.last().is_some_and(|l| new.last() == Some(l)) {
        old.pop();
        new.pop();
    }
    let own = |l: Vec<&str>| l.into_iter().map(str::to_owned).collect();
    let lines = (own(old), own(new));
    (after, lines.0, lines.1)
}

#[test]
fn opening_a_file_changes_nothing_in_it() {
    for source in [SPEED, HEATER, ROBOT, THERMOSTAT] {
        assert_eq!(open(source).text(), source);
    }
}

#[test]
fn an_edit_changes_only_its_own_line() {
    let gain = ParamView {
        name: "kp".to_owned(),
        value: 0.1,
        unit: "V*s/rad".to_owned(),
        range: Some((0.0, 0.5)),
    };
    let (_, old, new) = edit(SPEED, |e| e.set_param("controller", &gain).unwrap());
    assert_eq!(old.len(), 1);
    assert_eq!(new, [old[0].replace("0.08", "0.1")]);
    assert!(new[0].ends_with("# volts per rad/s of error"));

    let (_, old, new) = edit(SPEED, |e| {
        e.set_sample_ms("controller", Some(20)).unwrap();
    });
    assert_eq!((&*old[0], &*new[0]), ("sample_ms = 10", "sample_ms = 20"));

    let (_, old, new) = edit(SPEED, |e| {
        e.set_input("step_to_120", "operator.target", Some(50.0))
            .unwrap();
    });
    assert_eq!(old, ["inputs = { operator.target = 120.0 }"]);
    assert_eq!(new, ["inputs = { operator.target = 50.0 }"]);

    let lines = ["abs(volts) <= vmax", "volts == volts"];
    let (_, old, new) = edit(SPEED, |e| {
        e.set_contract("controller", Contract::Ensures, &lines)
            .unwrap();
    });
    assert_eq!(old.len(), 1);
    assert_eq!(new, ["  \"volts == volts\","]);

    let (_, old, new) = edit(SPEED, |e| e.place("motor", (40.0, 20.5)).unwrap());
    assert!(old.is_empty());
    assert_eq!(new, ["at = [40.0, 20.5]"]);
}

#[test]
fn a_new_row_leaves_the_comments_where_they_belong() {
    let (after, old, new) = edit(SPEED, |e| {
        assert_eq!(e.add_param("controller").unwrap(), "p");
    });
    assert!(old.is_empty(), "{old:?}");
    assert_eq!(new, ["  { name = \"p\", value = 1.0 },"]);
    let (back, ..) = edit(&after, |e| e.remove_param("controller", "p").unwrap());
    assert_eq!(back, SPEED);

    // The comment behind a row goes with it, and the one before it stays.
    let (_, old, new) = edit(SPEED, |e| e.remove_param("controller", "ki").unwrap());
    assert_eq!(old.len(), 1);
    assert!(old[0].contains("volts per rad of error"), "{old:?}");
    assert!(new.is_empty(), "{new:?}");
    let (after, ..) = edit(SPEED, |e| e.remove_param("controller", "vmax").unwrap());
    assert!(!after.contains("supply voltage") && after.contains("volts per rad of error"));
}

#[test]
fn a_renamed_part_is_renamed_everywhere() {
    for (source, old, new) in [
        (SPEED, "controller", "pi"),
        (SPEED, "motor", "machine"),
        (HEATER, "thermostat", "regulator"),
    ] {
        let (after, ..) = edit(source, |e| e.rename_block(old, new).unwrap());
        assert!(problems(&after).is_empty(), "{:?}", problems(&after));
        assert!(open(&after).view().block(old).is_none());
    }
    let (after, ..) = edit(SPEED, |e| {
        e.rename_port("motor", Side::Output, "speed", "omega")
            .unwrap();
        e.rename_port("motor", Side::Input, "load", "drag").unwrap();
        e.rename_param("controller", "vmax", "supply").unwrap();
        e.rename_scenario("weak_supply", "low").unwrap();
    });
    assert!(problems(&after).is_empty(), "{:?}", problems(&after));
    for part in [
        "der   omega = (k * current - b * omega - drag) / j",
        "from = \"motor.omega\"",
        "abs(motor.omega - 120) < 1",
        "motor.drag = 0.02",
        "path = \"controller.supply\"",
        "name = \"low\"",
        // The controller has a `speed` of its own, which is another name.
        "err   = target - speed",
    ] {
        assert!(after.contains(part), "no {part} in {after}");
    }
}

#[test]
fn a_name_that_would_mean_two_things_is_refused() {
    let mut e = open(SPEED);
    let why = |r: Result<(), aluda_edit::Refused>| r.unwrap_err().to_string();
    assert!(why(e.rename_block("motor", "controller")).contains("already"));
    assert!(why(e.rename_block("motor", "a b")).contains("letters"));
    assert!(why(e.rename_block("nobody", "x")).contains("no component"));
    // `err` is a name inside the equations.
    let port = e.rename_port("controller", Side::Input, "speed", "err");
    assert!(why(port).contains("already"));
    assert!(why(e.rename_scenario("weak_supply", "step_to_120")).contains("already"));
    assert_eq!(e.text(), SPEED);
    let mut e = open(THERMOSTAT);
    let port = e.view().block("thermostat").unwrap().inputs[0].name.clone();
    let machine = e.rename_port("thermostat", Side::Input, &port, "x");
    assert!(why(machine).contains("state machine"));
    assert_eq!(e.text(), THERMOSTAT);
}

#[test]
fn what_is_removed_takes_its_references_along() {
    let (after, ..) = edit(SPEED, |e| e.remove_block("operator").unwrap());
    assert!(!after.contains("from = \"operator.target\""));
    assert!(!after.contains("operator.target ="));
    assert!(after.contains("inputs = { motor.load = 0.02 }"), "{after}");
    let (after, ..) = edit(SPEED, |e| {
        e.remove_port("controller", Side::Input, "speed").unwrap();
        e.remove_param("controller", "vmax").unwrap();
    });
    assert!(!after.contains("to = \"controller.speed\""));
    assert!(!after.contains("overrides"), "{after}");
}

#[test]
fn a_model_can_be_made_from_nothing() {
    let mut e = open("schema_version = 1\nname = \"made\"\ncomponents = []\n");
    let target = e.add_block(Starter::Source, Some((0.0, 0.0)));
    let controller = e.add_block(Starter::Controller, Some((200.0, 0.0)));
    let plant = e.add_block(Starter::Plant, Some((400.0, 0.0)));
    let second = e.add_block(Starter::Plant, None);
    assert_eq!(second, "plant_2");
    assert_eq!(e.view().block(&second).unwrap().outputs[0].name, "level_2");
    e.remove_block(&second).unwrap();

    e.rename_port(&controller, Side::Input, "error", "wanted")
        .unwrap();
    let level = e.add_port(&controller, Side::Input).unwrap();
    e.rename_port(&controller, Side::Input, &level, "level")
        .unwrap();
    let law = "command = clamp(gain * (wanted - level), -5, 5)";
    e.set_equations(&controller, law).unwrap();
    e.set_contract(&controller, Contract::Ensures, &["abs(command) <= 5"])
        .unwrap();
    for (from, to) in [
        (format!("{target}.target"), format!("{controller}.wanted")),
        (format!("{plant}.level"), format!("{controller}.level")),
        (format!("{controller}.command"), format!("{plant}.drive")),
    ] {
        e.connect(&from, &to).unwrap();
    }
    let scenario = e.add_scenario();
    e.set_duration(&scenario, 10.0).unwrap();
    e.set_input(&scenario, &format!("{target}.target"), Some(2.0))
        .unwrap();
    e.set_expect(&scenario, &[&format!("abs({plant}.level - 1) < 0.01")])
        .unwrap();

    let source = e.text();
    assert!(
        problems(&source).is_empty(),
        "{:?}\n{source}",
        problems(&source)
    );
    let model = aluda_model::parse(&source).unwrap();
    let system = aluda_ir::check(&model).system.unwrap();
    assert_eq!((system.units.len(), system.cases.len()), (3, 1));
}

#[test]
fn every_part_of_a_port_can_be_set_and_taken_back() {
    let port = PortView {
        name: "current".to_owned(),
        unit: "mA".to_owned(),
        range: Some((-5.0, 5.0)),
        safe: Some(0.0),
        condition: false,
    };
    let (after, old, new) = edit(SPEED, |e| {
        e.set_port("motor", Side::Output, &port).unwrap();
    });
    assert_eq!((old.len(), new.len()), (1, 1));
    assert_eq!(open(&after).view().block("motor").unwrap().outputs[1], port);
    let bare = PortView {
        name: "current".to_owned(),
        unit: "A".to_owned(),
        ..PortView::default()
    };
    let (back, ..) = edit(&after, |e| {
        e.set_port("motor", Side::Output, &bare).unwrap();
    });
    assert_eq!(back, SPEED);
}

#[test]
fn connections_keep_one_source_to_an_input() {
    let mut e = open(SPEED);
    assert!(e.connect("motor.speed", "motor.speed").is_err());
    assert!(e.connect("motor.volts", "motor.volts").is_err());
    e.connect("motor.current", "controller.speed").unwrap();
    assert_eq!(e.view().wires.len(), 3);
    assert_eq!(
        e.view().source_of("controller.speed"),
        Some("motor.current")
    );
    e.disconnect("controller.speed");
    assert_eq!(e.view().source_of("controller.speed"), None);
}

/// Parameters written the compact way have no room for a unit.
#[test]
fn compact_parameters_become_a_list_when_they_need_to() {
    let source = "schema_version = 1\nname = \"m\"\n\n[[components]]\nname = \"c\"\nkind = \"k\"\n\
                  outputs = [{ name = \"y\" }]\n\n[components.params]\n# the slope\na = 2\n\
                  b = 3.5 # the offset\n";
    let mut e = open(source);
    let mut a = e.view().block("c").unwrap().params[0].clone();
    a.value = 4.0;
    e.set_param("c", &a).unwrap();
    assert!(e.text().contains("a = 4.0\nb = 3.5 # the offset"));
    a.unit = "m".to_owned();
    e.set_param("c", &a).unwrap();
    let text = e.text();
    for part in ["# the slope", "# the offset", "unit = \"m\"", "value = 3.5"] {
        assert!(text.contains(part), "{text}");
    }
    assert!(aluda_model::parse(&text).is_ok(), "{text}");
}

#[test]
fn a_file_with_a_mistake_can_still_be_edited() {
    let broken = SPEED.replace("kind = \"plant\"", "knid = \"plant\"");
    let errors = problems(&broken);
    assert!(errors.iter().any(|d| d.severity == Severity::Error));
    let (after, ..) = edit(&broken, |e| {
        assert_eq!(e.view().blocks.len(), 3);
        e.set_kind("motor", "plant").unwrap();
    });
    assert!(aluda_model::parse(&after).is_ok());
    assert!(Editor::open("name = ").is_err());
}

#[test]
fn a_place_in_the_file_belongs_to_a_component() {
    for (text, block) in [
        ("schema_version", None),
        ("integ + ki", Some("controller")),
        ("kind = \"plant\"", Some("motor")),
        ("k * current - b", Some("motor")),
        ("abs(motor.speed + 80)", None),
    ] {
        let at = SPEED.find(text).unwrap();
        assert_eq!(block_at(SPEED, at).as_deref(), block, "{text}");
    }
}

#[test]
fn a_scenario_can_have_parameters_of_its_own() {
    let list = |e: &Editor, name: &str| {
        let view = e.view();
        let s = view.scenarios.iter().find(|s| s.name == name).unwrap();
        s.overrides.clone()
    };
    let (after, old, new) = edit(SPEED, |e| {
        e.set_override("step_to_120", "controller.kp", Some(0.1))
            .unwrap();
    });
    assert_eq!((old.len(), new.len()), (0, 3), "{new:?}");
    assert!(problems(&after).is_empty(), "{:?}", problems(&after));

    let mut e = open(&after);
    let kp = || "controller.kp".to_owned();
    assert_eq!(list(&e, "step_to_120"), [(kp(), 0.1)]);
    e.set_override("step_to_120", "controller.kp", Some(0.2))
        .unwrap();
    assert_eq!(list(&e, "step_to_120"), [(kp(), 0.2)]);
    e.set_override("step_to_120", "controller.kp", None)
        .unwrap();
    assert!(list(&e, "step_to_120").is_empty());
    assert!(e.set_override("nowhere", "controller.kp", None).is_err());
    for wrong in [f64::NAN, f64::INFINITY] {
        let refused = e.set_override("step_to_120", "controller.kp", Some(wrong));
        assert!(refused.is_err());
    }

    // Also where they are tables of their own.
    let tables = format!(
        "{SPEED}\n[[scenarios]]\nname = \"own\"\nt_end_s = 1\n\n\
         [[scenarios.overrides]]\npath = \"controller.kp\"\nvalue = 0.3\n"
    );
    let mut e = open(&tables);
    e.set_override("own", "controller.ki", Some(0.5)).unwrap();
    e.set_override("own", "controller.kp", None).unwrap();
    assert_eq!(list(&e, "own"), [("controller.ki".to_owned(), 0.5)]);
    assert!(problems(&e.text()).is_empty(), "{}", e.text());
}

#[test]
fn a_removed_scenario_is_gone_and_a_sweep_of_it_is_reported() {
    let mut e = open(ROBOT);
    let sweep = aluda_model::parse(ROBOT).unwrap().sweeps[0]
        .scenario
        .clone();
    e.remove_scenario(&sweep).unwrap();
    assert!(e.view().scenarios.iter().all(|s| s.name != sweep));
    assert!(e.remove_scenario(&sweep).is_err());
    assert!(!problems(&e.text()).is_empty());
}

#[test]
fn the_functions_of_a_model_come_before_its_tables() {
    let functions = ["half(x) = x / 2", "quarter(x) = half(half(x))"];
    for source in [HEATER, SPEED] {
        let mut e = open(source);
        e.set_functions(&functions);
        let after = open(&e.text()).view();
        assert_eq!(after.functions, functions);
        e.set_functions(&[]);
        assert!(open(&e.text()).view().functions.is_empty());
    }
}
