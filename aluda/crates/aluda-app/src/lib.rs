//! aluda visual modeling and simulation shell.
//!
//! An eframe/egui app with a visual-first Project Hub entry point
//! ([`Screen::Hub`]) and an `egui_tiles` workspace ([`Screen::Workspace`]):
//! model tree on the left (tabbed with scenarios and deploy), scope on the
//! right, issues along the bottom. The raw TOML editor is hidden by default
//! and toggled on demand via View > "Advanced: Code Preview".
//!
//! The library target carries all state ([`state::AppState`]), persistence
//! ([`store`]), file I/O ([`file_io`]), and UI ([`hub`], [`chrome`],
//! [`panes`]) so the egui_kittest integration tests drive exactly the
//! production code; `main.rs` is a thin native/wasm entry point.

pub mod check;
pub mod chrome;
pub mod decimate;
pub mod deploy;
pub mod examples;
pub mod file_io;
pub mod hub;
pub mod live;
pub mod panes;
pub mod remote;
pub mod sim;
pub mod site;
pub mod state;
pub mod store;
pub mod unload_guard;
pub mod verdict;

use eframe::egui;

use chrome::{
    MenuAction, MenuBarState, NewModelDecision, NewModelDraft, PendingAction, UnsavedDecision,
};
use examples::{EXAMPLES, ModelDomain, blank_model_source};
use file_io::{FileIo, FileIoEvent, SaveKind, platform_file_io};
use hub::{HubAction, HubState};
use state::AppState;
use store::{ProjectStore, RecentList, RecentProject, current_timestamp};
use unload_guard::UnloadGuard;

/// Top-level application screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// Visual-first Project Hub (New Model, Open Project, Recents, Examples).
    Hub,
    /// Active model workspace with model tree, scenarios, deploy, scope, issues.
    Workspace,
}

/// The application: mutable state, layout tree, Hub, persistence, and file I/O.
pub struct AludaApp {
    /// Model, diagnostics, run results — everything the panes act on.
    pub state: AppState,
    /// Active top-level screen (`Hub` on product launch; `Workspace` for
    /// `default()` / `with_source()`).
    pub screen: Screen,
    has_active_model: bool,
    tree: egui_tiles::Tree<panes::Pane>,
    code_preview: bool,
    hub: HubState,
    recents: RecentList,
    file_io: Box<dyn FileIo>,
    unload_guard: UnloadGuard,
    new_model_draft: Option<NewModelDraft>,
    unsaved_guard: Option<PendingAction>,
    after_save: Option<PendingAction>,
    allow_close: bool,
    status_notice: Option<String>,
    last_window_title: String,
}

impl AludaApp {
    /// Product entry point starting on the Project Hub with no model open yet.
    pub fn start() -> Self {
        Self::start_with_storage(None)
    }

    /// Product entry point starting on the Project Hub, restoring persisted
    /// recent projects from `eframe`'s `storage` when available.
    pub fn start_with_storage(storage: Option<&dyn eframe::Storage>) -> Self {
        Self::build_hub(RecentList::from_eframe_storage(storage), platform_file_io())
    }

    /// Product entry point starting on the Project Hub with injected
    /// [`ProjectStore`] and [`FileIo`] seams (primarily for headless tests).
    pub fn start_with(store: Box<dyn ProjectStore>, file_io: Box<dyn FileIo>) -> Self {
        Self::build_hub(RecentList::new(store), file_io)
    }

    /// Create an app directly in the Workspace editing the given model source.
    pub fn with_source(source: String) -> Self {
        Self {
            state: AppState::with_source(source),
            screen: Screen::Workspace,
            has_active_model: true,
            tree: panes::default_tree(),
            code_preview: false,
            hub: HubState::new(),
            recents: RecentList::from_eframe_storage(None),
            file_io: platform_file_io(),
            unload_guard: UnloadGuard::new(),
            new_model_draft: None,
            unsaved_guard: None,
            after_save: None,
            allow_close: false,
            status_notice: None,
            last_window_title: String::new(),
        }
    }

    /// Open a native file from a CLI path directly into the Workspace while
    /// preserving persisted recents from `storage`.
    pub fn open_initial_file(
        source: String,
        path: String,
        storage: Option<&dyn eframe::Storage>,
    ) -> Self {
        let mut app = Self::with_source(source);
        app.recents = RecentList::from_eframe_storage(storage);
        app.state.current_path = Some(path);
        app.record_current_as_recent();
        app
    }

    /// Replace the recent-projects store (builder helper for tests).
    #[must_use]
    pub fn with_store(mut self, store: Box<dyn ProjectStore>) -> Self {
        self.recents = RecentList::new(store);
        self
    }

    /// Replace the file I/O backend (builder helper for tests).
    #[must_use]
    pub fn with_file_io(mut self, file_io: Box<dyn FileIo>) -> Self {
        self.file_io = file_io;
        self
    }

    /// Whether View > "Advanced: Code Preview" is currently enabled.
    #[must_use]
    pub fn code_preview(&self) -> bool {
        self.code_preview
    }

    /// Toggle View > "Advanced: Code Preview" without persisting the setting.
    pub fn set_code_preview(&mut self, show: bool) {
        self.code_preview = show;
        panes::set_code_preview(&mut self.tree, show);
    }

    /// Current persisted recent projects, newest first.
    pub fn recents(&self) -> &[RecentProject] {
        self.recents.entries()
    }

    /// One frame of the full application UI. Shared verbatim by the eframe
    /// entry point and the egui_kittest harness.
    pub fn show(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.poll_background(&ctx);
        self.sync_close_guards(&ctx);
        self.sync_window_title(&ctx);

        let modal_open = self.unsaved_guard.is_some() || self.new_model_draft.is_some();
        let shortcut_action = chrome::handle_shortcuts(&ctx, self.has_active_model, modal_open);
        if self.screen == Screen::Workspace && !modal_open {
            self.undo_by_key(&ctx);
        }
        let menu_action = self.show_top_bar(ui);
        let hub_action = self.show_main_screen(ui);

        if let Some(action) = shortcut_action.or(menu_action) {
            self.handle_menu_action(action, &ctx);
        }
        if let Some(action) = hub_action {
            self.handle_hub_action(action, &ctx);
        }

        self.show_modals(&ctx);
    }

    /// Ctrl+Z and Ctrl+Shift+Z (or Ctrl+Y), unless a field has the
    /// keyboard: fields undo their own typing.
    fn undo_by_key(&mut self, ctx: &egui::Context) {
        if ctx.memory(|m| m.focused()).is_some() {
            return;
        }
        let command = egui::Modifiers::COMMAND;
        let again = command | egui::Modifiers::SHIFT;
        let pressed = |mods, key| ctx.input_mut(|i| i.consume_key(mods, key));
        // The one with more modifiers first: the other matches it too.
        if pressed(again, egui::Key::Z) || pressed(command, egui::Key::Y) {
            self.state.redo();
        } else if pressed(command, egui::Key::Z) {
            self.state.undo();
        }
    }

    fn build_hub(recents: RecentList, file_io: Box<dyn FileIo>) -> Self {
        let blank = blank_model_source("untitled", ModelDomain::ControlLogic);
        Self {
            state: AppState::with_source(blank),
            screen: Screen::Hub,
            has_active_model: false,
            tree: panes::default_tree(),
            code_preview: false,
            hub: HubState::new(),
            recents,
            file_io,
            unload_guard: UnloadGuard::new(),
            new_model_draft: None,
            unsaved_guard: None,
            after_save: None,
            allow_close: false,
            status_notice: None,
            last_window_title: String::new(),
        }
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        // Collect finished scenario runs first so every pane sees them
        // this frame (on wasm this also pumps one queued run — see `sim`).
        let finished = self.state.runner.poll(ctx);
        let received_any = !finished.is_empty();
        for done in finished {
            self.state.take(done);
        }
        // When a batch just drained and any verdict is FAIL, focus the
        // Scope on the first failing run (PDR 3b) — the outlier, not
        // whichever run happened to finish last.
        if received_any
            && self.state.runner.in_flight() == 0
            && let Some(failing) = self.state.first_failing_run()
        {
            self.state.selected_run = Some(failing);
        }
        // Pump Deploy template/events and Live telemetry regardless of which
        // tab is visible.
        self.state.deploy.poll(ctx);
        self.state.live.poll(ctx);

        for event in self.file_io.poll() {
            self.handle_file_io_event(event, ctx);
        }
    }

    fn handle_file_io_event(&mut self, event: FileIoEvent, ctx: &egui::Context) {
        match event {
            FileIoEvent::Opened {
                name,
                path,
                contents,
            } => {
                self.state.load_clean_source(contents, path, None);
                self.has_active_model = true;
                self.screen = Screen::Workspace;
                self.record_current_as_recent();
                self.status_notice = Some(format!("Opened {name}"));
            }
            FileIoEvent::Saved {
                name,
                path,
                contents,
                kind,
            } => {
                self.handle_saved_event(name, path, contents, kind, ctx);
            }
            FileIoEvent::Cancelled => {
                self.after_save = None;
            }
            FileIoEvent::Failed(msg) => {
                self.after_save = None;
                self.status_notice = Some(msg);
            }
        }
    }

    fn handle_saved_event(
        &mut self,
        name: String,
        path: Option<String>,
        contents: String,
        kind: SaveKind,
        ctx: &egui::Context,
    ) {
        match kind {
            SaveKind::Save => {
                if path.is_some() {
                    self.state.current_path = path;
                }
                self.state.saved_source = contents;
                self.record_current_as_recent();
                self.status_notice = Some(format!("Saved {name}"));
                if let Some(pending) = self.after_save.take() {
                    self.execute_action(pending, ctx);
                }
            }
            SaveKind::Export => {
                self.status_notice = Some(format!("Exported {name}"));
            }
        }
    }

    fn sync_close_guards(&mut self, ctx: &egui::Context) {
        let dirty = self.has_active_model && self.state.is_dirty();
        self.unload_guard.sync(dirty);

        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close && dirty {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.unsaved_guard = Some(PendingAction::CloseApp);
        }
    }

    fn sync_window_title(&mut self, ctx: &egui::Context) {
        let title = if !self.has_active_model {
            "aluda".to_owned()
        } else if self.state.is_dirty() {
            format!("aluda — {}*", self.state.project_name())
        } else {
            format!("aluda — {}", self.state.project_name())
        };
        if title != self.last_window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_window_title = title;
        }
    }

    fn show_top_bar(&self, ui: &mut egui::Ui) -> Option<MenuAction> {
        let project_name = self.state.project_name();
        let info = MenuBarState {
            screen: self.screen,
            has_active_model: self.has_active_model,
            project_name: &project_name,
            is_dirty: self.has_active_model && self.state.is_dirty(),
            code_preview: self.code_preview,
            recents: self.recents.entries(),
            status_notice: self.status_notice.as_deref(),
        };
        chrome::top_menu_bar(ui, &info)
    }

    fn show_main_screen(&mut self, ui: &mut egui::Ui) -> Option<HubAction> {
        match self.screen {
            Screen::Hub => {
                let mut action = None;
                egui::CentralPanel::default().show(ui, |ui| {
                    action = hub::show(ui, &self.hub, self.recents.entries());
                });
                action
            }
            Screen::Workspace => {
                // Without the fill, what shows behind the panes is whatever
                // the window is cleared to: black, also in a light theme.
                let fill = egui::Frame::NONE.fill(ui.visuals().panel_fill);
                egui::CentralPanel::no_frame().frame(fill).show(ui, |ui| {
                    let mut behavior = panes::PaneBehavior {
                        state: &mut self.state,
                    };
                    self.tree.ui(&mut behavior, ui);
                });
                if let Some(pane) = self.state.reveal.take() {
                    panes::activate_pane(&mut self.tree, pane);
                }
                None
            }
        }
    }

    fn show_modals(&mut self, ctx: &egui::Context) {
        if self.unsaved_guard.is_some() {
            let name = self.state.project_name();
            if let Some(decision) = chrome::show_unsaved_modal(ctx, &name) {
                self.apply_unsaved_decision(decision, ctx);
            }
            return;
        }

        if let Some(draft) = self.new_model_draft.as_mut()
            && let Some(decision) = chrome::show_new_model_modal(ctx, draft)
        {
            self.apply_new_model_decision(decision);
        }
    }

    fn apply_unsaved_decision(&mut self, decision: UnsavedDecision, ctx: &egui::Context) {
        let Some(pending) = self.unsaved_guard.take() else {
            return;
        };
        match decision {
            UnsavedDecision::Save => {
                self.after_save = Some(pending);
                self.trigger_save(false, ctx);
            }
            UnsavedDecision::Discard => {
                self.execute_action(pending, ctx);
            }
            UnsavedDecision::Cancel => {}
        }
    }

    fn apply_new_model_decision(&mut self, decision: NewModelDecision) {
        let Some(draft) = self.new_model_draft.take() else {
            return;
        };
        if decision != NewModelDecision::Create {
            return;
        }
        let source = blank_model_source(&draft.name, draft.domain);
        self.state
            .load_clean_source(source, None, Some(draft.domain.label().to_owned()));
        self.has_active_model = true;
        self.screen = Screen::Workspace;
        panes::activate_pane(&mut self.tree, panes::Pane::ModelTree);
        self.record_current_as_recent();
        self.status_notice = Some(format!("Created {}", self.state.project_name()));
    }

    fn handle_menu_action(&mut self, action: MenuAction, ctx: &egui::Context) {
        match action {
            MenuAction::Request(pending) => self.request_action(pending, ctx),
            MenuAction::Save => self.trigger_save(false, ctx),
            MenuAction::SaveAs => self.trigger_save(true, ctx),
            MenuAction::Export => self.trigger_export(ctx),
            MenuAction::GoHub => self.screen = Screen::Hub,
            MenuAction::GoWorkspace => {
                if self.has_active_model {
                    self.screen = Screen::Workspace;
                }
            }
            MenuAction::ToggleCodePreview(show) => self.set_code_preview(show),
        }
    }

    fn handle_hub_action(&mut self, action: HubAction, ctx: &egui::Context) {
        let pending = match action {
            HubAction::NewModel => PendingAction::NewModel,
            HubAction::OpenProject => PendingAction::OpenFile,
            HubAction::OpenRecent(entry) => PendingAction::OpenRecent(entry),
            HubAction::LoadAndRunExample(index) => PendingAction::OpenExample {
                index,
                run_scenarios: true,
            },
        };
        self.request_action(pending, ctx);
    }

    fn request_action(&mut self, pending: PendingAction, ctx: &egui::Context) {
        if self.has_active_model && self.state.is_dirty() {
            self.unsaved_guard = Some(pending);
        } else {
            self.execute_action(pending, ctx);
        }
    }

    fn execute_action(&mut self, action: PendingAction, ctx: &egui::Context) {
        match action {
            PendingAction::NewModel => {
                self.new_model_draft = Some(NewModelDraft::default());
            }
            PendingAction::OpenFile => {
                self.file_io.open(ctx);
            }
            PendingAction::OpenExample {
                index,
                run_scenarios,
            } => self.load_example(index, run_scenarios, ctx),
            PendingAction::OpenRecent(entry) => {
                self.state
                    .load_clean_source(entry.source, entry.path, entry.domain);
                self.has_active_model = true;
                self.screen = Screen::Workspace;
                self.record_current_as_recent();
                self.status_notice = Some(format!("Opened {}", self.state.project_name()));
            }
            PendingAction::CloseApp => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn load_example(&mut self, index: usize, run_scenarios: bool, ctx: &egui::Context) {
        let Some(ex) = EXAMPLES.get(index) else {
            return;
        };
        self.state.load_clean_source(
            ex.source.to_owned(),
            None,
            Some(ex.domain.label().to_owned()),
        );
        self.has_active_model = true;
        self.screen = Screen::Workspace;
        self.record_current_as_recent();
        self.status_notice = Some(format!("Loaded {}", ex.title));

        if run_scenarios && self.state.enqueue_model_scenarios(ctx) {
            panes::activate_pane(&mut self.tree, panes::Pane::Scenarios);
        } else {
            panes::activate_pane(&mut self.tree, panes::Pane::ModelTree);
        }
    }

    fn trigger_save(&mut self, force_dialog: bool, ctx: &egui::Context) {
        if !self.has_active_model {
            return;
        }
        let path = if force_dialog {
            None
        } else {
            self.state.current_path.as_deref()
        };
        let suggested = self.state.project_name();
        self.file_io
            .save(path, &suggested, &self.state.source, SaveKind::Save, ctx);
    }

    fn trigger_export(&mut self, ctx: &egui::Context) {
        if !self.has_active_model {
            return;
        }
        let suggested = self.state.project_name();
        self.file_io
            .save(None, &suggested, &self.state.source, SaveKind::Export, ctx);
    }

    fn record_current_as_recent(&mut self) {
        let entry = RecentProject {
            name: self.state.project_name(),
            last_modified: current_timestamp(),
            source: self.state.source.clone(),
            domain: self.state.current_domain.clone(),
            path: self.state.current_path.clone(),
        };
        self.recents.record(entry);
    }
}

impl Default for AludaApp {
    /// An app editing the embedded reference robot model in the Workspace.
    fn default() -> Self {
        Self::with_source(state::DEFAULT_MODEL_TOML.to_owned())
    }
}

impl eframe::App for AludaApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.show(ui);
        if let Some(storage) = frame.storage_mut() {
            self.recents.flush_eframe(storage);
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.recents.save_eframe(storage);
    }
}
