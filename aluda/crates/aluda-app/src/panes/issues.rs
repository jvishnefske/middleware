//! Issues pane: a scoped status line plus all parse/lower diagnostics.
//!
//! The status line is honest about what it covers (PDR 2a): the old
//! blanket "no issues" read as "everything is fine" even while a scenario
//! was visibly failing, when it only ever reflected parse diagnostics. It
//! now says `model: ok` / `model: N error(s), M warning(s)` for the
//! parse+lower side, and — once any scenario run exists — a verdict
//! summary `runs: X pass · Y fail · Z expected-fail`, shown red whenever
//! any verdict is FAIL. Sweep cells are excluded from the summary and
//! from its gate (see [`crate::state::AppState::run_summary`]): they get
//! their own per-sweep "N/M converged" label in the Scenarios pane.
//!
//! Diagnostic columns: severity, stable code, span (byte range plus
//! computed `line:col` from the current source) and message. Clicking a
//! span link stores a jump target the Editor pane honors on its next
//! frame (see the Editor module docs for the scrolling limitation).

use eframe::egui;

use crate::state::{AppState, line_col};

/// The status line: model diagnostics summary + run verdict summary.
fn status_line(state: &AppState, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        let (n_err, n_warn) = (state.n_errors(), state.n_warnings());
        if n_err == 0 && n_warn == 0 {
            ui.label("model: ok");
        } else {
            let text = format!("model: {n_err} error(s), {n_warn} warning(s)");
            let color = if n_err > 0 {
                egui::Color32::LIGHT_RED
            } else {
                egui::Color32::YELLOW
            };
            ui.colored_label(color, text);
        }
        if state.has_scenario_runs() {
            ui.separator();
            let (pass, fail, expected_fail) = state.run_summary();
            let text = format!("runs: {pass} pass · {fail} fail · {expected_fail} expected-fail");
            if fail > 0 {
                ui.colored_label(egui::Color32::LIGHT_RED, text);
            } else {
                ui.label(text);
            }
        }
    });
}

pub fn ui(state: &mut AppState, ui: &mut egui::Ui) {
    status_line(state, ui);
    if state.diags.is_empty() {
        return;
    }
    ui.separator();

    let mut jump: Option<usize> = None;
    egui::ScrollArea::both()
        .id_salt("issues_scroll")
        .show(ui, |ui| {
            egui::Grid::new("issues_grid")
                .striped(true)
                .num_columns(4)
                .show(ui, |ui| {
                    ui.strong("severity");
                    ui.strong("code");
                    ui.strong("span");
                    ui.strong("message");
                    ui.end_row();

                    for diag in &state.diags {
                        match diag.severity {
                            aluda_model::Severity::Error => {
                                ui.colored_label(egui::Color32::LIGHT_RED, "error");
                            }
                            aluda_model::Severity::Warning => {
                                ui.colored_label(egui::Color32::YELLOW, "warning");
                            }
                        }
                        ui.monospace(&diag.code);
                        match &diag.span {
                            Some(span) => {
                                let (line, col) = line_col(&state.source, span.start);
                                let text = format!("{}..{} ({line}:{col})", span.start, span.end);
                                if ui.link(text).clicked() {
                                    jump = Some(span.start);
                                }
                            }
                            None => {
                                ui.label("-");
                            }
                        }
                        ui.label(&diag.msg);
                        ui.end_row();
                    }
                });
        });

    if jump.is_some() {
        state.jump_to = jump;
    }
}
