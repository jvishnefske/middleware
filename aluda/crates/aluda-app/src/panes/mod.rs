//! The editor's panes and their `egui_tiles` layout.
//!
//! Visual-first default layout: left ModelTree (tabbed with Block,
//! Scenarios, Validate and Deploy, the way from a model to a node), right
//! the Diagram over the Scope, bottom Issues. The raw TOML [`Pane::Editor`] is
//! hidden by default and only added as an extra tab beside Scope when the user
//! toggles View > "Advanced: Code Preview".
//!
//! New panes join an existing tab tile rather than taking a share of the
//! layout: keeping `Scope` inside a single-child `Tabs` tile lets the Editor
//! tab appear and disappear without reflowing any other pane.

pub mod block;
mod component_deploy;
pub mod deploy;
pub mod diagram;
pub mod editor;
mod fields;
pub mod issues;
pub mod model_tree;
mod runs;
pub mod scenarios;
pub mod scope;
pub mod validate;

use eframe::egui;

use crate::state::AppState;

/// The panes of the editor shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    /// Lowered IR block/signal/parameter tree.
    ModelTree,
    /// The model as blocks and wires.
    Diagram,
    /// Everything about the chosen block, to edit.
    Block,
    /// Whether the model holds.
    Validate,
    /// Advanced raw TOML code preview (hidden by default).
    Editor,
    /// Time-series signal plots and live-telemetry comparison.
    Scope,
    /// Scenario runs, verdicts, and parameter sweeps.
    Scenarios,
    /// In-page payload patching and device deployment.
    Deploy,
    /// Scoped status line and parse/lower diagnostics.
    Issues,
}

impl Pane {
    fn title(self) -> &'static str {
        match self {
            Pane::ModelTree => "Model",
            Pane::Diagram => "Diagram",
            Pane::Block => "Block",
            Pane::Validate => "Validate",
            Pane::Editor => "Editor",
            Pane::Scope => "Scope",
            Pane::Scenarios => "Scenarios",
            Pane::Deploy => "Deploy",
            Pane::Issues => "Issues",
        }
    }
}

/// `egui_tiles` behavior dispatching each pane to its module.
pub struct PaneBehavior<'a> {
    /// Mutable application state shared by all panes.
    pub state: &'a mut AppState,
}

impl egui_tiles::Behavior<Pane> for PaneBehavior<'_> {
    fn tab_title_for_pane(&mut self, pane: &Pane) -> egui::WidgetText {
        pane.title().into()
    }

    fn simplification_options(&self) -> egui_tiles::SimplificationOptions {
        egui_tiles::SimplificationOptions {
            // Keep the right-hand Scope tab container intact when it holds
            // only Scope, so toggling Advanced: Code Preview adds/removes the
            // Editor tab without reflowing any surrounding tiles.
            prune_single_child_tabs: false,
            ..Default::default()
        }
    }

    fn pane_ui(
        &mut self,
        ui: &mut egui::Ui,
        _tile_id: egui_tiles::TileId,
        pane: &mut Pane,
    ) -> egui_tiles::UiResponse {
        egui::Frame::NONE
            .inner_margin(6.0)
            .show(ui, |ui| match pane {
                Pane::ModelTree => model_tree::ui(self.state, ui),
                Pane::Diagram => diagram::ui(self.state, ui),
                Pane::Block => block::ui(self.state, ui),
                Pane::Validate => validate::ui(self.state, ui),
                Pane::Editor => editor::ui(self.state, ui),
                Pane::Scope => scope::ui(self.state, ui),
                Pane::Scenarios => scenarios::ui(self.state, ui),
                Pane::Deploy => deploy::ui(self.state, ui),
                Pane::Issues => issues::ui(self.state, ui),
            });
        egui_tiles::UiResponse::None
    }
}

/// Visual-first default layout: left ModelTree (tabbed with Block,
/// Scenarios, Validate and Deploy), right the Diagram over the Scope (in a
/// tab tile ready to host Editor on demand), bottom Issues. Raw TOML [`Pane::Editor`] is NOT included by default.
pub fn default_tree() -> egui_tiles::Tree<Pane> {
    let mut tiles = egui_tiles::Tiles::default();

    let left: Vec<_> = [
        Pane::ModelTree,
        Pane::Block,
        Pane::Scenarios,
        Pane::Validate,
        Pane::Deploy,
    ]
    .into_iter()
    .map(|pane| tiles.insert_pane(pane))
    .collect();
    let left = tiles.insert_tab_tile(left);
    let diagram = tiles.insert_pane(Pane::Diagram);
    let scope = tiles.insert_pane(Pane::Scope);
    let scope = tiles.insert_tab_tile(vec![scope]);
    let mut right = egui_tiles::Linear::new(egui_tiles::LinearDir::Vertical, vec![diagram, scope]);
    right.shares.set_share(diagram, 0.5);
    right.shares.set_share(scope, 0.5);
    let right = tiles.insert_container(right);

    let mut row = egui_tiles::Linear::new(egui_tiles::LinearDir::Horizontal, vec![left, right]);
    row.shares.set_share(left, 0.38);
    row.shares.set_share(right, 0.62);
    let row = tiles.insert_container(row);

    let issues = tiles.insert_pane(Pane::Issues);
    let mut column = egui_tiles::Linear::new(egui_tiles::LinearDir::Vertical, vec![row, issues]);
    column.shares.set_share(row, 0.86);
    column.shares.set_share(issues, 0.14);
    let root = tiles.insert_container(column);

    egui_tiles::Tree::new(egui::Id::unique("aluda_layout"), root, tiles)
}

/// Whether [`Pane::Editor`] is currently present in `tree`.
pub fn has_code_preview(tree: &egui_tiles::Tree<Pane>) -> bool {
    tree.tiles.find_pane(&Pane::Editor).is_some()
}

/// Show or hide the [`Pane::Editor`] tab without reflowing the rest of `tree`.
///
/// When enabled, `Editor` is appended to the tab container that holds
/// [`Pane::Scope`] (falling back to the first tab container) and activated.
/// When disabled, the `Editor` tile is removed and `Scope` is activated.
pub fn set_code_preview(tree: &mut egui_tiles::Tree<Pane>, show: bool) {
    if show {
        if let Some(editor_id) = tree.tiles.find_pane(&Pane::Editor) {
            activate_tile(tree, editor_id);
            return;
        }
        let target_tabs = find_tabs_for(tree, Pane::Scope).or_else(|| first_tabs_tile(tree));
        let editor_id = tree.tiles.insert_pane(Pane::Editor);
        if let Some(tabs_id) = target_tabs
            && let Some(egui_tiles::Tile::Container(egui_tiles::Container::Tabs(tabs))) =
                tree.tiles.get_mut(tabs_id)
        {
            tabs.add_child(editor_id);
            tabs.set_active(editor_id);
        }
        return;
    }

    let Some(editor_id) = tree.tiles.find_pane(&Pane::Editor) else {
        return;
    };
    if let Some(parent_id) = tree.tiles.parent_of(editor_id)
        && let Some(egui_tiles::Tile::Container(container)) = tree.tiles.get_mut(parent_id)
    {
        container.remove_child(editor_id);
        if let egui_tiles::Container::Tabs(tabs) = container
            && tabs.active == Some(editor_id)
        {
            tabs.active = tabs.children.first().copied();
        }
    }
    let _ = tree.tiles.remove(editor_id);
    activate_pane(tree, Pane::Scope);
}

/// Make `pane` the active tab in its enclosing `Tabs` container, if present.
pub fn activate_pane(tree: &mut egui_tiles::Tree<Pane>, pane: Pane) {
    if let Some(tile_id) = tree.tiles.find_pane(&pane) {
        activate_tile(tree, tile_id);
    }
}

fn activate_tile(tree: &mut egui_tiles::Tree<Pane>, tile_id: egui_tiles::TileId) {
    if let Some(parent_id) = tree.tiles.parent_of(tile_id)
        && let Some(egui_tiles::Tile::Container(egui_tiles::Container::Tabs(tabs))) =
            tree.tiles.get_mut(parent_id)
    {
        tabs.set_active(tile_id);
    }
}

fn find_tabs_for(tree: &egui_tiles::Tree<Pane>, pane: Pane) -> Option<egui_tiles::TileId> {
    let pane_id = tree.tiles.find_pane(&pane)?;
    let parent_id = tree.tiles.parent_of(pane_id)?;
    matches!(
        tree.tiles.get(parent_id),
        Some(egui_tiles::Tile::Container(egui_tiles::Container::Tabs(_)))
    )
    .then_some(parent_id)
}

fn first_tabs_tile(tree: &egui_tiles::Tree<Pane>) -> Option<egui_tiles::TileId> {
    tree.tiles.iter().find_map(|(&id, tile)| {
        matches!(
            tile,
            egui_tiles::Tile::Container(egui_tiles::Container::Tabs(_))
        )
        .then_some(id)
    })
}
