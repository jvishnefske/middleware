//! egui_kittest UI tests for the aluda editor (native only; driven through
//! accesskit queries, no wgpu snapshot rendering).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_app::AludaApp;
use aluda_model::Severity;
use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;

/// Harness over the full production UI ([`AludaApp::show`]).
///
/// The accessibility completeness check is disabled: panes contain
/// intentionally unnamed widgets (the plot, grid filler labels); the tests
/// only need the query tree, which is built regardless.
fn harness(app: AludaApp) -> Harness<'static, AludaApp> {
    Harness::builder()
        .with_size(egui::Vec2::new(1400.0, 900.0))
        .with_accessibility_check(false)
        .build_ui_state(|ui, app: &mut AludaApp| app.show(ui), app)
}

#[test]
fn app_loads_robot_model() {
    let mut h = harness(AludaApp::default());
    h.run_ok();

    let state = &h.state().state;
    assert!(state.model.is_some(), "default model must parse");
    assert!(state.ir.is_some(), "default model must lower");
    assert!(
        !state.diags.iter().any(|d| d.severity == Severity::Error),
        "default model must have no error diags: {:?}",
        state.diags
    );

    // The ModelTree pane shows the robot blocks as `name (kind)` headers.
    h.get_by_label_contains("plant (plant)");
    h.get_by_label_contains("controller (controller)");
}

/// A model whose only defect is a connection into a port that does not
/// exist: `parse_with_diags` emits a spanned `dangling-connection` error.
const DANGLING_SRC: &str = r#"schema_version = 1
name = "broken_model"

[[components]]
name = "a"
kind = "plant"
outputs = [{ name = "out" }]

[[components]]
name = "b"
kind = "controller"
inputs = [{ name = "inp" }]

[[connections]]
from = "a.out"
to = "b.nope"
"#;

#[test]
fn issues_panel_shows_diag() {
    let mut h = harness(AludaApp::with_source(DANGLING_SRC.to_owned()));
    h.run_ok();

    let span_text = {
        let state = &h.state().state;
        let diag = state
            .diags
            .iter()
            .find(|d| d.code == "dangling-connection")
            .expect("dangling-connection diag must be reported");
        let span = diag.span.clone().expect("the diag must carry a span");
        format!("{}..{}", span.start, span.end)
    };

    // The Issues pane lists the code and the span (byte range + line:col).
    h.get_by_label_contains("dangling-connection");
    h.get_by_label_contains(&span_text);
}

/// Bring up the Scenarios tab, click Run All and pump frames (bounded)
/// until all four reference runs have landed in the app state.
fn run_all_scenarios(h: &mut Harness<'static, AludaApp>) {
    h.get_by_label("Scenarios").click();
    h.run_ok();
    h.get_by_label("Run All").click();
    let mut done = false;
    for _ in 0..1000 {
        h.run_ok();
        if h.state().state.results.len() == 4 && h.state().state.runner.in_flight() == 0 {
            done = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(done, "Run All did not finish within the pump budget");
    h.run_ok();
}

#[test]
fn scenarios_show_verdicts() {
    let mut h = harness(AludaApp::default());
    h.run_ok();
    run_all_scenarios(&mut h);

    // tc3_weak_motors must NOT converge per spec §4.3 / RL-012, so its
    // verdict is the amber "expected fail (pass)" — not an error.
    h.get_by_label_contains("expected fail");

    // tc1/tc2/tc4 converge: three rows carry the exact green "pass"
    // marker ("expected fail (pass)" is a different, longer label).
    let n_pass = h.get_all_by_label("pass").count();
    assert_eq!(n_pass, 3, "expected pass markers for tc1/tc2/tc4");

    // tc3 saturates the wheel command for its entire run (golden n_lim =
    // 1500 = t_end/Ts): its row carries the explicit saturation note.
    h.get_by_label_contains("saturated all run");
}

#[test]
fn status_bar_reports_run_results() {
    let mut h = harness(AludaApp::default());
    h.run_ok();

    // Before any run the status line covers the model only — scoped
    // wording, not the old blanket "no issues".
    h.get_by_label_contains("model: ok");
    assert!(
        h.query_by_label_contains("runs:").is_none(),
        "no runs summary before any run exists"
    );

    run_all_scenarios(&mut h);

    // After Run All the status line adds the verdict summary: tc1/tc2/tc4
    // pass, tc3 is the spec-expected failure, nothing actually FAILs.
    h.get_by_label_contains("runs: 3 pass · 0 fail · 1 expected-fail");
}

#[test]
fn scope_groups_by_unit() {
    let mut h = harness(AludaApp::default());
    h.run_ok();
    run_all_scenarios(&mut h);

    // Default enabled signals are x and y (both metres): the Scope shows
    // one unit group labeled [m].
    h.get_by_label("[m]");

    // Enable omega (rad/s, resolved via the static fallback map — it is a
    // recorder-only trace, not a model signal): a second group appears.
    h.get_by_label("omega").click();
    h.run_ok();
    h.get_by_label("[m]");
    h.get_by_label("[rad/s]");
}

#[test]
fn clicking_scenario_row_selects_scope_run() {
    let mut h = harness(AludaApp::default());
    h.run_ok();
    run_all_scenarios(&mut h);

    // No verdict FAILed, so the last finished run (tc4) is selected: the
    // Scope's run picker (an accesskit ComboBox; its selected text is the
    // node *value*) shows tc4.
    assert_eq!(
        h.state().state.selected_run.as_deref(),
        Some("tc4_low_turn_gain")
    );
    h.get_by_value("tc4_low_turn_gain");

    // Clicking tc3's row (its name label, not the Run button) selects its
    // run in the Scope: the picker now shows tc3.
    h.get_by_label("tc3_weak_motors").click();
    h.run_ok();
    assert_eq!(
        h.state().state.selected_run.as_deref(),
        Some("tc3_weak_motors")
    );
    h.get_by_value("tc3_weak_motors");
}

/// PDR 2b: the Sweeps section under the scenario grid runs a whole sweep
/// through the background runner, lists its cells in a results grid with
/// a converged-count label, and clicking a cell row retargets the Scope.
#[test]
fn sweep_runs_and_lists_cells() {
    let mut h = harness(AludaApp::default());
    h.run_ok();
    h.get_by_label("Scenarios").click();
    h.run_ok();

    // Sweep rows render in [[sweeps]] declaration order, so the first
    // "Run sweep" button belongs to kv_kw_grid (3 x 2 = 6 cells).
    let run_sweep = h
        .get_all_by_label("Run sweep")
        .next()
        .expect("a Run sweep button");
    run_sweep.click();

    // Cells run on the background thread; pump frames (bounded) until all
    // six land in the shared RunResult list.
    let cell_names: Vec<String> = (0..6).map(|i| format!("kv_kw_grid#{i}")).collect();
    let mut done = false;
    for _ in 0..1000 {
        h.run_ok();
        let state = &h.state().state;
        let landed = cell_names
            .iter()
            .filter(|n| state.result_for(n).is_some())
            .count();
        if landed == 6 && state.runner.in_flight() == 0 {
            done = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(done, "sweep did not finish within the pump budget");
    h.run_ok();

    // The results grid lists all six cells...
    for name in &cell_names {
        h.get_by_label(name.as_str());
    }
    // ...and the sweep carries its own converged-count label (cells are
    // excluded from the status line's `runs:` summary by design).
    let n_converged = {
        let state = &h.state().state;
        cell_names
            .iter()
            .filter(|n| state.result_for(n).is_some_and(|r| r.report.converged()))
            .count()
    };
    h.get_by_label_contains(&format!("{n_converged}/6 converged"));
    assert!(
        h.query_by_label_contains("runs:").is_none(),
        "sweep cells alone must not produce a runs: verdict summary"
    );

    // Clicking a cell row (its selectable name label) retargets the Scope
    // run picker (an accesskit ComboBox; selected text is the node value).
    h.get_by_label("kv_kw_grid#2").click();
    h.run_ok();
    assert_eq!(
        h.state().state.selected_run.as_deref(),
        Some("kv_kw_grid#2")
    );
    h.get_by_value("kv_kw_grid#2");
}

#[test]
fn scenarios_run_tc1() {
    let mut h = harness(AludaApp::default());
    h.run_ok();

    // The Scenarios pane is tabbed behind the ModelTree; bring it up.
    h.get_by_label("Scenarios").click();
    h.run_ok();

    // Rows render in `reference_scenarios()` order, so the first Run
    // button belongs to tc1_nominal ("Run All" has a different label and
    // is not matched by the exact-label query).
    let run_buttons = h.get_all_by_label("Run");
    let tc1_run = run_buttons.into_iter().next().expect("a Run button");
    tc1_run.click();

    // The run executes on a background thread; pump frames (bounded) until
    // its result lands in the app state.
    let mut done = false;
    for _ in 0..500 {
        h.run_ok();
        if h.state().state.result_for("tc1_nominal").is_some() {
            done = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(done, "tc1_nominal did not finish within the pump budget");

    // And the Scenarios pane now shows the run's metrics, straight from
    // the full-rate recorder digest.
    let digest_text = {
        let result = h.state().state.result_for("tc1_nominal").unwrap();
        format!("{:016x}", result.report.digest)
    };
    h.run_ok();
    h.get_by_label_contains(&digest_text);
}
