//! Block pane: everything about one component, and the functions of the
//! model.
//!
//! Every field here is an edit of the model file ([`aluda_edit`]); there
//! is no other state to apply or to lose.

use aluda_edit::{BlockView, Contract, ParamView, PortView, Side, View};
use aluda_math::builtin;
use aluda_model::Severity;
use eframe::egui;

use super::fields::{self, Tone, borrowed};
use crate::state::{AppState, line_col};

pub fn ui(state: &mut AppState, ui: &mut egui::Ui) {
    let Some(view) = state.view.clone() else {
        Tone::Bad.say(ui, "The file is not readable as it is. See Issues.");
        return;
    };
    egui::ScrollArea::vertical()
        .id_salt("block_scroll")
        .auto_shrink(false)
        .show(ui, |ui| {
            if let Some(why) = &state.refused {
                Tone::Look.say(ui, why);
            }
            let open = state.block.clone();
            match open.and_then(|name| view.block(&name)) {
                Some(b) => block(state, ui, &view, b),
                None => choose(state, ui, &view),
            }
            ui.separator();
            functions(state, ui, &view);
        });
}

fn choose(state: &mut AppState, ui: &mut egui::Ui, view: &View) {
    ui.label("Click a block in the diagram, or choose one:");
    ui.horizontal_wrapped(|ui| {
        for b in &view.blocks {
            if ui.button(&b.name).clicked() {
                state.block = Some(b.name.clone());
            }
        }
    });
}

fn block(state: &mut AppState, ui: &mut egui::Ui, view: &View, b: &BlockView) {
    heading(state, ui, b);
    if b.machine {
        ui.weak(
            "This block is a state machine. Its states and rows are edited in View > Advanced: \
             Code Preview.",
        );
    }
    problems(state, ui, &b.name);
    ui.add_space(6.0);
    inputs(state, ui, view, b);
    outputs(state, ui, b);
    params(state, ui, b);
    equations(state, ui, b);
    contracts(state, ui, b);
}

fn heading(state: &mut AppState, ui: &mut egui::Ui, b: &BlockView) {
    let name = &b.name;
    ui.horizontal_wrapped(|ui| {
        ui.label("Name");
        if let Some(new) = fields::word(ui, &format!("name of {name}"), name, 120.0)
            && state.edit("", |e| e.rename_block(name, &new)).is_some()
        {
            state.block = Some(new);
        }
        ui.label("Kind");
        if let Some(new) = fields::word(ui, &format!("kind of {name}"), &b.kind, 80.0) {
            state.edit("", |e| e.set_kind(name, &new));
        }
        if ui.button("Delete block").clicked() {
            state.edit("", |e| e.remove_block(name));
        }
    });
    ui.horizontal_wrapped(|ui| {
        let mut sampled = b.sample_ms.is_some();
        if ui.checkbox(&mut sampled, "Runs on a node, every").changed() {
            state.edit("", |e| e.set_sample_ms(name, sampled.then_some(10)));
        }
        match b.sample_ms {
            Some(ms) => {
                let label = format!("sample time of {name}");
                if let Some(new) = fields::value(ui, &label, ms as f64, 50.0)
                    && (1.0..=3.6e6).contains(&new)
                {
                    state.edit("", |e| e.set_sample_ms(name, Some(new.round() as u32)));
                }
                ui.label("ms");
            }
            None => {
                ui.weak("(continuous: part of the world)");
            }
        }
    });
}

/// What is wrong in this block, where it is being worked on.
fn problems(state: &mut AppState, ui: &mut egui::Ui, name: &str) {
    let mut jump = None;
    for (d, owner) in state.diags.iter().zip(&state.diag_blocks) {
        if owner.as_deref() != Some(name) {
            continue;
        }
        let tone = match d.severity {
            Severity::Error => Tone::Bad,
            Severity::Warning => Tone::Look,
        };
        ui.horizontal_wrapped(|ui| {
            if let Some(span) = &d.span {
                let (line, _) = line_col(&state.source, span.start);
                if ui.small_button(format!("line {line}")).clicked() {
                    jump = Some(span.start);
                }
            }
            tone.say(ui, &d.msg);
        });
    }
    if jump.is_some() {
        state.jump_to = jump;
    }
}

fn section(ui: &mut egui::Ui, title: &str, hint: &str) {
    ui.add_space(6.0);
    ui.strong(title).on_hover_text(hint);
}

fn inputs(state: &mut AppState, ui: &mut egui::Ui, view: &View, b: &BlockView) {
    section(ui, "Inputs", "What the block reads, and from where");
    let sources: Vec<String> = view
        .blocks
        .iter()
        .flat_map(|b| b.outputs.iter().map(|p| format!("{}.{}", b.name, p.name)))
        .collect();
    if !b.inputs.is_empty() {
        egui::Grid::new("block_inputs")
            .num_columns(5)
            .show(ui, |ui| {
                for title in ["name", "from", "unit", "relies on range", ""] {
                    ui.weak(title);
                }
                ui.end_row();
                for p in &b.inputs {
                    let path = format!("{}.{}", b.name, p.name);
                    port_name(state, ui, b, Side::Input, p);
                    source(state, ui, view, &path, &sources);
                    port_numbers(state, ui, b, Side::Input, p);
                    remove_port(state, ui, b, Side::Input, p);
                    ui.end_row();
                }
            });
    }
    if ui.button("Add input").clicked() {
        state.edit("", |e| e.add_port(&b.name, Side::Input));
    }
}

/// Chooses what feeds an input.
fn source(state: &mut AppState, ui: &mut egui::Ui, view: &View, path: &str, sources: &[String]) {
    const NOTHING: &str = "the scenario";
    let now = view.source_of(path);
    let mut chosen = now.unwrap_or(NOTHING).to_owned();
    let r = egui::ComboBox::from_id_salt(("source", path))
        .selected_text(chosen.clone())
        .width(110.0)
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut chosen, NOTHING.to_owned(), NOTHING);
            for s in sources {
                ui.selectable_value(&mut chosen, s.clone(), s);
            }
        });
    let _ = r.response.accessible_name(format!("source of {path}"));
    if Some(chosen.as_str()) == now || (now.is_none() && chosen == NOTHING) {
        return;
    }
    state.edit("", |e| {
        if chosen == NOTHING {
            e.disconnect(path);
            Ok(())
        } else {
            e.connect(&chosen, path)
        }
    });
}

fn outputs(state: &mut AppState, ui: &mut egui::Ui, b: &BlockView) {
    section(
        ui,
        "Outputs",
        "What the block gives. It sends its safe value when its inputs are outside what it \
         relies on.",
    );
    if !b.outputs.is_empty() {
        egui::Grid::new("block_outputs")
            .num_columns(5)
            .show(ui, |ui| {
                for title in ["name", "unit", "promises range", "safe", ""] {
                    ui.weak(title);
                }
                ui.end_row();
                for p in &b.outputs {
                    port_name(state, ui, b, Side::Output, p);
                    port_numbers(state, ui, b, Side::Output, p);
                    let label = format!("safe value of {}.{}", b.name, p.name);
                    if let Some(safe) = fields::number(ui, &label, p.safe, "none", 46.0) {
                        let new = PortView { safe, ..p.clone() };
                        state.edit("", |e| e.set_port(&b.name, Side::Output, &new));
                    }
                    remove_port(state, ui, b, Side::Output, p);
                    ui.end_row();
                }
            });
    }
    if ui.button("Add output").clicked() {
        state.edit("", |e| e.add_port(&b.name, Side::Output));
    }
}

fn port_name(state: &mut AppState, ui: &mut egui::Ui, b: &BlockView, side: Side, p: &PortView) {
    let label = format!("name of {}.{}", b.name, p.name);
    if let Some(new) = fields::word(ui, &label, &p.name, 90.0) {
        state.edit("", |e| e.rename_port(&b.name, side, &p.name, &new));
    }
}

/// The unit and the range of a port.
fn port_numbers(state: &mut AppState, ui: &mut egui::Ui, b: &BlockView, side: Side, p: &PortView) {
    let path = format!("{}.{}", b.name, p.name);
    if p.condition {
        ui.weak("yes or no");
        ui.label("");
        return;
    }
    if let Some(unit) = fields::word(ui, &format!("unit of {path}"), &p.unit, 60.0) {
        let new = PortView { unit, ..p.clone() };
        state.edit("", |e| e.set_port(&b.name, side, &new));
    }
    let range = ui.horizontal(|ui| fields::range(ui, &format!("range of {path}"), p.range));
    if let Some(range) = range.inner {
        let new = PortView { range, ..p.clone() };
        state.edit("", |e| e.set_port(&b.name, side, &new));
    }
}

fn remove_port(state: &mut AppState, ui: &mut egui::Ui, b: &BlockView, side: Side, p: &PortView) {
    ui.horizontal(|ui| {
        let mut condition = p.condition;
        if ui
            .checkbox(&mut condition, "yes/no")
            .on_hover_text("A condition and not a number")
            .changed()
        {
            let new = PortView {
                condition,
                range: None,
                unit: String::new(),
                ..p.clone()
            };
            state.edit("", |e| e.set_port(&b.name, side, &new));
        }
        let r = ui.small_button("×").on_hover_text("Remove");
        let r = r.accessible_name(format!("remove {}.{}", b.name, p.name));
        if r.clicked() {
            state.edit("", |e| e.remove_port(&b.name, side, &p.name));
        }
    });
}

fn params(state: &mut AppState, ui: &mut egui::Ui, b: &BlockView) {
    section(
        ui,
        "Parameters",
        "Numbers you tune. With a range, the proofs hold for every value in it.",
    );
    if !b.params.is_empty() {
        egui::Grid::new("block_params")
            .num_columns(5)
            .show(ui, |ui| {
                for title in ["name", "value", "unit", "may be tuned in", ""] {
                    ui.weak(title);
                }
                ui.end_row();
                for p in &b.params {
                    param(state, ui, b, p);
                    ui.end_row();
                }
            });
    }
    if ui.button("Add parameter").clicked() {
        state.edit("", |e| e.add_param(&b.name));
    }
}

fn param(state: &mut AppState, ui: &mut egui::Ui, b: &BlockView, p: &ParamView) {
    let path = format!("{}.{}", b.name, p.name);
    if let Some(new) = fields::word(ui, &format!("name of {path}"), &p.name, 90.0) {
        state.edit("", |e| e.rename_param(&b.name, &p.name, &new));
    }
    let mut new = None;
    if let Some(value) = fields::value(ui, &format!("value of {path}"), p.value, 70.0) {
        new = Some(ParamView { value, ..p.clone() });
    }
    if let Some(unit) = fields::word(ui, &format!("unit of {path}"), &p.unit, 60.0) {
        new = Some(ParamView { unit, ..p.clone() });
    }
    let range = ui.horizontal(|ui| fields::range(ui, &format!("range of {path}"), p.range));
    if let Some(range) = range.inner {
        new = Some(ParamView { range, ..p.clone() });
    }
    if let Some(new) = new {
        state.edit("", |e| e.set_param(&b.name, &new));
    }
    let r = ui.small_button("×").on_hover_text("Remove");
    if r.accessible_name(format!("remove {path}")).clicked() {
        state.edit("", |e| e.remove_param(&b.name, &p.name));
    }
}

fn equations(state: &mut AppState, ui: &mut egui::Ui, b: &BlockView) {
    section(
        ui,
        "Equations",
        "One to a line, in any order. `dt` is the sample time in seconds.",
    );
    let field = format!("equations of {}", b.name);
    let rows = b.equations.lines().count().max(4);
    if let Some(text) = fields::lines(ui, &field, &b.equations, rows) {
        state.edit(&field, |e| e.set_equations(&b.name, &text));
    }
    let mut put = None;
    let pieces: [(&str, &str, &str); 5] = [
        (
            "state",
            "state x = 0\n",
            "A value that is kept, and its start",
        ),
        ("next", "next x = x\n", "Its value at the next sample"),
        (
            "der",
            "der x = 0\n",
            "How fast it changes, in a continuous block",
        ),
        ("if", "if a > b then a else b", "A choice"),
        ("y =", "y = ", "An output, or a name for a part of one"),
    ];
    egui::CollapsingHeader::new("Insert")
        .id_salt("block_palette")
        .default_open(true)
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(3.0, 3.0);
                for (label, piece, help) in pieces {
                    if ui.small_button(label).on_hover_text(help).clicked() {
                        put = Some(piece.to_owned());
                    }
                }
                ui.separator();
                for row in &builtin::TABLE {
                    let r = ui.small_button(row.name);
                    let r = r.on_hover_text(format!("{}\n{}", row.usage, row.help));
                    if r.clicked() {
                        put = Some(row.usage.to_owned());
                    }
                }
            });
        });
    if let Some(piece) = put {
        let text = fields::put(ui, &field, &b.equations, &piece);
        state.edit("", |e| e.set_equations(&b.name, &text));
    }
}

fn contracts(state: &mut AppState, ui: &mut egui::Ui, b: &BlockView) {
    for (which, title, hint, now) in [
        (
            Contract::Requires,
            "Relies on",
            "Conditions on the inputs, one to a line. Outside them the block sends its safe values.",
            &b.requires,
        ),
        (
            Contract::Ensures,
            "Promises",
            "Conditions on the outputs, one to a line. Validate proves them or finds values that \
             break them.",
            &b.ensures,
        ),
        (
            Contract::Invariants,
            "Always true of its states",
            "Conditions that hold at the start and after every step. They help the proofs.",
            &b.invariants,
        ),
    ] {
        section(ui, title, hint);
        let field = format!("{} of {}", title.to_lowercase(), b.name);
        if let Some(lines) = fields::conditions(ui, &field, now) {
            state.edit(&field, |e| {
                e.set_contract(&b.name, which, &borrowed(&lines))
            });
        }
    }
}

fn functions(state: &mut AppState, ui: &mut egui::Ui, view: &View) {
    section(
        ui,
        "Functions of the model",
        "Your own, one to a line, for every block: wrap(a) = atan2(sin(a), cos(a))",
    );
    if let Some(lines) = fields::conditions(ui, "functions of the model", &view.functions) {
        state.edit("functions", |e| {
            e.set_functions(&borrowed(&lines));
            Ok(())
        });
    }
}
