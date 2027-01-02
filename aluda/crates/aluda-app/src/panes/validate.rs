//! Validate pane: whether the model holds, and what breaks it if not.
//!
//! One button does all of it ([`AppState::start_check`]): every scenario
//! runs against its checks, every payload is compared with its simulation
//! bit for bit, and every promise is proved, broken by example, or left
//! open with the reason. The Deploy pane goes by the same answer.

use aluda_verify::{Example, Finding, Verdict};
use eframe::egui;

use super::fields::{Tone, plain};
use crate::check::Standing;
use crate::state::AppState;

pub fn ui(state: &mut AppState, ui: &mut egui::Ui) {
    let standing = Standing::of(state);
    if standing == Standing::NoBehavior {
        ui.label(if state.n_errors() > 0 {
            "The model has errors. Issues has the list; fix them first."
        } else {
            "No block of this model has equations, so there is nothing to validate."
        });
        return;
    }
    ui.horizontal(|ui| {
        let busy = matches!(standing, Standing::Checking(_));
        ui.add_enabled_ui(!busy, |ui| {
            if ui.button("Validate model").clicked() {
                let ctx = ui.ctx().clone();
                state.start_check(&ctx);
            }
        });
        if busy {
            ui.spinner();
        }
    });
    headline(ui, &standing);
    if state.check.revision == 0 {
        ui.weak(
            "Runs every scenario, compares what would be deployed with the simulation, and \
             proves the promises of every block.",
        );
        return;
    }
    let mut jump = None;
    egui::ScrollArea::vertical()
        .id_salt("validate_scroll")
        .auto_shrink(false)
        .show(ui, |ui| {
            runs(state, ui);
            proofs(state, ui, &mut jump);
        });
    if let Some(f) = jump {
        state.block = Some(f.component.clone());
        state.reveal = Some(super::Pane::Block);
        state.jump_to = f.span.map(|s| s.start);
    }
}

/// How the model stands, in a line or a few.
pub fn headline(ui: &mut egui::Ui, standing: &Standing) {
    match standing {
        Standing::NoBehavior | Standing::Unchecked => {
            ui.label("Not validated yet.");
        }
        Standing::Outdated => {
            Tone::Look.say(ui, "The model was changed since it was validated.");
        }
        Standing::Checking(n) => {
            ui.label(format!("Working, {n} to go."));
        }
        Standing::Fails(why) => {
            Tone::Bad.say(ui, "The model does not hold.");
            for line in why {
                ui.label(format!("• {line}"));
            }
        }
        Standing::Holds { open: 0 } => {
            Tone::Good.say(ui, "The model holds: ready to deploy.");
        }
        Standing::Holds { open } => {
            Tone::Good.say(ui, "Nothing breaks the model: it can be deployed.");
            let promises = if *open == 1 {
                "promise is"
            } else {
                "promises are"
            };
            Tone::Look.say(
                ui,
                format!("{open} {promises} not settled. Validate marks them open."),
            );
        }
    }
}

fn runs(state: &AppState, ui: &mut egui::Ui) {
    ui.add_space(6.0);
    ui.strong("Scenarios");
    if state.check.cases == 0 {
        ui.weak("The model has no scenarios. Add one in Scenarios to see it run.");
    }
    for r in &state.check.runs {
        let (tone, word) = if r.run.passed() {
            (Tone::Good, "pass")
        } else {
            (Tone::Bad, "fail")
        };
        ui.horizontal(|ui| {
            tone.say(ui, word);
            ui.label(&r.run.scenario);
        });
        super::runs::details(ui, r, false);
        for (name, same) in &r.payloads {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(16.0);
                match same {
                    Ok(samples) => ui.weak(format!(
                        "{name}: what runs on a node gave the same bits at all {samples} samples"
                    )),
                    Err(why) => Tone::Bad.say(ui, format!("{name}: {why}")),
                };
            });
        }
    }
}

fn proofs(state: &AppState, ui: &mut egui::Ui, jump: &mut Option<Finding>) {
    ui.add_space(6.0);
    ui.strong("Promises");
    match &state.check.solver {
        Some(name) => ui.weak(format!("proved with interval bounds and {name}")),
        None if cfg!(target_arch = "wasm32") => ui.weak(
            "A page has no SMT solver, so this uses interval bounds only. `aluda verify` on a \
             computer with Z3 or cvc5 can settle more.",
        ),
        None => ui.weak(
            "No SMT solver found, so this uses interval bounds only. Install Z3 or cvc5 to settle \
             more.",
        ),
    };
    let mut last = "";
    for f in state.check.findings() {
        if f.component != last {
            ui.add_space(4.0);
            ui.label(egui::RichText::new(&f.component).underline());
            last = &f.component;
        }
        finding(ui, f, jump);
    }
}

fn finding(ui: &mut egui::Ui, f: &Finding, jump: &mut Option<Finding>) {
    let (tone, word, detail) = match &f.verdict {
        Verdict::Proved { by } => (Tone::Good, "proved", format!("by {by}")),
        Verdict::ProvedExact { by } => (
            Tone::Good,
            "proved",
            format!("by {by}, in exact arithmetic: rounding is not covered"),
        ),
        Verdict::Checked(how) => (Tone::Good, "watched", how.clone()),
        Verdict::Fails(e) => (Tone::Bad, "broken", format!("breaks with {}", example(e))),
        Verdict::MayFail(e) => (
            Tone::Look,
            "open",
            format!(
                "could break from {}, but no run to there was found: a condition on the states \
                 may rule it out",
                example(e)
            ),
        ),
        Verdict::Unknown(why) => (Tone::Look, "open", why.clone()),
    };
    if f.verdict.is_settled() {
        ui.horizontal_wrapped(|ui| {
            tone.say(ui, word);
            ui.label(&f.what).on_hover_text(detail);
        });
        return;
    }
    ui.horizontal_wrapped(|ui| {
        tone.say(ui, word);
        if ui.link(&f.what).on_hover_text("Open the block").clicked() {
            *jump = Some(f.clone());
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.add_space(16.0);
        ui.label(detail);
    });
}

/// The values that break something, in words.
fn example(e: &Example) -> String {
    let values: Vec<String> = e
        .values
        .iter()
        .map(|(name, v)| format!("{name} = {}", plain(*v)))
        .collect();
    let values = if values.is_empty() {
        "any input".to_owned()
    } else {
        values.join(", ")
    };
    match e.after_steps {
        0 => values,
        1 => format!("{values}, after 1 step"),
        n => format!("{values}, after {n} steps"),
    }
}
