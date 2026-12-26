//! Project Hub screen: the visual-first product entry point.
//!
//! Multidisciplinary engineers start here to create a blank model, open an
//! existing project, resume a recent project, or launch an embedded example.
//! No raw TOML or code text is ever rendered on the Hub.

use eframe::egui;

use crate::examples::{DiagramGraph, EXAMPLES, ExampleModel, draw_diagram_thumbnail};
use crate::store::RecentProject;

/// Cached diagram thumbnails for the Project Hub's Examples gallery.
pub struct HubState {
    example_graphs: Vec<DiagramGraph>,
}

impl HubState {
    /// Precompute the block-diagram thumbnail graphs for [`EXAMPLES`].
    pub fn new() -> Self {
        let example_graphs = EXAMPLES
            .iter()
            .map(|ex| DiagramGraph::from_source(ex.source))
            .collect();
        Self { example_graphs }
    }
}

impl Default for HubState {
    fn default() -> Self {
        Self::new()
    }
}

/// User intent emitted by the Project Hub UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubAction {
    /// Open the "Create New Model" dialog.
    NewModel,
    /// Trigger the platform Open Project file picker.
    OpenProject,
    /// Reopen a persisted recent project.
    OpenRecent(RecentProject),
    /// Load the indexed example, switch to Workspace, and run its scenarios.
    LoadAndRunExample(usize),
}

/// Render the Project Hub inside the central area, returning any triggered
/// [`HubAction`].
pub fn show(ui: &mut egui::Ui, hub: &HubState, recents: &[RecentProject]) -> Option<HubAction> {
    let mut action: Option<HubAction> = None;

    egui::ScrollArea::vertical()
        .id_salt("hub_scroll")
        .show(ui, |ui| {
            let max_width = ui.available_width().min(980.0);
            let side_pad = ((ui.available_width() - max_width) * 0.5).max(16.0);
            ui.add_space(20.0);
            ui.horizontal(|ui| {
                ui.add_space(side_pad);
                ui.vertical(|ui| {
                    ui.set_max_width(max_width);
                    header(ui);
                    ui.add_space(16.0);
                    if let Some(a) = primary_actions(ui) {
                        action = Some(a);
                    }
                    ui.add_space(20.0);
                    if let Some(a) = recents_section(ui, recents) {
                        action = Some(a);
                    }
                    ui.add_space(20.0);
                    if let Some(a) = examples_section(ui, hub) {
                        action = Some(a);
                    }
                });
            });
            ui.add_space(20.0);
        });

    action
}

fn header(ui: &mut egui::Ui) {
    ui.heading("Aluda Project Hub");
    ui.add_space(4.0);
    ui.weak(
        "Build, simulate, and verify control systems, state machines, and physical plants visually.",
    );
}

fn primary_actions(ui: &mut egui::Ui) -> Option<HubAction> {
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(12.0, 12.0);
        if action_card(
            ui,
            "New Model",
            "Start a blank model tailored to your engineering domain.",
        ) {
            action = Some(HubAction::NewModel);
        }
        if action_card(
            ui,
            "Open Project...",
            "Open an existing .aluda, .toml, or .json model from disk.",
        ) {
            action = Some(HubAction::OpenProject);
        }
    });
    action
}

fn action_card(ui: &mut egui::Ui, button_label: &str, subtitle: &str) -> bool {
    let mut clicked = false;
    egui::Frame::group(ui.style())
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_width(260.0);
            ui.set_max_width(340.0);
            if ui
                .button(egui::RichText::new(button_label).strong())
                .clicked()
            {
                clicked = true;
            }
            ui.add_space(4.0);
            ui.weak(subtitle);
        });
    clicked
}

fn recents_section(ui: &mut egui::Ui, recents: &[RecentProject]) -> Option<HubAction> {
    let mut action = None;
    ui.strong("Recent Projects");
    ui.add_space(6.0);

    if recents.is_empty() {
        ui.weak("No recent projects yet. Create a new model or load an example below.");
        return None;
    }

    egui::Frame::group(ui.style())
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            for (idx, entry) in recents.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    if ui.button(&entry.name).clicked() {
                        action = Some(HubAction::OpenRecent(entry.clone()));
                    }
                    if let Some(domain) = &entry.domain {
                        ui.weak(domain);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.weak(&entry.last_modified);
                    });
                });
            }
        });
    action
}

fn examples_section(ui: &mut egui::Ui, hub: &HubState) -> Option<HubAction> {
    let mut action = None;
    ui.strong("Examples");
    ui.add_space(6.0);

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(14.0, 14.0);
        for (idx, ex) in EXAMPLES.iter().enumerate() {
            let graph = hub.example_graphs.get(idx);
            if example_card(ui, ex, graph) {
                action = Some(HubAction::LoadAndRunExample(idx));
            }
        }
    });
    action
}

fn example_card(ui: &mut egui::Ui, ex: &ExampleModel, graph: Option<&DiagramGraph>) -> bool {
    let mut load_and_run = false;
    egui::Frame::group(ui.style())
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(340.0);
            ui.horizontal(|ui| {
                ui.strong(ex.title);
            });
            ui.weak(ex.domain.label());
            ui.add_space(6.0);

            if let Some(g) = graph {
                draw_diagram_thumbnail(ui, g, egui::vec2(312.0, 108.0));
            }
            ui.add_space(8.0);
            ui.label(ex.description);
            ui.add_space(8.0);

            ui.horizontal(|ui| {
                if ui.button("Load & Run").clicked() {
                    load_and_run = true;
                }
            });
        });
    load_and_run
}
