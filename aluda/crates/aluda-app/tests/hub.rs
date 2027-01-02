//! egui_kittest UI tests for Phase 1 UX overhaul:
//! Project Hub entry point, New Model dialog, Examples gallery with Load & Run,
//! persistent top menu bar & shortcuts, File I/O Save/Open round-trip,
//! unsaved-changes guard (Cancel / Discard / Save / close interception),
//! persisted recent projects (cap + deduplication), and visual-first hidden
//! Code Preview toggle.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_app::examples::EXAMPLES;
use aluda_app::file_io::MemoryFileIo;
use aluda_app::store::{MAX_RECENTS, MemoryProjectStore, RecentProject};
use aluda_app::{AludaApp, Screen};
use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::{By, NodeT as _, Queryable as _};

fn harness(app: AludaApp) -> Harness<'static, AludaApp> {
    Harness::builder()
        .with_size(egui::Vec2::new(1400.0, 900.0))
        .with_accessibility_check(false)
        .build_ui_state(|ui, app: &mut AludaApp| app.show(ui), app)
}

/// Collect every rendered label and value in the accessibility tree so
/// negative assertions ("no TOML text anywhere on the Hub") are non-vacuous.
fn all_visible_text(h: &Harness<'static, AludaApp>) -> String {
    h.query_all_by_label_contains("")
        .filter_map(|node| {
            let n = node.accesskit_node();
            n.label().or_else(|| n.value())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn cold_start_shows_hub_without_toml() {
    let mut h = harness(AludaApp::start());
    h.run_ok();

    assert_eq!(h.state().screen, Screen::Hub);

    // Core Hub sections and controls are present.
    h.get_by_label("New Model");
    h.get_by_label("Open Project...");
    h.get_by_label("Recent Projects");
    h.get_by_label("Examples");
    h.get_by_label("Differential-Drive Mobile Robot");
    h.get_by_label("HVAC Thermostat Controller");
    for example in EXAMPLES {
        h.get_by_label(example.title);
    }
    assert!(EXAMPLES.len() >= 5);
    assert_eq!(
        h.get_all_by_label("Load & Run").count(),
        EXAMPLES.len(),
        "each embedded example must offer a Load & Run button"
    );

    // Top menu bar is persistent on the Hub too.
    h.get_by_label("File");
    h.get_by_label("View");

    // No raw TOML syntax or code editor appears anywhere on the Hub.
    let text = all_visible_text(&h);
    assert!(
        text.contains("Aluda Project Hub"),
        "text sweep must observe the Hub"
    );
    for forbidden in [
        "schema_version",
        "[[components]]",
        "[[connections]]",
        "[[scenarios]]",
        "name =",
    ] {
        assert!(
            !text.contains(forbidden),
            "Hub must not expose raw TOML (`{forbidden}`):\n{text}"
        );
    }
    assert!(
        h.query_by_role(egui::Role::MultilineTextInput).is_none(),
        "no code editor on the Hub"
    );
}

/// Every card is whole and inside the window, whatever its width, and the
/// cards stand in rows.
#[test]
fn the_examples_fit_the_window() {
    for (width, columns) in [(1400.0, 3), (820.0, 2), (400.0, 1)] {
        let mut h = harness(AludaApp::start());
        h.set_size(egui::Vec2::new(width, 900.0));
        h.run_ok();
        let window = egui::Rangef::new(0.0, width);
        let rects = |label: &str| -> Vec<egui::Rect> {
            h.get_all_by_label(label).map(|n| n.rect()).collect()
        };
        let titles: Vec<egui::Rect> = EXAMPLES.iter().flat_map(|e| rects(e.title)).collect();
        let buttons = rects("Load & Run");
        for (title, button) in titles.iter().zip(&buttons) {
            assert!(window.contains(title.left()) && window.contains(title.right()));
            assert!(window.contains(button.left()) && window.contains(button.right()));
            assert!(button.top() - title.bottom() < 240.0, "{title} {button}");
            assert!(button.top() > title.bottom(), "{title} {button}");
        }
        let first_row = titles.iter().filter(|t| t.top() == titles[0].top());
        assert_eq!(first_row.count(), columns, "at a width of {width}");
    }
}

#[test]
fn new_model_creates_parsable_model_with_chosen_name() {
    let store = MemoryProjectStore::new();
    let app = AludaApp::start_with(Box::new(store.clone()), Box::new(MemoryFileIo::new()));
    let mut h = harness(app);
    h.run_ok();

    h.get_by_label("New Model").click();
    h.run_ok();

    // Modal asks for project name and primary domain (all four radio options).
    h.get_by_label("Create New Model");
    for domain in [
        "Control Logic",
        "State Machine",
        "System / Plant Simulation",
        "Test & HIL",
    ] {
        h.get(By::new().role(egui::Role::RadioButton).label(domain));
    }

    // Select a domain and enter a custom project name.
    h.get(
        By::new()
            .role(egui::Role::RadioButton)
            .label("State Machine"),
    )
    .click();
    h.run_ok();

    // Clear default name and type the chosen name.
    let input = h.get_by_role(egui::Role::TextInput);
    input.focus();
    h.run_ok();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.run_ok();
    h.get_by_role(egui::Role::TextInput)
        .type_text("servo_controller");
    h.run_ok();

    h.get_by_label("Create").click();
    h.run_ok();

    assert_eq!(h.state().screen, Screen::Workspace);
    let state = &h.state().state;
    assert_eq!(state.n_errors(), 0, "new blank model must have no errors");
    assert_eq!(
        state.n_warnings(),
        0,
        "new blank model must have no warnings"
    );
    let model = state.model.as_ref().expect("blank model must parse");
    assert_eq!(model.schema_version, 1);
    assert_eq!(model.name, "servo_controller");
    assert!(model.components.is_empty());
    assert!(state.ir.is_some(), "blank model must lower cleanly");
    assert!(!state.is_dirty(), "newly created model starts clean");

    // Recorded in the persisted recent list.
    let saved_recents = store.snapshot();
    assert_eq!(saved_recents.len(), 1);
    assert_eq!(saved_recents[0].name, "servo_controller");
    assert_eq!(saved_recents[0].domain.as_deref(), Some("State Machine"));
}

#[test]
fn example_load_and_run_lands_in_workspace_with_verdicts() {
    let mut h = harness(AludaApp::start());
    h.run_ok();

    // First example card is Differential-Drive Mobile Robot.
    let first_load = h
        .get_all_by_label("Load & Run")
        .next()
        .expect("robot Load & Run button");
    first_load.click();

    let mut done = false;
    for _ in 0..1000 {
        h.run_ok();
        let state = &h.state().state;
        if state.results.len() == 4 && state.runner.in_flight() == 0 {
            done = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(done, "example Load & Run did not finish scenarios in time");
    h.run_ok();

    assert_eq!(h.state().screen, Screen::Workspace);
    assert_eq!(
        h.get_all_by_label("pass").count(),
        3,
        "tc1/tc2/tc4 must show pass verdicts"
    );
    h.get_by_label_contains("expected fail");
    h.get_by_label_contains("runs: 3 pass · 0 fail · 1 expected-fail");

    // Return to Hub and load the second example (thermostat).
    h.get_by_label("Hub").click();
    h.run_ok();
    assert_eq!(h.state().screen, Screen::Hub);

    let second_load = h
        .get_all_by_label("Load & Run")
        .nth(1)
        .expect("thermostat Load & Run button");
    second_load.click();
    h.run_ok();

    assert_eq!(h.state().screen, Screen::Workspace);
    assert_eq!(h.state().state.n_errors(), 0);
    h.get_by_label_contains("thermostat (controller)");
    h.get_by_label_contains("hysteresis (discriminator)");
}

#[test]
fn save_then_open_round_trips_identical_source() {
    let file_io = MemoryFileIo::new();
    let app = AludaApp::default().with_file_io(Box::new(file_io.clone()));
    let mut h = harness(app);
    h.run_ok();

    // Mutate source slightly to mark dirty and make content distinctive.
    let custom_source = format!("# saved round-trip marker\n{}", h.state().state.source);
    h.state_mut().state.source = custom_source.clone();
    h.state_mut().state.reparse();
    h.run_ok();
    assert!(h.state().state.is_dirty());
    h.get_by_label("diffdrive_go_to_goal *");

    // Save via top bar quick-access Save button.
    h.get_by_label("Save File").click();
    h.run_ok();
    // Poll the delivered Saved event on the next frame.
    h.run_ok();

    assert!(!h.state().state.is_dirty(), "Save must clear dirty flag");
    let (saved_name, saved_contents) = file_io
        .last_saved()
        .expect("MemoryFileIo must record saved file");
    assert!(
        saved_name.ends_with(".aluda"),
        "default save extension must be .aluda, got `{saved_name}`"
    );
    assert_eq!(saved_contents, custom_source);

    // Replace active model with a different clean model before opening back.
    h.state_mut().state.load_clean_source(
        "schema_version = 1\nname = \"other\"\ncomponents = []\n".to_owned(),
        None,
        None,
    );
    h.run_ok();
    assert_ne!(h.state().state.source, custom_source);

    // Open reads back the saved file from MemoryFileIo.
    h.get_by_label("Open").click();
    h.run_ok();
    h.run_ok();

    assert_eq!(
        h.state().state.source,
        custom_source,
        "Save then Open must round-trip the identical source"
    );
    assert!(!h.state().state.is_dirty());
    assert!(h.state().state.model.is_some());
}

#[test]
fn dirty_guard_appears_only_when_dirty_and_handles_cancel_discard_save() {
    let file_io = MemoryFileIo::new();
    let app = AludaApp::default().with_file_io(Box::new(file_io.clone()));
    let mut h = harness(app);
    h.run_ok();

    // 1. Clean state: clicking New goes straight to Create New Model (no guard).
    assert!(!h.state().state.is_dirty());
    h.get_by_label("New").click();
    h.run_ok();
    assert!(
        h.query_by_label("You have unsaved changes").is_none(),
        "dirty guard must NOT appear when clean"
    );
    h.get_by_label("Create New Model");
    h.get_by_label("Cancel").click();
    h.run_ok();

    // 2. Make dirty: guard MUST appear on New.
    let edited_source = format!("# dirty edit\n{}", h.state().state.source);
    h.state_mut().state.source = edited_source.clone();
    h.state_mut().state.reparse();
    h.run_ok();
    assert!(h.state().state.is_dirty());
    h.get_by_label("diffdrive_go_to_goal *");

    h.get_by_label("New").click();
    h.run_ok();
    h.get_by_label("You have unsaved changes");
    h.get_by_label("Save");
    h.get_by_label("Discard");
    h.get_by_label("Cancel");

    // 3. Cancel keeps the edited state and closes the guard.
    h.get_by_label("Cancel").click();
    h.run_ok();
    assert!(h.query_by_label("You have unsaved changes").is_none());
    assert!(h.query_by_label("Create New Model").is_none());
    assert_eq!(h.state().state.source, edited_source);
    assert!(h.state().state.is_dirty());

    // 4. Discard proceeds to the Create New Model dialog.
    h.get_by_label("New").click();
    h.run_ok();
    h.get_by_label("You have unsaved changes");
    h.get_by_label("Discard").click();
    h.run_ok();
    assert!(h.query_by_label("You have unsaved changes").is_none());
    h.get_by_label("Create New Model");
    h.get_by_label("Cancel").click();
    h.run_ok();

    // 5. Save inside the guard persists via FileIo, clears dirty, and proceeds.
    assert!(h.state().state.is_dirty());
    h.get_by_label("New").click();
    h.run_ok();
    h.get_by_label("You have unsaved changes");
    h.get_by_label("Save").click();
    h.run_ok();
    h.run_ok();

    assert!(!h.state().state.is_dirty(), "guard Save must clear dirty");
    assert_eq!(
        file_io.last_saved().map(|(_, s)| s),
        Some(edited_source),
        "guard Save must persist the edited source"
    );
    h.get_by_label("Create New Model");
}

#[test]
fn recent_projects_persist_deduplicate_and_cap_via_store() {
    let store = MemoryProjectStore::new();
    let file_io = MemoryFileIo::new();

    // Open 12 distinct models through FileIo, then re-open an older one with
    // updated content to verify both capping at MAX_RECENTS and deduplication.
    let app = AludaApp::start_with(Box::new(store.clone()), Box::new(file_io.clone()));
    let mut h = harness(app);
    h.run_ok();

    for i in 0..12 {
        let name = format!("proj_{i:02}");
        let src = format!("schema_version = 1\nname = \"{name}\"\ncomponents = []\n");
        file_io.queue_open(format!("{name}.aluda"), src);
        h.get_by_label("Open").click();
        h.run_ok();
        h.run_ok();
    }

    assert_eq!(h.state().recents().len(), MAX_RECENTS);
    assert_eq!(h.state().recents()[0].name, "proj_11");
    assert_eq!(h.state().recents()[MAX_RECENTS - 1].name, "proj_02");

    // Re-open proj_05 with updated content: must deduplicate and move to front.
    let updated_src =
        "# updated\nschema_version = 1\nname = \"proj_05\"\ncomponents = []\n".to_owned();
    file_io.queue_open("proj_05.aluda", updated_src.clone());
    h.get_by_label("Open").click();
    h.run_ok();
    h.run_ok();

    assert_eq!(h.state().recents().len(), MAX_RECENTS);
    assert_eq!(h.state().recents()[0].name, "proj_05");
    assert_eq!(h.state().recents()[0].source, updated_src);
    assert_eq!(
        h.state()
            .recents()
            .iter()
            .filter(|r| r.name == "proj_05")
            .count(),
        1,
        "recent list must deduplicate by name"
    );

    // Drop the first app and cold-start a fresh app over the same store:
    // the Hub must display the persisted recents and reopen proj_05.
    drop(h);
    let fresh = AludaApp::start_with(Box::new(store), Box::new(MemoryFileIo::new()));
    let mut h2 = harness(fresh);
    h2.run_ok();
    assert_eq!(h2.state().screen, Screen::Hub);
    assert_eq!(h2.state().recents().len(), MAX_RECENTS);
    h2.get_by_label("proj_05").click();
    h2.run_ok();

    assert_eq!(h2.state().screen, Screen::Workspace);
    assert_eq!(h2.state().state.source, updated_src);
}

#[test]
fn code_preview_hidden_by_default_and_toggled_via_view_menu() {
    let mut h = harness(AludaApp::default());
    h.run_ok();

    // Hidden by default on launch.
    assert!(!h.state().code_preview());
    assert!(
        h.query_by_label("Editor").is_none(),
        "Editor tab must be hidden by default"
    );
    assert!(
        h.query_by_role(egui::Role::MultilineTextInput).is_none(),
        "raw TOML text editor must not render by default"
    );

    // Core visual panes remain present.
    h.get_by_label("Model");
    h.get_by_label("Scenarios");
    h.get_by_label("Deploy");
    h.get_by_label("Scope");

    // Enable View > Advanced: Code Preview.
    h.get_by_label("View").click();
    h.run_ok();
    h.get_by_label("Advanced: Code Preview").click();
    h.run_ok();

    assert!(h.state().code_preview());
    h.get_by_label("Editor");
    h.get_by_role(egui::Role::MultilineTextInput);
    h.get_by_label_contains("parsed OK");

    // Other panes were not removed or lost.
    h.get_by_label("Model");
    h.get_by_label("Scenarios");
    h.get_by_label("Deploy");
    h.get_by_label("Scope");

    // Disable View > Advanced: Code Preview.
    h.get_by_label("View").click();
    h.run_ok();
    h.get_by_label("Advanced: Code Preview").click();
    h.run_ok();

    assert!(!h.state().code_preview());
    assert!(h.query_by_label("Editor").is_none());
    assert!(h.query_by_role(egui::Role::MultilineTextInput).is_none());

    // Never persisted: a fresh launch starts with code preview off.
    let mut h_fresh = harness(AludaApp::default());
    h_fresh.run_ok();
    assert!(!h_fresh.state().code_preview());
    assert!(h_fresh.query_by_label("Editor").is_none());
}

#[test]
fn shortcuts_and_file_menu_drive_save_as_and_export() {
    let file_io = MemoryFileIo::new();
    let app = AludaApp::default().with_file_io(Box::new(file_io.clone()));
    let mut h = harness(app);
    h.run_ok();

    // Ctrl/Cmd+N opens Create New Model when clean.
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::N);
    h.run_ok();
    h.get_by_label("Create New Model");
    h.get_by_label("Cancel").click();
    h.run_ok();

    // Ctrl/Cmd+Shift+S saves via Save As.
    h.key_press_modifiers(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        egui::Key::S,
    );
    h.run_ok();
    h.run_ok();
    assert_eq!(file_io.saved_files().len(), 1);

    // File > Export... exports without failing or altering active path.
    let path_before = h.state().state.current_path.clone();
    h.get_by_label("File").click();
    h.run_ok();
    h.get_by_label("Export...").click();
    h.run_ok();
    h.run_ok();
    assert_eq!(file_io.saved_files().len(), 2);
    assert_eq!(h.state().state.current_path, path_before);

    // Verify seeded recent entry also appears in File > Recent.
    let seeded = MemoryProjectStore::with_entries(vec![RecentProject {
        name: "seeded_plant".to_owned(),
        last_modified: "2026-12-14 10:00 UTC".to_owned(),
        source: "schema_version = 1\nname = \"seeded_plant\"\ncomponents = []\n".to_owned(),
        domain: Some("System / Plant Simulation".to_owned()),
        path: None,
    }]);
    let mut h_recent = harness(AludaApp::start_with(
        Box::new(seeded),
        Box::new(MemoryFileIo::new()),
    ));
    h_recent.run_ok();
    h_recent.get_by_label("seeded_plant").click();
    h_recent.run_ok();
    assert_eq!(h_recent.state().screen, Screen::Workspace);
    assert_eq!(h_recent.state().state.project_name(), "seeded_plant");
}

#[test]
fn close_request_while_dirty_shows_unsaved_guard() {
    let mut h = harness(AludaApp::default());
    h.run_ok();

    // Make the active model dirty.
    h.state_mut().state.source.push_str("\n# unsaved\n");
    h.state_mut().state.reparse();
    h.run_ok();
    assert!(h.state().state.is_dirty());

    // Simulate OS window close request on the root viewport.
    h.input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    h.run_ok();

    // The app must intercept the close and show the unsaved-changes modal.
    h.get_by_label("You have unsaved changes");
    h.get_by_label("Cancel").click();
    h.run_ok();
    assert!(h.query_by_label("You have unsaved changes").is_none());
    assert!(h.state().state.is_dirty());
}
