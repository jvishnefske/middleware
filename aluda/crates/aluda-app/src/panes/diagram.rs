//! Diagram pane: the model as blocks and wires, and the place to draw it.
//!
//! Drag a block to move it, an output onto an input to connect them, the
//! background to look elsewhere; scroll to move, pinch or Ctrl+scroll to
//! zoom. A click on a block opens it in the Block pane. Everything here
//! can also be done without a pointer: blocks and ports take focus and a
//! press of Enter, and the Block pane connects inputs by name.
//!
//! A block is where the file says (`at`), or where [`arrange`] puts it
//! until it is moved.

use std::collections::HashMap;

use aluda_edit::{BlockView, Side, Starter, View};
use eframe::egui::{self, Pos2, Rect, Vec2, pos2, vec2};

use super::Pane;
use super::fields::Tone;
use crate::check::Standing;
use crate::state::AppState;

const WIDTH: f32 = 150.0;
const HEADER: f32 = 26.0;
const ROW: f32 = 18.0;
/// Room between two columns and between two blocks, for the wires.
const GAP: Vec2 = vec2(90.0, 40.0);

/// What the pane keeps between frames.
#[derive(Debug, Clone)]
pub struct DiagramState {
    /// Where the model's (0, 0) is, from the pane's corner.
    pan: Vec2,
    zoom: f32,
    /// Keep all of the model in sight, until the view or a block is moved
    /// by hand.
    pub fit: bool,
    /// The block being dragged, and how far.
    moving: Option<(String, Vec2)>,
    /// The output a wire is being drawn from.
    wiring: Option<String>,
}

impl Default for DiagramState {
    fn default() -> Self {
        Self {
            pan: Vec2::ZERO,
            zoom: 1.0,
            fit: true,
            moving: None,
            wiring: None,
        }
    }
}

/// What was done to the diagram in a frame.
enum Act {
    Open(String),
    Place(String, Pos2),
    Connect(String, String),
    Disconnect(String),
    Remove(String),
}

fn height(b: &BlockView) -> f32 {
    HEADER + ROW * b.inputs.len().max(b.outputs.len()).max(1) as f32 + 6.0
}

/// Where each block is drawn: as the file says, or in columns from what
/// gives to what takes, loops aside.
#[must_use]
pub fn arrange(view: &View) -> Vec<Pos2> {
    let index: HashMap<&str, usize> = (view.blocks.iter().enumerate())
        .map(|(i, b)| (b.name.as_str(), i))
        .collect();
    let owner = |path: &str| {
        let name = path.split_once('.').map_or(path, |(c, _)| c);
        index.get(name).copied()
    };
    let n = view.blocks.len();
    let mut next = vec![Vec::new(); n];
    for w in &view.wires {
        if let (Some(from), Some(to)) = (owner(&w.from), owner(&w.to)) {
            next[from].push(to);
        }
    }
    let fed: Vec<bool> = (0..n)
        .map(|i| next.iter().any(|to| to.contains(&i)))
        .collect();
    let mut column = vec![0; n];
    let mut on_path = vec![false; n];
    // What nothing feeds comes first, then what is only part of loops.
    for first in (0..n)
        .filter(|i| !fed[*i])
        .chain((0..n).filter(|i| fed[*i]))
    {
        if !fed[first] || column[first] == 0 {
            walk(first, column[first], &next, &mut column, &mut on_path);
        }
    }
    let mut below: HashMap<usize, f32> = HashMap::new();
    let place = |(b, column): (&BlockView, &usize)| {
        let y = below.entry(*column).or_insert(0.0);
        let at = pos2(*column as f32 * (WIDTH + GAP.x), *y);
        *y += height(b) + GAP.y;
        b.at.map_or(at, |(x, y)| pos2(x as f32, y as f32))
    };
    view.blocks.iter().zip(&column).map(place).collect()
}

/// Puts `at` and everything after it in a column at least as far right.
fn walk(at: usize, column: usize, next: &[Vec<usize>], columns: &mut [usize], path: &mut [bool]) {
    if path[at] || column >= next.len() {
        return;
    }
    path[at] = true;
    columns[at] = columns[at].max(column);
    for &to in &next[at] {
        if columns[to] <= column {
            walk(to, column + 1, next, columns, path);
        }
    }
    path[at] = false;
}

pub fn ui(state: &mut AppState, ui: &mut egui::Ui) {
    toolbar(state, ui);
    if let Some(why) = state.refused.clone() {
        ui.horizontal(|ui| {
            Tone::Look.say(ui, why);
            if ui.small_button("Dismiss").clicked() {
                state.refused = None;
            }
        });
    }
    let Some(view) = state.view.clone() else {
        Tone::Bad.say(
            ui,
            "The file is not readable as it is. View > Advanced: Code Preview shows where.",
        );
        return;
    };
    let size = ui.available_size().max(vec2(64.0, 64.0));
    let (area, back) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
    if view.blocks.is_empty() {
        ui.painter_at(area).text(
            area.center(),
            egui::Align2::CENTER_CENTER,
            "Nothing here yet. Add a block above to start.",
            egui::FontId::proportional(15.0),
            ui.visuals().weak_text_color(),
        );
        return;
    }
    let mut d = core::mem::take(&mut state.diagram);
    look_around(ui, area, &back, &mut d);
    let act = draw(state, ui, &view, area, &mut d);
    if back.clicked() {
        d.wiring = None;
    }
    state.diagram = d;
    match act {
        Some(Act::Open(name)) => {
            state.block = Some(name);
            state.reveal = Some(Pane::Block);
        }
        Some(Act::Place(name, at)) => {
            let at = (f64::from(at.x.round()), f64::from(at.y.round()));
            state.edit("", |e| e.place(&name, at));
        }
        Some(Act::Connect(from, to)) => {
            state.edit("", |e| e.connect(&from, &to));
        }
        Some(Act::Disconnect(to)) => {
            state.edit("", |e| {
                e.disconnect(&to);
                Ok(())
            });
        }
        Some(Act::Remove(name)) => {
            state.edit("", |e| e.remove_block(&name));
        }
        None => {}
    }
}

fn toolbar(state: &mut AppState, ui: &mut egui::Ui) {
    ui.horizontal_wrapped(|ui| {
        for (label, starter, hint) in [
            (
                "Add controller",
                Starter::Controller,
                "Runs on a node at a sample time",
            ),
            ("Add plant", Starter::Plant, "Part of the world, continuous"),
            ("Add source", Starter::Source, "A value each scenario sets"),
        ] {
            if ui.button(label).on_hover_text(hint).clicked() {
                // In a diagram that was arranged by hand, next to the rest.
                let placed = state.view.as_ref().and_then(right_of_all);
                let name = state.edit("", |e| Ok(e.add_block(starter, placed)));
                state.block = name;
                state.reveal = Some(Pane::Block);
                state.diagram.fit = true;
            }
        }
        ui.separator();
        ui.add_enabled_ui(state.can_undo(), |ui| {
            if ui.button("Undo").clicked() {
                state.undo();
            }
        });
        ui.add_enabled_ui(state.can_redo(), |ui| {
            if ui.button("Redo").clicked() {
                state.redo();
            }
        });
        if ui.button("Show all").clicked() {
            state.diagram.fit = true;
        }
        if let Some(from) = state.diagram.wiring.clone() {
            ui.separator();
            Tone::Look.say(ui, format!("click the input that `{from}` goes to"));
            if ui.small_button("Cancel wire").clicked() {
                state.diagram.wiring = None;
            }
        }
    });
}

/// A free place for a new block, when the file places blocks at all.
fn right_of_all(view: &View) -> Option<(f64, f64)> {
    view.blocks.iter().find(|b| b.at.is_some())?;
    let places = arrange(view);
    let right = places.iter().map(|p| p.x).fold(f32::MIN, f32::max);
    let top = places.iter().map(|p| p.y).fold(f32::MAX, f32::min);
    Some((f64::from(right + WIDTH + GAP.x), f64::from(top)))
}

fn look_around(ui: &egui::Ui, area: Rect, back: &egui::Response, d: &mut DiagramState) {
    if back.dragged() {
        d.pan += back.drag_delta();
        d.fit = false;
    }
    if !back.contains_pointer() {
        return;
    }
    let scrolled = ui.input(|i| i.smooth_scroll_delta());
    if scrolled != Vec2::ZERO {
        d.pan += scrolled;
        d.fit = false;
    }
    let zoom = ui.input(egui::InputState::zoom_delta);
    // `hover_pos` of the background is nothing while the pointer is on a
    // block.
    if let Some(at) = ui.input(|i| i.pointer.hover_pos())
        && (zoom - 1.0).abs() > f32::EPSILON
    {
        let new = (d.zoom * zoom).clamp(0.2, 3.0);
        // What is under the pointer stays there.
        let from_corner = at - area.min;
        d.pan = from_corner - (from_corner - d.pan) * (new / d.zoom);
        d.zoom = new;
        d.fit = false;
    }
}

/// The model's coordinates on the screen.
#[derive(Clone, Copy)]
struct Lens {
    corner: Pos2,
    zoom: f32,
}

impl Lens {
    fn rect(self, at: Pos2, size: Vec2) -> Rect {
        Rect::from_min_size(self.corner + at.to_vec2() * self.zoom, size * self.zoom)
    }
}

/// One port on the screen.
struct Spot {
    path: String,
    side: Side,
    at: Pos2,
}

fn draw(
    state: &AppState,
    ui: &mut egui::Ui,
    view: &View,
    area: Rect,
    d: &mut DiagramState,
) -> Option<Act> {
    let mut places = arrange(view);
    if d.fit {
        fit(view, &places, area, d);
    }
    if let Some((name, by)) = &d.moving
        && let Some(i) = view.blocks.iter().position(|b| b.name == *name)
    {
        places[i] += *by;
    }
    let lens = Lens {
        corner: area.min + d.pan,
        zoom: d.zoom,
    };
    let painter = ui.painter_at(area);
    let spots = spots(view, &places, lens);
    let find = |path: &str, side: Side| {
        let spot = spots.iter().find(|s| s.side == side && s.path == path);
        spot.map(|s| s.at)
    };
    let line = ui.visuals().text_color().gamma_multiply(0.7);
    let thin = egui::Stroke::new(1.6 * d.zoom.max(0.5), line);
    let floor = |path: &str| {
        let name = path.split_once('.').map_or(path, |(c, _)| c);
        let mut all = view.blocks.iter().zip(&places);
        let found = all.find(|(b, _)| b.name == name);
        found.map_or(0.0, |(b, at)| at.y + height(b))
    };
    let mut back = 0.0;
    for w in &view.wires {
        let (Some(a), Some(b)) = (find(&w.from, Side::Output), find(&w.to, Side::Input)) else {
            continue;
        };
        if b.x > a.x {
            wire(&painter, a, b, thin);
        } else {
            // A loop goes round below the blocks, each at its own depth.
            back += 1.0;
            let below = floor(&w.from).max(floor(&w.to)) + 6.0 + 9.0 * back;
            let below = lens.rect(pos2(0.0, below), Vec2::ZERO).min.y;
            around(&painter, a, b, (below, (10.0 + 5.0 * back) * d.zoom), thin);
        }
    }
    let mut act = None;
    for (i, (b, at)) in view.blocks.iter().zip(&places).enumerate() {
        let rect = lens.rect(*at, vec2(WIDTH, height(b)));
        let done = block(state, ui, b, rect, (area, i), d);
        act = done.or(act);
    }
    let done = ports(ui, view, &spots, (area, lens), d);
    if let Some(from) = d.wiring.as_ref().and_then(|p| find(p, Side::Output))
        && let Some(to) = ui.input(|i| i.pointer.hover_pos())
    {
        wire(
            &painter,
            from,
            to,
            egui::Stroke::new(1.6, Tone::Look.on(ui)),
        );
    }
    done.or(act)
}

/// Looks at all of the model.
fn fit(view: &View, places: &[Pos2], area: Rect, d: &mut DiagramState) {
    let all = view.blocks.iter().zip(places);
    let all = all.fold(Rect::NOTHING, |all, (b, at)| {
        all.union(Rect::from_min_size(*at, vec2(WIDTH, height(b))))
    });
    let room = (area.size() - vec2(40.0, 40.0)).max(vec2(40.0, 40.0));
    let zoom = (room.x / all.width()).min(room.y / all.height());
    d.zoom = zoom.clamp(0.2, 1.25);
    d.pan = area.size() / 2.0 - all.center().to_vec2() * d.zoom;
}

fn spots(view: &View, places: &[Pos2], lens: Lens) -> Vec<Spot> {
    let mut out = Vec::new();
    for (b, at) in view.blocks.iter().zip(places) {
        for (side, ports, x) in [
            (Side::Input, &b.inputs, 0.0),
            (Side::Output, &b.outputs, WIDTH),
        ] {
            for (row, p) in ports.iter().enumerate() {
                let y = HEADER + ROW * (row as f32 + 0.5);
                let spot = lens.rect(*at + vec2(x, y), Vec2::ZERO);
                out.push(Spot {
                    path: format!("{}.{}", b.name, p.name),
                    side,
                    at: spot.min,
                });
            }
        }
    }
    out
}

fn wire(painter: &egui::Painter, from: Pos2, to: Pos2, stroke: egui::Stroke) {
    let reach = ((to.x - from.x).abs() / 2.0).clamp(24.0, 120.0);
    let bend = vec2(reach, 0.0);
    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
        [from, from + bend, to - bend, to],
        false,
        egui::Color32::TRANSPARENT,
        stroke,
    ));
    arrow(painter, to, stroke);
}

/// A wire back: out, down to `below`, along, up and in.
fn around(
    painter: &egui::Painter,
    from: Pos2,
    to: Pos2,
    (below, out): (f32, f32),
    stroke: egui::Stroke,
) {
    let path = [
        from,
        pos2(from.x + out, from.y),
        pos2(from.x + out, below),
        pos2(to.x - out, below),
        pos2(to.x - out, to.y),
        to,
    ];
    painter.line(path.to_vec(), stroke);
    arrow(painter, to, stroke);
}

fn arrow(painter: &egui::Painter, to: Pos2, stroke: egui::Stroke) {
    let size = 3.0 + 2.0 * stroke.width;
    painter.add(egui::Shape::convex_polygon(
        vec![
            to,
            to + vec2(-size, -size * 0.6),
            to + vec2(-size, size * 0.6),
        ],
        stroke.color,
        egui::Stroke::NONE,
    ));
}

/// What is known about a block: broken, proved, or nothing yet.
fn mark(state: &AppState, index: usize, b: &BlockView) -> Option<(Tone, &'static str)> {
    if state.is_faulty(&b.name) {
        return Some((Tone::Bad, "has errors, see Issues"));
    }
    if matches!(Standing::of(state), Standing::Outdated) {
        return None;
    }
    let findings = state.check.proofs.get(index)?.as_ref()?;
    let broken = |f: &aluda_verify::Finding| matches!(f.verdict, aluda_verify::Verdict::Fails(_));
    if findings.iter().any(broken) {
        Some((Tone::Bad, "a promise can be broken, see Validate"))
    } else if findings.iter().all(|f| f.verdict.is_settled()) {
        Some((Tone::Good, "every promise is settled"))
    } else {
        Some((Tone::Look, "a promise is not settled, see Validate"))
    }
}

/// Draws one block and says what was done to it.
fn block(
    state: &AppState,
    ui: &mut egui::Ui,
    b: &BlockView,
    rect: Rect,
    (area, index): (Rect, usize),
    d: &mut DiagramState,
) -> Option<Act> {
    let visible = rect.intersect(area);
    let id = egui::Id::unique(("diagram block", index));
    let r = ui.interact(visible, id, egui::Sense::click_and_drag());
    let open = state.block.as_deref() == Some(b.name.as_str());
    r.widget_info(|| {
        let name = format!("block {}", b.name);
        egui::WidgetInfo::selected(egui::Role::Button, true, open, name)
    });
    let painter = ui.painter_at(area);
    let accent = match b.kind.as_str() {
        "plant" => egui::Color32::from_rgb(0x4f, 0x9d, 0x69),
        "source" => egui::Color32::from_rgb(0xb0, 0x7d, 0x2e),
        _ if b.sample_ms.is_some() => egui::Color32::from_rgb(0x3f, 0x7f, 0xc4),
        _ => egui::Color32::from_rgb(0x80, 0x80, 0x90),
    };
    let v = ui.visuals();
    let edge = if open {
        egui::Stroke::new(2.0, v.selection.stroke.color)
    } else if r.hovered() || r.has_focus() {
        v.widgets.hovered.bg_stroke
    } else {
        v.widgets.noninteractive.bg_stroke
    };
    let round = 5.0 * d.zoom;
    painter.rect(
        rect,
        round,
        v.extreme_bg_color,
        edge,
        egui::StrokeKind::Outside,
    );
    let header = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER * d.zoom));
    painter.rect_filled(header, round, accent.gamma_multiply(0.55));
    let font = |size: f32| egui::FontId::proportional(size * d.zoom);
    painter.text(
        header.left_center() + vec2(8.0 * d.zoom, 0.0),
        egui::Align2::LEFT_CENTER,
        &b.name,
        font(13.0),
        v.strong_text_color(),
    );
    let mut corner = header.right_center() - vec2(8.0 * d.zoom, 0.0);
    let known = mark(state, index, b);
    if let Some((tone, _)) = known {
        painter.circle_filled(corner - vec2(3.0 * d.zoom, 0.0), 4.0 * d.zoom, tone.on(ui));
        corner.x -= 14.0 * d.zoom;
    }
    if let Some(ms) = b.sample_ms {
        painter.text(
            corner,
            egui::Align2::RIGHT_CENTER,
            format!("{ms} ms"),
            font(10.0),
            v.text_color(),
        );
    }
    if let Some((_, why)) = known {
        let _ = r.clone().on_hover_text(why);
    }

    if r.dragged() {
        let by = r.drag_delta() / d.zoom;
        let moving = d.moving.get_or_insert_with(|| (b.name.clone(), Vec2::ZERO));
        moving.1 += by;
        d.fit = false;
    }
    let mut act = None;
    if r.drag_stopped()
        && let Some((name, _)) = d.moving.take()
    {
        let at = (rect.min - area.min - d.pan) / d.zoom;
        act = Some(Act::Place(name, at.to_pos2()));
    }
    if r.clicked() {
        act = Some(Act::Open(b.name.clone()));
    }
    r.context_menu(|ui| {
        if ui.button("Open").clicked() {
            act = Some(Act::Open(b.name.clone()));
            ui.close();
        }
        if ui.button("Delete block").clicked() {
            act = Some(Act::Remove(b.name.clone()));
            ui.close();
        }
    });
    act
}

/// Draws the ports and says what was connected.
fn ports(
    ui: &mut egui::Ui,
    view: &View,
    spots: &[Spot],
    (area, lens): (Rect, Lens),
    d: &mut DiagramState,
) -> Option<Act> {
    let mut act = None;
    let mut dropped = None;
    for (i, s) in spots.iter().enumerate() {
        let size = Vec2::splat((14.0 * lens.zoom).max(10.0));
        let hit = Rect::from_center_size(s.at, size).intersect(area);
        let id = egui::Id::unique(("diagram port", i));
        let r = ui.interact(hit, id, egui::Sense::click_and_drag());
        let fed = view.source_of(&s.path).is_some();
        r.widget_info(|| {
            let side = match s.side {
                Side::Output => "output",
                Side::Input => "input",
            };
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{side} {}", s.path))
        });
        draw_port(ui, area, s, &r, fed, lens.zoom);
        match s.side {
            Side::Output => dropped = pull(&r, s, d).or(dropped),
            Side::Input => act = attach(&r, s, fed, d).or(act),
        }
    }
    if let (Some(from), Some(at)) = (dropped, ui.input(|i| i.pointer.interact_pos())) {
        act = let_go(spots, from, at, lens.zoom, d).or(act);
    }
    act
}

/// A port is a dot with its name, or a ring for an input that nothing
/// feeds.
fn draw_port(ui: &egui::Ui, area: Rect, s: &Spot, r: &egui::Response, fed: bool, zoom: f32) {
    let painter = ui.painter_at(area);
    let text = ui.visuals().text_color();
    let chosen = r.hovered() || r.has_focus();
    let radius = zoom * if chosen { 6.0 } else { 4.0 };
    if s.side == Side::Input && !fed {
        let ring = egui::Stroke::new(1.5, text);
        painter.circle(s.at, radius, ui.visuals().extreme_bg_color, ring);
    } else {
        painter.circle_filled(s.at, radius, text);
    }
    let (align, side) = match s.side {
        Side::Output => (egui::Align2::RIGHT_CENTER, -8.0),
        Side::Input => (egui::Align2::LEFT_CENTER, 8.0),
    };
    painter.text(
        s.at + vec2(side * zoom, 0.0),
        align,
        s.path.split_once('.').map_or("", |(_, port)| port),
        egui::FontId::proportional(11.0 * zoom),
        text,
    );
}

/// Starts a wire at an output, and gives the output of one that was just
/// dropped.
fn pull(r: &egui::Response, s: &Spot, d: &mut DiagramState) -> Option<String> {
    if r.clicked() || r.drag_started() {
        d.wiring = Some(s.path.clone());
    }
    if r.drag_stopped() {
        d.wiring.take()
    } else {
        None
    }
}

/// Ends a wire at an input that is clicked, and offers to take off the one
/// that is there.
fn attach(r: &egui::Response, s: &Spot, fed: bool, d: &mut DiagramState) -> Option<Act> {
    let mut act = None;
    if r.clicked()
        && let Some(from) = d.wiring.take()
    {
        act = Some(Act::Connect(from, s.path.clone()));
    }
    r.context_menu(|ui| {
        ui.add_enabled_ui(fed, |ui| {
            if ui.button("Disconnect").clicked() {
                act = Some(Act::Disconnect(s.path.clone()));
                ui.close();
            }
        });
    });
    act
}

/// A wire from the output `from` was dropped at `at`.
fn let_go(spots: &[Spot], from: String, at: Pos2, zoom: f32, d: &mut DiagramState) -> Option<Act> {
    let reach = 14.0 * zoom.max(1.0);
    let near = |s: &&Spot| s.at.distance(at) < reach;
    let mut inputs = spots.iter().filter(|s| s.side == Side::Input);
    if let Some(to) = inputs.find(near) {
        return Some(Act::Connect(from, to.path.clone()));
    }
    // Let go where it started: a click, which keeps the wire.
    let mut outputs = spots.iter().filter(|s| s.side == Side::Output);
    if outputs.any(|s| s.path == from && near(&s)) {
        d.wiring = Some(from);
    }
    None
}
