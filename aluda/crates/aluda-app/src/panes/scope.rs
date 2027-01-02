//! Scope pane: traces of the selected run, grouped by unit, min-max
//! decimated for display.
//!
//! Signal checkboxes pick which traces to plot (`x` and `y` by default).
//! The PDR review (3a) found that plotting `x [m]`, `theta [rad]` and
//! `w [rad/s]` on one unlabeled "value" axis made the traces unreadable,
//! so enabled signals are grouped by unit: one plot per unit, stacked
//! vertically, y-axis labeled with the unit. The x-axes are linked (same
//! `t` range, shared cursor) through an `egui_plot` link group so panning
//! or zooming one plot pans them all. Units are resolved from the lowered
//! IR's [`aluda_ir::SignalInfo`] (name match); recorder-only traces that
//! never appear as model signals fall back to a static map (`v` → `m/s`,
//! `omega` → `rad/s`), and unknowns land in an "other" group.
//!
//! DISPLAY decimation only (SIM-09): each trace is min-max bucketed down
//! to about 2x the plot's pixel width before being handed to `egui_plot`,
//! so the 15,001-sample full-rate traces are never fed raw every frame.
//! Metrics and digests are always computed upstream from the full-rate
//! recorder data; nothing decimated ever flows back.
//!
//! # The live series (M9)
//!
//! When a node is being watched through the endpoint ([`crate::live`]) each
//! unit group gains a **second** line per signal, `<name> (live)`, drawn
//! from the live [`aluda_sim::Recorder`] through the same grouping and the
//! same decimation. It is a second line and not a second plot because the
//! whole question is whether the two agree, and two plots make a reader
//! answer it by eye across an axis break.
//!
//! Above the plots the pane says what the live trace is worth against the
//! simulated one ([`crate::live::Comparison`]) and what the round trip to
//! the node measured. Both are deliberately *not* rung claims: the
//! §7.5 trajectory rows are judged, the timing rows are reported, and the
//! headline says so in words ([`crate::live::LIVE_WATCH`],
//! [`crate::remote::CLAIMED_SCOPE`]).

use eframe::egui;
use egui_plot::{Legend, Line, Plot, PlotPoints};

use super::fields::Tone;
use crate::decimate::min_max_decimate;
use crate::live::{Comparison, LiveStatus};
use crate::state::AppState;
use crate::{live, remote};

/// The live line's suffix. One name per series, so the plot legend and
/// the accesskit tree both say which is which.
#[must_use]
pub fn live_label(name: &str) -> String {
    format!("{name} (live)")
}

/// Static units for recorder-only traces that have no model signal (the
/// controller's internal commanded values, recorded held).
fn fallback_unit(name: &str) -> Option<&'static str> {
    match name {
        "v" => Some("m/s"),
        "omega" => Some("rad/s"),
        _ => None,
    }
}

/// Unit group for a trace name: the lowered IR's signal unit when the name
/// matches a model signal, else the static fallback, else `"other"`.
fn unit_for(state: &AppState, name: &str) -> String {
    if let Some(ir) = &state.ir
        && let Some(sig) = ir.signals.iter().find(|s| s.name == name)
        && let Some(unit) = &sig.unit
    {
        return unit.clone();
    }
    // A model in equations records `component.output`.
    if let Some(system) = &state.system
        && let Some((component, port)) = name.split_once('.')
        && let Some(unit) = system.unit(component)
        && let Some(port) = unit.outputs.iter().find(|p| p.name == port)
    {
        return port.unit.clone().unwrap_or_else(|| "1".to_owned());
    }
    fallback_unit(name).unwrap_or("other").to_owned()
}

/// The live header: what is being watched, what the round trip measured,
/// and what the trace is worth against the simulation.
///
/// Renders **nothing at all** until a session has been opened, so a page
/// that never watches a node looks exactly as it did in M8.
fn live_section(state: &mut AppState, ui: &mut egui::Ui) {
    if matches!(state.live.status, LiveStatus::Idle) && state.live.samples == 0 {
        return;
    }
    let comparison = state.live_comparison();
    let mut probe = false;
    let mut stop = false;

    ui.strong("Live telemetry");
    if let Some(target) = &state.live.target {
        ui.monospace(format!("transport: {}", target.describe()));
    }
    status_line(ui, &state.live.status);
    if let Some(session) = &state.live.session {
        session_lines(ui, session);
    }
    // `unstamped` is listed beside `malformed` rather than folded into
    // it: one is the node's publication being wrong and the other is this
    // page's own clock reading being absent, and an operator shown a
    // single number would go and look at the node.
    ui.monospace(format!(
        "samples: {} · malformed: {} · unstamped: {} · ignored: {}",
        state.live.samples, state.live.malformed, state.live.unstamped, state.live.ignored
    ));
    if state.live.full() {
        Tone::Look.say(
            ui,
            format!(
                "live buffer full at {} samples per trace: recording stopped",
                live::MAX_LIVE_SAMPLES
            ),
        );
    }
    let l = state.live.latency;
    if l.n > 0 {
        ui.monospace(format!(
            "round trip: n = {} · min {:.3} · mean {:.3} · p95 {:.3} · max {:.3} ms",
            l.n, l.min_ms, l.mean_ms, l.p95_ms, l.max_ms
        ));
    } else {
        ui.weak("round trip: not measured yet");
    }
    ui.weak(remote::CLOCK_NOTE);
    ui.weak(remote::measured_note());
    ui.weak(remote::CLAIMED_SCOPE);

    // The verdict. A pass is the only thing painted green; everything
    // else — no baseline, a partial trace, a disagreement — is amber or
    // red, because none of them is agreement.
    let headline = comparison.headline();
    if comparison.is_pass() {
        Tone::Good.say(ui, headline);
    } else if matches!(comparison, Comparison::Judged { .. }) {
        Tone::Bad.say(ui, headline);
    } else {
        Tone::Look.say(ui, headline);
    }
    if let Some(verdict) = comparison.verdict() {
        verdict_grid(ui, verdict);
    }
    ui.horizontal(|ui| {
        if state.live.is_active() {
            if ui.button("Probe").clicked() {
                probe = true;
            }
            if ui.button("Stop watching").clicked() {
                stop = true;
            }
        }
    });
    ui.separator();

    if probe {
        state.live.probe();
    }
    if stop {
        state.live.close();
    }
}

/// The session status as one line (or none, when idle).
fn status_line(ui: &mut egui::Ui, status: &LiveStatus) {
    match status {
        LiveStatus::Idle => {}
        LiveStatus::Opening => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("opening the endpoint session");
            });
        }
        LiveStatus::Streaming => {
            Tone::Good.say(ui, "watching");
        }
        LiveStatus::Closed(None) => {
            ui.weak("session closed");
        }
        LiveStatus::Closed(Some(reason)) => {
            // Verbatim, then what to do about it: an expired sign-in and a
            // dropped link need opposite actions, and nothing reconnects
            // on its own (`crate::live::LiveState::poll`).
            let refusal = remote::classify_refusal(reason);
            Tone::Look.say(ui, format!("session ended: {}", refusal.text()));
            ui.weak(refusal.advice());
        }
    }
}

/// Node, operator and deploy-refusal lines for an open session.
fn session_lines(ui: &mut egui::Ui, session: &live::Session) {
    ui.monospace(format!(
        "node {} · ABI {} · {} keys allowed · {} telemetry expressions",
        session.node,
        session.abi,
        session.keys.len(),
        session.telemetry.len()
    ));
    // Who the endpoint says this page is, with who said so attached
    // (`live::Session::operator_line`) — on its own line because it is
    // worth something different from the node id above it: the node
    // answered for that, and nothing but the endpoint answered for
    // this.
    ui.monospace(session.operator_line());
    if let Some(text) = remote::deploy_refusal(&session.keys) {
        Tone::Look.say(ui, text);
    }
}

/// The per-metric live-vs-simulated grid.
fn verdict_grid(ui: &mut egui::Ui, verdict: &live::Verdict) {
    egui::Grid::new("live_verdict")
        .striped(true)
        .num_columns(5)
        .show(ui, |ui| {
            for label in ["metric", "simulated", "live", "delta", "tolerance"] {
                ui.monospace(label);
            }
            ui.end_row();
            for r in &verdict.rows {
                ui.monospace(r.name);
                ui.monospace(number(r.golden));
                ui.monospace(number(r.measured));
                ui.monospace(number(r.delta));
                match r.tolerance {
                    Some(tol) => {
                        let mark = if r.pass { "pass" } else { "FAIL" };
                        ui.monospace(format!("{tol:.6} {mark}"));
                    }
                    // Said in words: an empty cell would read as
                    // "judged and passing" rather than "not judged".
                    None => {
                        ui.monospace("reported, not judged");
                    }
                }
                ui.end_row();
            }
        });
}

/// An optional metric as the grid shows it; an absent value is said in
/// words rather than left blank.
fn number(value: Option<f64>) -> String {
    match value {
        Some(v) => format!("{v:.6}"),
        None => "absent".to_owned(),
    }
}

/// One checkbox per recorded signal; toggling edits `enabled_signals`.
fn signal_checkboxes(state: &mut AppState, ui: &mut egui::Ui, names: &[String]) {
    ui.horizontal_wrapped(|ui| {
        for name in names {
            let mut on = state.enabled_signals.iter().any(|s| s == name);
            if ui.checkbox(&mut on, name).changed() {
                if on {
                    state.enabled_signals.push(name.clone());
                } else {
                    state.enabled_signals.retain(|s| s != name);
                }
            }
        }
    });
}

/// Group enabled signals by unit, preserving recorder trace order both
/// for the groups (first-seen unit order) and within each group. Empty
/// groups never arise: a group exists only because a trace landed in it.
fn group_by_unit(state: &AppState, names: &[String]) -> Vec<(String, Vec<String>)> {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for name in names {
        if !state.enabled_signals.iter().any(|s| s == name) {
            continue;
        }
        let unit = unit_for(state, name);
        if let Some((_, members)) = groups.iter_mut().find(|(u, _)| *u == unit) {
            members.push(name.clone());
        } else {
            groups.push((unit, vec![name.clone()]));
        }
    }
    groups
}

/// Plot lines for one unit group: the simulated series and, beside it,
/// the live series, through the same decimation.
fn group_lines(
    run: &aluda_sim::Recorder,
    live: &aluda_sim::Recorder,
    members: &[String],
    max_points: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for name in members {
        if let Some(trace) = run.trace(name) {
            let points = min_max_decimate(trace, max_points);
            lines.push(Line::new(name.clone(), PlotPoints::from(points)));
        }
        // A live trace is as long as the session has run and gets no
        // special treatment at the plot boundary.
        if let Some(trace) = live.trace(name) {
            let points = min_max_decimate(trace, max_points);
            lines.push(Line::new(live_label(name), PlotPoints::from(points)));
        }
    }
    lines
}

pub fn ui(state: &mut AppState, ui: &mut egui::Ui) {
    // The live section first, and outside the no-runs early return: a
    // node can be watched before any scenario has been simulated, and
    // that case has to say what it is rather than show nothing.
    live_section(state, ui);
    let runs = state.run_names();
    let Some(first) = runs.first() else {
        ui.label("no runs yet - run a scenario");
        return;
    };

    // Run picker. Falls back to the first completed run.
    let mut selected = state
        .selected_run
        .clone()
        .filter(|name| runs.contains(name))
        .unwrap_or_else(|| first.clone());
    egui::ComboBox::from_id_salt("scope_run_picker")
        .selected_text(selected.clone())
        .show_ui(ui, |ui| {
            for name in &runs {
                ui.selectable_value(&mut selected, name.clone(), name);
            }
        });
    state.selected_run = Some(selected.clone());

    // Signal checkboxes. Names are collected first because toggling needs
    // `&mut state` while the run result borrows `&state`.
    let names: Vec<String> = match state.traces_of(&selected) {
        Some(r) => r.names().iter().map(|s| (*s).to_owned()).collect(),
        None => return,
    };
    signal_checkboxes(state, ui, &names);

    let groups = group_by_unit(state, &names);
    if groups.is_empty() {
        ui.label("no signals enabled");
        return;
    }

    // Display decimation budget: ~2 samples per plot pixel.
    let max_points = (ui.available_width().max(64.0) as usize) * 2;

    let Some(run) = state.traces_of(&selected) else {
        return;
    };

    // One plot per unit group, stacked vertically; x-axes linked (bounds
    // and cursor) so all groups always show the same t range.
    let n_groups = groups.len();
    let heading_h = ui.text_style_height(&egui::TextStyle::Body) + ui.spacing().item_spacing.y;
    let plot_h = (ui.available_height() / n_groups as f32 - heading_h).max(64.0);
    let x_link = egui::Id::unique("scope_x_link");

    for (unit, members) in &groups {
        ui.strong(format!("[{unit}]"));
        let lines = group_lines(run, &state.live.recorder, members, max_points);
        Plot::new(("scope_plot", unit))
            .legend(Legend::default())
            .height(plot_h)
            .x_axis_label("t [s]")
            .y_axis_label(unit)
            .link_axis(x_link, [true, false])
            .link_cursor(x_link, [true, false])
            .show(ui, |plot_ui| {
                for line in lines {
                    plot_ui.line(line);
                }
            });
    }
}
