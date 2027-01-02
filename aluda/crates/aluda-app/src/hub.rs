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
            let max_width = (ui.available_width() - 32.0).min(1060.0);
            let side_pad = (ui.available_width() - max_width) * 0.5;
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

const GAP: f32 = 14.0;
const ACTION_CARD: egui::Vec2 = egui::vec2(340.0, 88.0);
const EXAMPLE_CARD: egui::Vec2 = egui::vec2(340.0, 262.0);

/// A framed card of `size`, narrower in a narrow window, its contents from top to bottom.
fn card(ui: &mut egui::Ui, size: egui::Vec2, contents: impl FnOnce(&mut egui::Ui)) {
    let margin = 14.0;
    let size = egui::vec2(size.x.min(ui.available_width()), size.y);
    ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
        egui::Frame::group(ui.style())
            .inner_margin(margin)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 4.0);
                // The stroke of the group is one point on each side.
                let inner = size - egui::Vec2::splat(2.0 * (margin + 1.0));
                ui.set_min_size(inner);
                ui.set_max_width(inner.x);
                contents(ui);
            });
    });
}

/// How many cards of `width` fit beside each other.
fn per_row(ui: &egui::Ui, width: f32) -> usize {
    let (mut cards, mut next) = (1, width + GAP + width);
    while next <= ui.available_width() {
        cards += 1;
        next += GAP + width;
    }
    cards
}

fn primary_actions(ui: &mut egui::Ui) -> Option<HubAction> {
    const CARDS: [(&str, &str, HubAction); 2] = [
        (
            "New Model",
            "Start with an empty model and draw it block by block.",
            HubAction::NewModel,
        ),
        (
            "Open Project...",
            "Open an existing .aluda, .toml, or .json model from disk.",
            HubAction::OpenProject,
        ),
    ];
    let mut action = None;
    for row in CARDS.chunks(per_row(ui, ACTION_CARD.x)) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for (label, subtitle, chosen) in row {
                card(ui, ACTION_CARD, |ui| {
                    if ui.button(egui::RichText::new(*label).strong()).clicked() {
                        action = Some(chosen.clone());
                    }
                    ui.weak(*subtitle);
                });
            }
        });
        ui.add_space(GAP);
    }
    action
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

    let columns = per_row(ui, EXAMPLE_CARD.x);
    for (row, examples) in EXAMPLES.chunks(columns).enumerate() {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for (column, example) in examples.iter().enumerate() {
                let index = row * columns + column;
                card(ui, EXAMPLE_CARD, |ui| {
                    if example_card(ui, example, hub.example_graphs.get(index)) {
                        action = Some(HubAction::LoadAndRunExample(index));
                    }
                });
            }
        });
        ui.add_space(GAP);
    }
    action
}

fn example_card(ui: &mut egui::Ui, ex: &ExampleModel, graph: Option<&DiagramGraph>) -> bool {
    ui.strong(ex.title);
    ui.weak(ex.domain.label());
    if let Some(g) = graph {
        draw_diagram_thumbnail(ui, g, egui::vec2(ui.available_width(), 108.0));
    }
    ui.label(ex.description);
    ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
        ui.button("Load & Run").clicked()
    })
    .inner
}
