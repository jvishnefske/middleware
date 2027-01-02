//! The Scenarios pane for a model written in equations: what each
//! scenario sets, how long it runs and what has to hold in it, its runs,
//! and the sweeps.

use aluda_edit::{ScenarioView, View};
use aluda_ir::system::{Case, System};
use eframe::egui;

use super::fields::{self, Tone, borrowed, plain};
use crate::state::{AppState, ModelRun};

pub fn ui(state: &mut AppState, ui: &mut egui::Ui) {
    let Some(view) = state.view.clone() else {
        Tone::Bad.say(ui, "The file is not readable as it is. See Issues.");
        return;
    };
    let system = state.system.clone();
    ui.horizontal(|ui| {
        ui.add_enabled_ui(system.is_some() && !view.scenarios.is_empty(), |ui| {
            if ui.button("Run All").clicked()
                && let Some(system) = &system
            {
                state.run_cases(system.cases.clone(), &ui.ctx().clone());
                state.reveal = Some(super::Pane::Scope);
            }
        });
        if ui.button("Add scenario").clicked() {
            state.edit("", |e| Ok(e.add_scenario()));
        }
        if state.runner.in_flight() > 0 {
            ui.spinner();
            ui.label(format!("running - {} pending", state.runner.in_flight()));
        }
    });
    if system.is_none() {
        ui.weak(if state.n_errors() > 0 {
            "The model has errors, so nothing runs yet. Issues has the list."
        } else {
            "No block has equations yet, so nothing runs."
        });
    }
    ui.separator();
    egui::ScrollArea::vertical()
        .id_salt("runs_scroll")
        .auto_shrink(false)
        .show(ui, |ui| {
            for s in &view.scenarios {
                scenario(state, ui, &view, s);
            }
            if let Some(system) = &system {
                sweeps(state, ui, system);
            }
        });
}

fn scenario(state: &mut AppState, ui: &mut egui::Ui, view: &View, s: &ScenarioView) {
    let case = state.system.as_ref().and_then(|m| m.case(&s.name)).cloned();
    ui.horizontal(|ui| {
        ui.add_enabled_ui(case.is_some(), |ui| {
            if ui.button("Run").clicked()
                && let Some(case) = case
            {
                state.run_cases(vec![case], &ui.ctx().clone());
                state.reveal = Some(super::Pane::Scope);
            }
        });
        let selected = state.selected_run.as_deref() == Some(s.name.as_str());
        if ui.selectable_label(selected, &s.name).clicked() {
            state.selected_run = Some(s.name.clone());
            state.reveal = Some(super::Pane::Scope);
        }
        verdict(state, ui, &s.name);
    });
    if let Some(r) = state.model_run(&s.name)
        && r.revision == state.revision
    {
        details(ui, r, true);
    }
    egui::CollapsingHeader::new("What it does")
        .id_salt(("scenario", &s.name))
        .show(ui, |ui| edit(state, ui, view, s));
    ui.add_space(4.0);
}

fn verdict(state: &AppState, ui: &mut egui::Ui, name: &str) {
    match state.model_run(name) {
        None => ui.weak("not run"),
        Some(r) if r.revision != state.revision => Tone::Look.say(ui, "changed since"),
        Some(r) if r.run.passed() => Tone::Good.say(ui, "pass"),
        Some(_) => Tone::Bad.say(ui, "fail"),
    };
}

/// What a run met and what it broke.
pub(super) fn details(ui: &mut egui::Ui, r: &ModelRun, all: bool) {
    let mut line = |tone: Option<Tone>, text: String| {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(16.0);
            match tone {
                Some(tone) => tone.say(ui, text),
                None => ui.weak(text),
            };
        });
    };
    for e in &r.run.expect {
        if !e.holds {
            line(Some(Tone::Bad), format!("missed: {}", e.text));
        } else if all {
            line(None, format!("met: {}", e.text));
        }
    }
    for b in &r.run.breaches {
        let text = format!("broken from {:.3} s: {} {}", b.first_s, b.unit, b.what);
        line(Some(Tone::Bad), text);
    }
    if let Some(why) = &r.run.stopped {
        line(Some(Tone::Bad), format!("stopped: {why}"));
    }
}

fn edit(state: &mut AppState, ui: &mut egui::Ui, view: &View, s: &ScenarioView) {
    let name = &s.name;
    ui.horizontal(|ui| {
        ui.label("Name");
        if let Some(new) = fields::word(ui, &format!("name of scenario {name}"), name, 120.0) {
            state.edit("", |e| e.rename_scenario(name, &new));
        }
        ui.label("Runs for");
        let label = format!("duration of {name}");
        if let Some(t) = fields::value(ui, &label, s.t_end_s, 50.0)
            && t > 0.0
        {
            state.edit("", |e| e.set_duration(name, t));
        }
        ui.label("s");
        if ui.small_button("Delete scenario").clicked() {
            state.edit("", |e| e.remove_scenario(name));
        }
    });
    let settable = settable(view);
    if !settable.is_empty() {
        ui.weak("Sets (0 when empty)");
        egui::Grid::new(("scenario_inputs", name)).show(ui, |ui| {
            for (path, unit) in &settable {
                let now = s.inputs.iter().find(|(p, _)| p == path).map(|(_, v)| *v);
                ui.label(path);
                let label = format!("{path} in {name}");
                if let Some(new) = fields::number(ui, &label, now, "0", 70.0) {
                    state.edit("", |e| e.set_input(name, path, new));
                }
                ui.weak(unit);
                ui.end_row();
            }
        });
    }
    overrides(state, ui, view, s);
    ui.weak("At the end, this has to hold (one to a line)");
    let field = format!("expectations of {name}");
    if let Some(lines) = fields::conditions(ui, &field, &s.expect) {
        state.edit(&field, |e| e.set_expect(name, &borrowed(&lines)));
    }
}

/// What a scenario decides: the outputs of blocks that compute nothing,
/// and inputs that nothing feeds. With the unit of each.
fn settable(view: &View) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for b in &view.blocks {
        let source = b.equations.is_empty() && !b.machine;
        let given = b.outputs.iter().filter(|_| source);
        let free = |p: &&aluda_edit::PortView| {
            let path = format!("{}.{}", b.name, p.name);
            view.source_of(&path).is_none()
        };
        for p in given.chain(b.inputs.iter().filter(free)) {
            out.push((format!("{}.{}", b.name, p.name), p.unit.clone()));
        }
    }
    out
}

fn overrides(state: &mut AppState, ui: &mut egui::Ui, view: &View, s: &ScenarioView) {
    let name = &s.name;
    for (path, value) in &s.overrides {
        ui.horizontal(|ui| {
            ui.label(format!("with {path} ="));
            let label = format!("{path} in {name}");
            if let Some(new) = fields::number(ui, &label, Some(*value), "", 70.0) {
                state.edit("", |e| e.set_override(name, path, new));
            }
            let r = ui
                .small_button("×")
                .on_hover_text("Use the model's own value");
            if r.accessible_name(format!("remove {path} from {name}"))
                .clicked()
            {
                state.edit("", |e| e.set_override(name, path, None));
            }
        });
    }
    let mut chosen = None;
    egui::ComboBox::from_id_salt(("override", name))
        .selected_text("Change a parameter")
        .show_ui(ui, |ui| {
            for b in &view.blocks {
                for p in &b.params {
                    let path = format!("{}.{}", b.name, p.name);
                    let taken = s.overrides.iter().any(|(o, _)| *o == path);
                    if !taken && ui.selectable_label(false, &path).clicked() {
                        chosen = Some((path, p.value));
                    }
                }
            }
        });
    if let Some((path, value)) = chosen {
        state.edit("", |e| e.set_override(name, &path, Some(value)));
    }
}

fn sweeps(state: &mut AppState, ui: &mut egui::Ui, system: &System) {
    let sweeps = state.model.as_ref().map(|m| m.sweeps.clone());
    let sweeps = sweeps.unwrap_or_default();
    if sweeps.is_empty() {
        return;
    }
    ui.separator();
    ui.strong("Sweeps");
    for sweep in &sweeps {
        let Some(base) = system.case(&sweep.scenario) else {
            continue;
        };
        let Ok(config) = aluda_sim::adapt::sweep(sweep, None) else {
            continue;
        };
        let cells = aluda_sim::system::sweep_cases(system, &sweep.name, base, &config);
        ui.horizontal(|ui| {
            ui.label(&sweep.name);
            ui.weak(format!("{} cells of {}", cells.len(), sweep.scenario));
            if ui.button("Run sweep").clicked() {
                let all: Vec<Case> = cells.iter().map(|(case, _)| case.clone()).collect();
                state.run_cases(all, &ui.ctx().clone());
            }
        });
        let now = state.revision;
        let done = |name: &str| state.model_run(name).filter(|r| r.revision == now);
        let finished: Vec<_> = (cells.iter())
            .filter_map(|(case, values)| Some((done(&case.name)?, values)))
            .collect();
        if finished.is_empty() {
            continue;
        }
        let passed = finished.iter().filter(|(r, _)| r.run.passed()).count();
        ui.label(format!("{passed} of {} cells pass", finished.len()));
        let mut select = None;
        egui::Grid::new(("sweep_cells", &sweep.name))
            .striped(true)
            .show(ui, |ui| {
                for (r, values) in &finished {
                    let name = &r.run.scenario;
                    let selected = state.selected_run.as_ref() == Some(name);
                    if ui.selectable_label(selected, name).clicked() {
                        select = Some(name.clone());
                    }
                    let values: Vec<String> = values
                        .iter()
                        .map(|(p, v)| format!("{p} = {}", plain(*v)))
                        .collect();
                    ui.monospace(values.join("  "));
                    if r.run.passed() {
                        Tone::Good.say(ui, "pass");
                    } else {
                        Tone::Bad.say(ui, "fail");
                    }
                    ui.end_row();
                }
            });
        if select.is_some() {
            state.selected_run = select;
        }
    }
}
