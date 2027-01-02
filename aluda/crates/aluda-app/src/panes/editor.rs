//! Editor pane: the raw TOML model source in a monospace multiline editor.
//!
//! Every edit reparses and relowers live through
//! [`AppState::reparse`]; a status line above the text shows the outcome.
//! Property-grid editing beyond raw TOML is out of MVP scope.
//!
//! Issue click-to-jump: the Issues pane stores a byte offset in
//! [`AppState::jump_to`]; this pane honors it by selecting the whole line
//! containing that offset and focusing the editor. Limitation (documented,
//! not worked around): egui's `TextEdit` only scrolls its cursor into view
//! in response to its own interaction events, and exposes no external
//! "scroll to cursor" API — so the selection and focus land correctly, but
//! on long sources the view may not scroll until the user next touches the
//! editor (e.g. presses an arrow key).

use eframe::egui;
use eframe::egui::text::{CCursor, CCursorRange};

use crate::state::{AppState, line_char_span};

pub fn ui(state: &mut AppState, ui: &mut egui::Ui) {
    let status = match &state.ir {
        Some(ir) => {
            let warn = state.n_warnings();
            let warn_txt = if warn > 0 {
                format!(", {warn} warning(s)")
            } else {
                String::new()
            };
            format!(
                "parsed OK - {} block(s), {} signal(s){warn_txt}",
                ir.blocks.len(),
                ir.signals.len()
            )
        }
        None => format!(
            "{} error(s), {} warning(s) - see Issues",
            state.n_errors(),
            state.n_warnings()
        ),
    };
    ui.monospace(status);
    ui.separator();

    let editor_id = egui::Id::unique("aluda_source_editor");

    // Honor a pending Issues jump by selecting the diag's line. Stored
    // before the TextEdit is built so this frame renders the selection.
    if let Some(byte) = state.jump_to.take() {
        let (start, end) = line_char_span(&state.source, byte);
        let mut st = egui::text_edit::TextEditState::load(ui.ctx(), editor_id).unwrap_or_default();
        st.cursor.set_char_range(Some(CCursorRange::two(
            CCursor::new(start),
            CCursor::new(end),
        )));
        st.store(ui.ctx(), editor_id);
        ui.ctx().memory_mut(|m| m.request_focus(editor_id));
    }

    egui::ScrollArea::vertical()
        .id_salt("editor_scroll")
        .show(ui, |ui| {
            let before = state.source.clone();
            let response = ui.add(
                egui::TextEdit::multiline(&mut state.source)
                    .id(editor_id)
                    .code_editor()
                    .desired_width(f32::INFINITY)
                    .desired_rows(40),
            );
            if response.changed() {
                state.edited("text", before);
            }
        });
}
