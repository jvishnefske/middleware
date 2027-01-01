//! Scenarios pane: the reference scenarios with Run buttons, verdicts and
//! metrics.
//!
//! Rows are the open model's scenarios, run with the model's own
//! parameters ([`AppState::robot_scenarios`]).
//! Each row has a Run button; Run All enqueues the lot. Completed runs
//! show an explicit verdict (PDR 2a) judged by [`crate::verdict`]: green
//! "pass", amber "expected fail (pass)" for the spec-mandated TC-3
//! failure demonstration, red "fail" otherwise — plus a "saturated all
//! run" note when the wheel commands never left the limit. Clicking a
//! scenario's name selects its run in the Scope pane (PDR 3b).
//!
//! Metric columns show `final_error_m`, `time_to_within_2cm_s`, `n_lim`
//! and the full-rate recorder digest (always computed from the
//! undecimated traces — the Scope pane's display decimation never feeds
//! back into these numbers).
//!
//! # Sweeps (PDR 2b)
//!
//! A **Sweeps** section sits underneath the scenario grid, in this same
//! pane so the tile layout stays exactly as the kittest tests pinned it.
//! It lists the parsed model's `[[sweeps]]` (name, mode, cell count or
//! runs+seed); each sweep's "Run sweep" button enqueues all cells —
//! materialized by [`aluda_sim::sweep::cell_scenarios`], named
//! `"<sweep>#<i>"` — through the existing background
//! [`SimRunner`](crate::sim::SimRunner) (native thread / wasm per-frame
//! pump), so cells land in the shared
//! [`RunResult`](crate::state::RunResult) list and are plottable in the
//! Scope like any run. Completed cells show in a per-sweep results grid
//! (axis values, `final_error_m`, converged yes/no) with a worst-case
//! summary row once all cells are done; clicking a cell row selects that
//! run in the Scope.
//!
//! Sweep cells carry a **converged** tick, not a verdict: verdict
//! expectations (`crate::verdict`) are statements about the reference
//! scenarios, and a sweep deliberately explores the envelope. For the
//! same reason cells are excluded from the status line's `runs:` pass/
//! fail summary ([`AppState::run_summary`]) — each sweep gets its own
//! honest "N/M converged" label here instead.

use eframe::egui;

use crate::state::AppState;
use crate::verdict::{Verdict, saturated_all_run, verdict};

/// Amber for the "expected fail (pass)" verdict: a pass, but notable.
const AMBER: egui::Color32 = egui::Color32::from_rgb(0xff, 0xbf, 0x47);

pub fn ui(state: &mut AppState, ui: &mut egui::Ui) {
    let scenarios = state.robot_scenarios();

    // Sweeps come from the live parsed model (unlike the fixed reference
    // scenario rows); cloned up front so rendering below can borrow
    // `state` mutably (Run buttons reach into `state.runner`).
    let sweeps = match &state.model {
        Some(m) if !scenarios.is_empty() => m.sweeps.clone(),
        _ => Vec::new(),
    };
    if scenarios.is_empty() {
        ui.label("This model has no scenarios that run here.");
        return;
    }

    ui.horizontal(|ui| {
        if ui.button("Run All").clicked() {
            state.runner.enqueue(scenarios.clone(), ui.ctx());
        }
        if state.runner.in_flight() > 0 {
            ui.spinner();
            ui.label(format!("running - {} pending", state.runner.in_flight()));
        }
    });
    ui.separator();

    // Row clicks select the run in the Scope; collected locally because
    // the rows borrow `state` while rendering.
    let mut select: Option<String> = None;

    egui::ScrollArea::both()
        .id_salt("scenarios_scroll")
        .show(ui, |ui| {
            egui::Grid::new("scenarios_grid")
                .striped(true)
                .num_columns(7)
                .show(ui, |ui| {
                    ui.strong("scenario");
                    ui.strong("run");
                    ui.strong("verdict");
                    ui.strong("final_error [m]");
                    ui.strong("t_2cm [s]");
                    ui.strong("n_lim");
                    ui.strong("digest");
                    ui.end_row();

                    for s in &scenarios {
                        scenario_row(state, ui, s, &mut select);
                    }
                });

            if !sweeps.is_empty() {
                sweeps_ui(state, ui, &scenarios, &sweeps, &mut select);
            }
        });

    if select.is_some() {
        state.selected_run = select;
    }
}

/// One reference-scenario grid row: name, Run button, and either the
/// completed run's verdict and metrics or dashes.
fn scenario_row(
    state: &mut AppState,
    ui: &mut egui::Ui,
    s: &aluda_sim::Scenario,
    select: &mut Option<String>,
) {
    let is_selected = state.selected_run.as_deref() == Some(s.name.as_str());
    if ui.selectable_label(is_selected, &s.name).clicked() {
        *select = Some(s.name.clone());
    }
    if ui.button("Run").clicked() {
        state.runner.enqueue(vec![s.clone()], ui.ctx());
    }
    if let Some(r) = state.result_for(&s.name) {
        let v = verdict(&r.report);
        let color = match v {
            Verdict::Pass => egui::Color32::LIGHT_GREEN,
            Verdict::ExpectedFail => AMBER,
            Verdict::Fail { .. } => egui::Color32::LIGHT_RED,
        };
        ui.horizontal(|ui| {
            ui.colored_label(color, v.label());
            if saturated_all_run(&r.report, s.t_end_s) {
                ui.weak("saturated all run");
            }
        });
        ui.monospace(format!("{:.6}", r.report.final_error_m));
        ui.monospace(match r.report.time_to_within_2cm_s {
            Some(t) => format!("{t:.4}"),
            None => "-".to_owned(),
        });
        ui.monospace(r.report.n_lim.to_string());
        ui.monospace(format!("{:016x}", r.report.digest));
    } else {
        for _ in 0..5 {
            ui.label("-");
        }
    }
    ui.end_row();
}

/// The Sweeps section: one header row + results grid per `[[sweeps]]`
/// entry (see the module docs).
fn sweeps_ui(
    state: &mut AppState,
    ui: &mut egui::Ui,
    scenarios: &[aluda_sim::Scenario],
    sweeps: &[aluda_model::Sweep],
    select: &mut Option<String>,
) {
    ui.separator();
    ui.strong("Sweeps");

    for sweep in sweeps {
        // Both lookups hold on any successfully parsed model (the parser
        // rejects unknown scenarios and malformed axis forms); skipping
        // quietly keeps the pane alive while the user edits the TOML.
        let Some(base) = scenarios.iter().find(|s| s.name == sweep.scenario) else {
            continue;
        };
        let Ok(config) = aluda_sim::adapt::sweep(sweep, None) else {
            continue;
        };
        let cells = aluda_sim::sweep::cell_scenarios(&sweep.name, base, &config);
        let axis_values = aluda_sim::sweep::cell_overrides(&config);
        let total = cells.len();

        ui.horizontal(|ui| {
            ui.label(&sweep.name);
            let mode = match sweep.mode {
                aluda_model::SweepMode::Grid => format!("grid · {total} cells"),
                aluda_model::SweepMode::MonteCarlo => {
                    let seed = sweep
                        .seed
                        .map_or_else(String::new, |s| format!(" · seed {s}"));
                    format!("monte_carlo · {total} runs{seed}")
                }
            };
            ui.weak(mode);
            if ui.button("Run sweep").clicked() {
                state.runner.enqueue(cells.clone(), ui.ctx());
            }
        });

        // Completed cells, in cell order (results may land out of a
        // sweep's order only across *re*-runs; lookups are by name).
        let done: Vec<usize> = (0..total)
            .filter(|i| state.result_for(&cells[*i].name).is_some())
            .collect();
        if done.is_empty() {
            continue;
        }
        let n_converged = done
            .iter()
            .filter(|i| {
                state
                    .result_for(&cells[**i].name)
                    .is_some_and(|r| r.report.converged())
            })
            .count();
        if done.len() == total {
            // The sweep's own honest counter — cells are deliberately NOT
            // part of the status line's pass/fail summary (module docs).
            ui.label(format!("{n_converged}/{total} converged"));
        } else {
            ui.label(format!("{}/{total} cells done", done.len()));
        }

        egui::Grid::new(("sweep_results", &sweep.name))
            .striped(true)
            .num_columns(4)
            .show(ui, |ui| {
                ui.strong("cell");
                ui.strong("params");
                ui.strong("final_error [m]");
                ui.strong("converged");
                ui.end_row();

                for &i in &done {
                    let name = &cells[i].name;
                    let Some(r) = state.result_for(name) else {
                        continue;
                    };
                    let is_selected = state.selected_run.as_deref() == Some(name.as_str());
                    if ui.selectable_label(is_selected, name).clicked() {
                        *select = Some(name.clone());
                    }
                    ui.monospace(params_label(&axis_values[i]));
                    ui.monospace(format!("{:.6}", r.report.final_error_m));
                    if r.report.converged() {
                        ui.colored_label(egui::Color32::LIGHT_GREEN, "yes");
                    } else {
                        ui.colored_label(egui::Color32::LIGHT_RED, "no");
                    }
                    ui.end_row();
                }

                // Worst-case summary row once the whole sweep is done.
                if done.len() == total
                    && let Some(worst) = done.iter().copied().max_by(|a, b| {
                        let ea = final_error_of(state, &cells[*a].name);
                        let eb = final_error_of(state, &cells[*b].name);
                        // Total order is fine here: final errors are
                        // real distances, never NaN.
                        ea.total_cmp(&eb)
                    })
                {
                    ui.strong(format!("worst: cell {worst}"));
                    ui.monospace(params_label(&axis_values[worst]));
                    ui.monospace(format!("{:.6}", final_error_of(state, &cells[worst].name)));
                    ui.label("");
                    ui.end_row();
                }
            });
    }
}

/// `final_error_m` of a completed run (0 when missing — only reachable
/// for rows that were just verified present).
fn final_error_of(state: &AppState, name: &str) -> f64 {
    state
        .result_for(name)
        .map_or(0.0, |r| r.report.final_error_m)
}

/// Compact `param=value` list for a cell's axis overrides.
fn params_label(axis_values: &[(String, f64)]) -> String {
    axis_values
        .iter()
        .map(|(p, v)| format!("{p}={v:.4}"))
        .collect::<Vec<_>>()
        .join(" ")
}
