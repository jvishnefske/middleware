//! Persistent top menu bar, keyboard shortcuts, and product modals
//! ("Create New Model" and the "You have unsaved changes" guard).

use eframe::egui;

use crate::Screen;
use crate::examples::{EXAMPLES, ModelDomain};
use crate::store::RecentProject;

/// A destructive or model-replacing action that must pass through the
/// unsaved-changes guard whenever [`crate::state::AppState::is_dirty`] is
/// `true`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingAction {
    /// Open the "Create New Model" modal.
    NewModel,
    /// Open a model file via [`crate::file_io::FileIo`].
    OpenFile,
    /// Load an embedded example (optionally running its scenarios right away).
    OpenExample {
        /// Index into [`EXAMPLES`].
        index: usize,
        /// Whether to switch to Scenarios and enqueue all model scenarios.
        run_scenarios: bool,
    },
    /// Reopen an entry from the recent-projects list.
    OpenRecent(RecentProject),
    /// Close the native application window.
    CloseApp,
}

/// Editable fields of the "Create New Model" dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewModelDraft {
    /// Chosen project / model name.
    pub name: String,
    /// Chosen primary engineering domain.
    pub domain: ModelDomain,
}

impl Default for NewModelDraft {
    fn default() -> Self {
        Self {
            name: "my_model".to_owned(),
            domain: ModelDomain::ControlLogic,
        }
    }
}

/// Command emitted by the top menu bar or global keyboard shortcuts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    /// Guarded model-replacing action.
    Request(PendingAction),
    /// Save to the current path (or prompt if unsaved).
    Save,
    /// Prompt for a new file path and save.
    SaveAs,
    /// Export / download a copy of the model source.
    Export,
    /// Switch to the Project Hub screen.
    GoHub,
    /// Return to the active Workspace screen.
    GoWorkspace,
    /// Show or hide the advanced raw-TOML Code Preview pane.
    ToggleCodePreview(bool),
}

/// Read-only snapshot passed into [`top_menu_bar`].
pub struct MenuBarState<'a> {
    /// Currently visible top-level screen.
    pub screen: Screen,
    /// Whether a workspace model is loaded (enables Save / Save As / Export).
    pub has_active_model: bool,
    /// Active project's display name.
    pub project_name: &'a str,
    /// Whether the active model has unsaved modifications.
    pub is_dirty: bool,
    /// Whether "Advanced: Code Preview" is currently enabled.
    pub code_preview: bool,
    /// Recent projects for the `File > Recent` submenu.
    pub recents: &'a [RecentProject],
    /// Optional short status message (e.g. saved filename or I/O error).
    pub status_notice: Option<&'a str>,
}

/// Render the persistent top menu bar (shown on both Hub and Workspace).
pub fn top_menu_bar(ui: &mut egui::Ui, info: &MenuBarState<'_>) -> Option<MenuAction> {
    let mut action: Option<MenuAction> = None;

    egui::Panel::top("aluda_top_menu").show(ui, |ui| {
        egui::MenuBar::new().ui(ui, |ui| {
            file_menu(ui, info, &mut action);
            view_menu(ui, info, &mut action);
            ui.separator();
            quick_access_buttons(ui, info, &mut action);
            right_status_strip(ui, info, &mut action);
        });
    });

    action
}

fn file_menu(ui: &mut egui::Ui, info: &MenuBarState<'_>, action: &mut Option<MenuAction>) {
    ui.menu_button("File", |ui| {
        if ui
            .add(egui::Button::new("New...").shortcut_text("Ctrl+N"))
            .clicked()
        {
            *action = Some(MenuAction::Request(PendingAction::NewModel));
            ui.close();
        }
        if ui
            .add(egui::Button::new("Open...").shortcut_text("Ctrl+O"))
            .clicked()
        {
            *action = Some(MenuAction::Request(PendingAction::OpenFile));
            ui.close();
        }
        ui.menu_button("Open Example...", |ui| example_items(ui, action));
        ui.menu_button("Recent", |ui| recent_items(ui, info, action));

        ui.separator();

        save_items(ui, info, action);

        if info.screen == Screen::Workspace {
            ui.separator();
            if ui.button("Project Hub").clicked() {
                *action = Some(MenuAction::GoHub);
                ui.close();
            }
        }
    });
}

fn example_items(ui: &mut egui::Ui, action: &mut Option<MenuAction>) {
    for (idx, ex) in EXAMPLES.iter().enumerate() {
        if ui.button(ex.title).clicked() {
            *action = Some(MenuAction::Request(PendingAction::OpenExample {
                index: idx,
                run_scenarios: false,
            }));
            ui.close();
        }
    }
}

fn recent_items(ui: &mut egui::Ui, info: &MenuBarState<'_>, action: &mut Option<MenuAction>) {
    if info.recents.is_empty() {
        ui.add_enabled(false, egui::Button::new("(no recent projects)"));
        return;
    }
    for entry in info.recents {
        if ui.button(&entry.name).clicked() {
            *action = Some(MenuAction::Request(PendingAction::OpenRecent(
                entry.clone(),
            )));
            ui.close();
        }
    }
}

fn save_items(ui: &mut egui::Ui, info: &MenuBarState<'_>, action: &mut Option<MenuAction>) {
    {
        if ui
            .add_enabled(
                info.has_active_model,
                egui::Button::new("Save").shortcut_text("Ctrl+S"),
            )
            .clicked()
        {
            *action = Some(MenuAction::Save);
            ui.close();
        }
        if ui
            .add_enabled(
                info.has_active_model,
                egui::Button::new("Save As...").shortcut_text("Ctrl+Shift+S"),
            )
            .clicked()
        {
            *action = Some(MenuAction::SaveAs);
            ui.close();
        }
        if ui
            .add_enabled(info.has_active_model, egui::Button::new("Export..."))
            .clicked()
        {
            *action = Some(MenuAction::Export);
            ui.close();
        }
    }
}

fn view_menu(ui: &mut egui::Ui, info: &MenuBarState<'_>, action: &mut Option<MenuAction>) {
    ui.menu_button("View", |ui| {
        let mut preview = info.code_preview;
        if ui
            .checkbox(&mut preview, "Advanced: Code Preview")
            .changed()
        {
            *action = Some(MenuAction::ToggleCodePreview(preview));
            ui.close();
        }
    });
}

fn quick_access_buttons(
    ui: &mut egui::Ui,
    info: &MenuBarState<'_>,
    action: &mut Option<MenuAction>,
) {
    if ui.button("New").clicked() {
        *action = Some(MenuAction::Request(PendingAction::NewModel));
    }
    if ui.button("Open").clicked() {
        *action = Some(MenuAction::Request(PendingAction::OpenFile));
    }
    if ui
        .add_enabled(info.has_active_model, egui::Button::new("Save File"))
        .clicked()
    {
        *action = Some(MenuAction::Save);
    }
}

fn right_status_strip(ui: &mut egui::Ui, info: &MenuBarState<'_>, action: &mut Option<MenuAction>) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if info.screen == Screen::Workspace {
            if ui.button("Hub").clicked() {
                *action = Some(MenuAction::GoHub);
            }
            ui.separator();
        } else if info.has_active_model {
            if ui.button("Workspace").clicked() {
                *action = Some(MenuAction::GoWorkspace);
            }
            ui.separator();
        }

        if info.has_active_model {
            let title = if info.is_dirty {
                format!("{} *", info.project_name)
            } else {
                info.project_name.to_owned()
            };
            ui.strong(title);
        }

        if let Some(msg) = info.status_notice {
            ui.separator();
            ui.weak(msg);
        }
    });
}

/// Consume standard file keyboard shortcuts (`Cmd/Ctrl+N`, `O`, `S`, `Shift+S`).
///
/// Shortcuts are suppressed while a modal is open so dialog interactions are
/// never hijacked.
pub fn handle_shortcuts(
    ctx: &egui::Context,
    has_active_model: bool,
    modal_open: bool,
) -> Option<MenuAction> {
    if modal_open {
        return None;
    }
    let save_as = egui::KeyboardShortcut::new(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        egui::Key::S,
    );
    let save = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::S);
    let new_sc = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::N);
    let open_sc = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::O);

    ctx.input_mut(|i| {
        if has_active_model && i.consume_shortcut(&save_as) {
            return Some(MenuAction::SaveAs);
        }
        if has_active_model && i.consume_shortcut(&save) {
            return Some(MenuAction::Save);
        }
        if i.consume_shortcut(&new_sc) {
            return Some(MenuAction::Request(PendingAction::NewModel));
        }
        if i.consume_shortcut(&open_sc) {
            return Some(MenuAction::Request(PendingAction::OpenFile));
        }
        None
    })
}

/// Outcome of the "You have unsaved changes" guard modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsavedDecision {
    /// Save the current model first, then proceed with the pending action.
    Save,
    /// Discard unsaved changes and proceed immediately.
    Discard,
    /// Abort the pending action and keep the current model untouched.
    Cancel,
}

/// Show the "You have unsaved changes" confirmation modal.
pub fn show_unsaved_modal(ctx: &egui::Context, project_name: &str) -> Option<UnsavedDecision> {
    let mut decision = None;
    let modal = egui::Modal::new(egui::Id::unique("aluda_unsaved_changes_modal")).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.heading("You have unsaved changes");
        ui.add_space(8.0);
        ui.label(format!(
            "\"{project_name}\" has unsaved changes. Do you want to save them before continuing?"
        ));
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            if ui.button("Save").clicked() {
                decision = Some(UnsavedDecision::Save);
            }
            if ui.button("Discard").clicked() {
                decision = Some(UnsavedDecision::Discard);
            }
            if ui.button("Cancel").clicked() {
                decision = Some(UnsavedDecision::Cancel);
            }
        });
    });
    if modal.should_close() && decision.is_none() {
        decision = Some(UnsavedDecision::Cancel);
    }
    decision
}

/// Outcome of the "Create New Model" modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewModelDecision {
    /// Create the blank model from the current draft.
    Create,
    /// Dismiss the dialog without creating a model.
    Cancel,
}

/// Show the "Create New Model" dialog asking for project name and primary
/// domain.
pub fn show_new_model_modal(
    ctx: &egui::Context,
    draft: &mut NewModelDraft,
) -> Option<NewModelDecision> {
    let mut decision = None;
    let modal = egui::Modal::new(egui::Id::unique("aluda_new_model_modal")).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.heading("Create New Model");
        ui.add_space(8.0);

        let name_label = ui.label("Project name");
        let name_edit = ui
            .add(
                egui::TextEdit::singleline(&mut draft.name)
                    .hint_text("e.g. motor_controller")
                    .desired_width(f32::INFINITY),
            )
            .labelled_by(name_label.id);
        let pressed_enter = name_edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

        ui.add_space(10.0);
        ui.label("Primary domain");
        ui.add_space(4.0);
        for &domain in ModelDomain::ALL {
            ui.radio_value(&mut draft.domain, domain, domain.label());
        }

        ui.add_space(14.0);
        let can_create = !draft.name.trim().is_empty();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(can_create, egui::Button::new("Create"))
                .clicked()
                || (can_create && pressed_enter)
            {
                decision = Some(NewModelDecision::Create);
            }
            if ui.button("Cancel").clicked() {
                decision = Some(NewModelDecision::Cancel);
            }
        });
    });
    if modal.should_close() && decision.is_none() {
        decision = Some(NewModelDecision::Cancel);
    }
    decision
}
