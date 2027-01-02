//! Making, editing, validating, simulating and deploying a model written
//! in equations, through the app's own controls.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_app::AludaApp;
use aluda_app::check::Standing;
use aluda_app::deploy::{
    Capabilities, DeployEvent, DeployOutcome, DeployState, FakeBackend, Template,
};
use aluda_app::examples::{ModelDomain, blank_model_source};
use aluda_verify::Verdict;
use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;

const SPEED: &str = include_str!("../../../models/speed_control.toml");

type App = Harness<'static, AludaApp>;

fn open(source: &str) -> App {
    let app = AludaApp::with_source(source.to_owned());
    with(app)
}

fn with(app: AludaApp) -> App {
    let mut h = Harness::builder()
        .with_size(egui::Vec2::new(2000.0, 1600.0))
        .with_accessibility_check(false)
        .build_ui_state(|ui, app: &mut AludaApp| app.show(ui), app);
    h.run_ok();
    h
}

fn press(h: &mut App, label: &str) {
    h.get_by_label(label).click();
    h.run_ok();
}

/// Behind the panes is the color of the theme, not the black that a window
/// starts with.
#[test]
fn the_workspace_has_the_color_of_the_theme() {
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        let mut h = open(SPEED);
        h.ctx.set_theme(theme);
        h.run_ok();
        let fill = h.ctx.global_style().visuals.panel_fill;
        let painted = h.output().shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => r.fill == fill && r.rect.size().min_elem() > 1500.0,
            _ => false,
        });
        assert!(painted, "{theme:?}");
    }
}

/// Types into a field in place of what it holds, and leaves it.
fn fill(h: &mut App, field: &str, text: &str) {
    h.get_by_label(field).focus();
    h.run_ok();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.run_ok();
    h.get_by_label(field).type_text(text);
    h.run_ok();
    h.key_press(egui::Key::Tab);
    h.run_ok();
}

/// Lets runs and proofs finish.
fn settle(h: &mut App) {
    for _ in 0..3000 {
        h.run_ok();
        if h.state().state.runner.in_flight() == 0 {
            h.run_ok();
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the work did not finish");
}

fn source(h: &App) -> &str {
    &h.state().state.source
}

/// AL-APP-09. From an empty model to one that runs and holds, without a
/// line of TOML.
#[test]
fn a_model_is_made_in_the_app() {
    let mut h = open(&blank_model_source("tank", ModelDomain::ControlLogic));
    press(&mut h, "Add source");
    press(&mut h, "Add controller");
    press(&mut h, "Add plant");

    // The controller: two inputs, its law and its promise.
    press(&mut h, "block controller");
    fill(&mut h, "name of controller.error", "wanted");
    press(&mut h, "Add input");
    fill(&mut h, "name of controller.input", "level");
    fill(&mut h, "range of controller.level from", "-100");
    fill(&mut h, "range of controller.level to", "100");
    fill(&mut h, "range of controller.wanted from", "-10");
    fill(&mut h, "range of controller.wanted to", "10");
    fill(
        &mut h,
        "equations of controller",
        "command = clamp(gain * (wanted - level), -5, 5)",
    );
    fill(&mut h, "promises of controller", "abs(command) <= 5");

    // Connect it: two ports in the diagram, and by name in the block.
    for (from, to) in [
        ("output source.target", "input controller.wanted"),
        ("output plant.level", "input controller.level"),
        ("output controller.command", "input plant.drive"),
    ] {
        press(&mut h, from);
        h.get_by_label_contains("click the input that");
        press(&mut h, to);
    }
    press(&mut h, "Scenarios");
    press(&mut h, "Add scenario");
    press(&mut h, "What it does");
    fill(&mut h, "source.target in scenario", "2");
    fill(&mut h, "duration of scenario", "10");
    fill(
        &mut h,
        "expectations of scenario",
        "abs(plant.level - 1) < 0.01",
    );

    let state = &h.state().state;
    assert!(state.diags.is_empty(), "{:?}\n{}", state.diags, source(&h));
    assert_eq!(state.view.as_ref().unwrap().wires.len(), 3);
    press(&mut h, "Run All");
    settle(&mut h);
    let run = h.state().state.model_run("scenario").expect("it ran");
    assert!(run.run.passed(), "{:?}", run.run.expect);
    h.get_by_label_contains("runs: 1 pass");
    // What the check is about is on the Scope.
    assert_eq!(h.state().state.enabled_signals, ["plant.level"]);

    press(&mut h, "Validate");
    press(&mut h, "Validate model");
    settle(&mut h);
    h.get_by_label_contains("The model holds");
}

/// AL-APP-10. An edit in the app is one in the file, leaves the rest of it
/// alone, and can be taken back.
#[test]
fn edits_change_the_file_and_can_be_undone() {
    let mut h = open(SPEED);
    press(&mut h, "block controller");
    fill(&mut h, "value of controller.kp", "0.1");
    let edited = SPEED.replace("value = 0.08", "value = 0.1");
    assert_eq!(source(&h), edited);
    fill(&mut h, "name of controller.volts", "u");
    assert!(source(&h).contains("from = \"controller.u\""));
    assert!(h.state().state.diags.is_empty());

    press(&mut h, "Undo");
    assert_eq!(source(&h), edited);
    press(&mut h, "Undo");
    assert_eq!(source(&h), SPEED);
    press(&mut h, "Redo");
    assert_eq!(source(&h), edited);

    // A refused edit says why and changes nothing.
    fill(&mut h, "name of controller", "motor");
    assert_eq!(source(&h), edited);
    assert!(h.query_all_by_label_contains("already").count() > 0);
}

/// Letters typed in a row are one edit, and a mistake is shown in the
/// block that has it.
#[test]
fn equations_are_checked_while_they_are_typed() {
    let mut h = open(SPEED);
    press(&mut h, "block controller");
    fill(
        &mut h,
        "equations of controller",
        "volts = kp * (target - sped)",
    );
    let state = &h.state().state;
    assert!(state.system.is_none());
    assert!(state.is_faulty("controller") && !state.is_faulty("motor"));
    assert!(h.query_all_by_label_contains("sped").count() >= 1);
    press(&mut h, "Undo");
    assert_eq!(source(&h), SPEED);

    // A function from the palette lands in the equations.
    press(&mut h, "atan2");
    assert!(source(&h).contains("atan2("));
}

/// AL-APP-11. A model that does not hold is shown with the values that
/// break it, and is not deployed; once it is put right it can be.
#[test]
fn only_a_model_that_holds_can_be_deployed() {
    let backend = FakeBackend::scripted(
        Capabilities::ALL,
        vec![DeployEvent::Done(DeployOutcome {
            version: Some(3),
            ..DeployOutcome::default()
        })],
    );
    let requests = backend.requests();
    let weak = SPEED.replace("\"abs(volts) <= vmax\"", "\"abs(volts) <= 9\"");
    assert_ne!(weak, SPEED);
    let mut app = AludaApp::with_source(weak);
    let template = Template::from_bytes("none", Vec::new());
    app.state.deploy = DeployState::with(Box::new(backend), template);
    let mut h = with(app);

    press(&mut h, "Deploy");
    press(&mut h, "Validate model");
    settle(&mut h);
    let standing = Standing::of(&h.state().state);
    assert!(matches!(standing, Standing::Fails(_)), "{standing:?}");
    let broken = |h: &App| {
        let check = &h.state().state.check;
        let mut all = check.findings();
        all.any(|f| matches!(f.verdict, Verdict::Fails(_)))
    };
    assert!(broken(&h));
    press(&mut h, "Build payload");
    assert!(h.state().state.deploy.generated.is_none());
    press(&mut h, "Validate");
    h.get_by_label_contains("breaks with");

    press(&mut h, "block controller");
    let promises = "abs(volts) <= vmax\nif target > speed and integ >= 0 then volts >= 0 else true";
    fill(&mut h, "promises of controller", promises);
    press(&mut h, "Deploy");
    h.get_by_label_contains("changed since");
    press(&mut h, "Validate model");
    settle(&mut h);
    press(&mut h, "Build payload");
    let state = &h.state().state;
    let built = state.deploy.generated.as_ref().expect("a payload");
    let params = [0.08, 0.9, 12.0];
    let system = state.system.as_ref().unwrap();
    let image = aluda_lower::lower(system, "controller", &params).unwrap();
    assert_eq!(
        (&built.image, &built.binding),
        (&image.wasm, &image.binding)
    );
    h.get_by_label_contains("app/speed_control/motor: motor.speed, motor.current");
    press(&mut h, "Sign and upload");
    h.get_by_label("deployed");
    assert_eq!(requests.borrow()[0].image, image.wasm);

    // An edit takes the payload back.
    press(&mut h, "block controller");
    fill(&mut h, "value of controller.ki", "1");
    press(&mut h, "Deploy");
    assert!(h.state().state.deploy.generated.is_none());
}

/// AL-APP-12. Every example opens, runs and holds.
#[test]
fn the_examples_in_equations_hold() {
    for example in aluda_app::examples::EXAMPLES {
        let mut h = open(example.source);
        if h.state().state.system.is_none() {
            continue;
        }
        press(&mut h, "Validate");
        press(&mut h, "Validate model");
        settle(&mut h);
        let standing = Standing::of(&h.state().state);
        assert!(standing.may_deploy(), "{}: {standing:?}", example.title);
    }
}

/// A block goes where it is dragged, and the file remembers.
#[test]
fn a_dragged_block_stays_where_it_is_put() {
    let mut h = open(SPEED);
    let from = h.get_by_label("block motor").rect().center();
    let to = from + egui::vec2(-60.0, 80.0);
    h.drag_at(from);
    h.run_ok();
    for step in 1..=4 {
        h.hover_at(from + (to - from) * (step as f32 / 4.0));
        h.run_ok();
    }
    h.drop_at(to);
    h.run_ok();
    assert!(source(&h).contains("at = ["), "{}", source(&h));
    let now = h.get_by_label("block motor").rect().center();
    assert!(now.distance(to) < 8.0, "{now:?} is not {to:?}");
    assert!(h.state().state.diags.is_empty());

    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    h.run_ok();
    assert_eq!(source(&h), SPEED);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Y);
    h.run_ok();
    assert_ne!(source(&h), SPEED);
}

/// A scenario gets a parameter of its own, which is then used and can be
/// taken back.
#[test]
fn a_scenario_changes_a_parameter() {
    let mut h = open(SPEED);
    press(&mut h, "Scenarios");
    h.get_all_by_label("What it does").next().unwrap().click();
    h.run_ok();
    h.get_by_value("Change a parameter").click();
    h.run_ok();
    press(&mut h, "controller.vmax");
    fill(&mut h, "controller.vmax in step_to_120", "1");
    assert!(source(&h).contains("{ path = \"controller.vmax\", value = 1"));
    press(&mut h, "Run All");
    settle(&mut h);
    let passed = |h: &App| {
        let run = h.state().state.model_run("step_to_120").unwrap();
        run.run.passed()
    };
    assert!(!passed(&h), "one volt does not turn the motor that fast");
    assert!(h.query_all_by_label_contains("missed: ").count() > 0);

    press(&mut h, "remove controller.vmax from step_to_120");
    press(&mut h, "Run All");
    settle(&mut h);
    assert!(passed(&h));
    for _ in 0..3 {
        press(&mut h, "Undo");
    }
    assert_eq!(source(&h), SPEED);
}

/// What feeds an input can be chosen in the block, and a block can be
/// deleted from the diagram with what hangs on it.
#[test]
fn wires_and_blocks_are_changed_by_menu() {
    let mut h = open(SPEED);
    press(&mut h, "Block");
    press(&mut h, "motor");
    press(&mut h, "source of motor.load");
    press(&mut h, "operator.target");
    let wires = |h: &App| h.state().state.view.as_ref().unwrap().wires.len();
    assert_eq!(wires(&h), 4);
    press(&mut h, "source of motor.load");
    press(&mut h, "the scenario");
    assert_eq!(wires(&h), 3);

    h.get_by_label("block operator").click_secondary();
    h.run_ok();
    // The other one is in the Block pane, and about the motor.
    h.get_all_by_label("Delete block").last().unwrap().click();
    h.run_ok();
    assert_eq!(wires(&h), 2);
    let view = h.state().state.view.as_ref().unwrap();
    assert!(view.blocks.iter().all(|b| b.name != "operator"));
}

/// The diagram moves and zooms under the pointer, and can be fitted again.
#[test]
fn the_diagram_zooms_and_fits() {
    let mut h = open(SPEED);
    let width = |h: &App| h.get_by_label("block motor").rect().width();
    let fitted = h.get_by_label("block motor").rect();
    h.get_by_label("block motor").hover();
    h.run_ok();
    h.event(egui::Event::Zoom(0.5));
    h.run_ok();
    assert!((width(&h) / fitted.width() - 0.5).abs() < 0.01);
    press(&mut h, "Show all");
    assert!((width(&h) - fitted.width()).abs() < 1.0);
}

/// A wire is drawn by dragging an output onto an input, and comes off by
/// the input's menu. Dropped anywhere else it is no wire.
#[test]
fn a_wire_is_dragged_from_output_to_input() {
    let mut h = open(SPEED);
    let wires = |h: &App| h.state().state.view.as_ref().unwrap().wires.len();
    let at = |h: &App, port: &str| h.get_by_label(port).rect().center();
    let drag = |h: &mut App, from: egui::Pos2, to: egui::Pos2| {
        h.drag_at(from);
        h.run_ok();
        h.hover_at(from + (to - from) * 0.5);
        h.run_ok();
        h.hover_at(to);
        h.run_ok();
        h.drop_at(to);
        h.run_ok();
    };
    let from = at(&h, "output operator.target");
    let load = at(&h, "input motor.load");
    drag(&mut h, from, load + egui::vec2(0.0, 120.0));
    assert_eq!(source(&h), SPEED);
    drag(&mut h, from, load);
    assert_eq!(wires(&h), 4, "{}", source(&h));
    h.get_by_label("input motor.load").click_secondary();
    h.run_ok();
    press(&mut h, "Disconnect");
    assert_eq!(wires(&h), 3);
}
