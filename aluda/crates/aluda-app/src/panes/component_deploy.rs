//! The Deploy pane's middle for a model written in equations: which
//! component goes to the node, whether the model holds, and the payload
//! built from it.
//!
//! The payload is written from the equations by `aluda_lower`, in the
//! page as on a computer, and only for a model that [`Standing`] says
//! holds as it is now. Any edit takes a built payload back.

use eframe::egui;

use super::fields::Tone;
use super::validate::headline;
use crate::check::Standing;
use crate::deploy;
use crate::state::AppState;

pub fn ui(state: &mut AppState, ui: &mut egui::Ui) {
    let Some(system) = state.system.clone() else {
        return;
    };
    ui.strong("Component");
    let names: Vec<&str> = system.sampled().map(|u| u.name.as_str()).collect();
    if names.is_empty() {
        ui.label(
            "No block of this model runs on a node. Give the one that should a sample time in \
             the Block pane.",
        );
        return;
    }
    if !(names.iter()).any(|n| state.deploy.component.as_deref() == Some(n)) {
        state.deploy.component = names.first().map(|n| (*n).to_owned());
        state.deploy.generated = None;
    }
    ui.horizontal_wrapped(|ui| {
        for name in &names {
            let chosen = state.deploy.component.as_deref() == Some(name);
            if ui.selectable_label(chosen, *name).clicked() && !chosen {
                state.deploy.component = Some((*name).to_owned());
                state.deploy.generated = None;
            }
        }
    });
    ui.separator();
    ui.strong("Validation");
    let standing = Standing::of(state);
    headline(ui, &standing);
    if matches!(standing, Standing::Unchecked | Standing::Outdated)
        && ui.button("Validate model").clicked()
    {
        let ctx = ui.ctx().clone();
        state.start_check(&ctx);
    }
    ui.separator();
    ui.strong("Payload");
    ui.add_enabled_ui(standing.may_deploy(), |ui| {
        let r = ui.button("Build payload");
        let r = r.on_disabled_hover_text("The model has to hold first");
        if r.clicked() {
            let revision = state.revision;
            state.deploy.build(&system, revision);
        }
    });
    if let Some(why) = &state.deploy.gen_error {
        Tone::Bad.say(ui, why);
    }
    if let Some(built) = &state.deploy.generated {
        ui.monospace(format!("image: {} bytes", built.image.len()));
        ui.monospace(format!("sha256: {}", deploy::hex(&built.sha256)));
        ui.weak("Each message holds these numbers, as little-endian f64:");
        for (key, numbers) in &built.channels {
            ui.monospace(format!("{key}: {}", numbers.join(", ")));
        }
    }
}
