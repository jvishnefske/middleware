//! Embedded example models, blank-model templates, and painter-drawn block
//! diagram thumbnails for the Project Hub.
//!
//! Adding another embedded example is a single entry in [`EXAMPLES`]. The
//! thumbnails are rendered directly from each model's parsed components and
//! connections with `egui`'s painter (boxes and directed lines) — no static
//! image assets and no raw TOML shown on the Hub.

use eframe::egui;

/// Primary engineering domain chosen when creating a new model or classifying
/// an example in the Project Hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelDomain {
    /// Feedback or feedforward control algorithms.
    ControlLogic,
    /// Discrete event-driven state tables and supervisory logic.
    StateMachine,
    /// Continuous or hybrid physical plant and closed-loop simulation.
    SystemPlantSimulation,
    /// Verification scenarios, sweeps, and hardware-in-the-loop testing.
    TestAndHil,
}

impl ModelDomain {
    /// Every domain option in display order.
    pub const ALL: &[Self] = &[
        Self::ControlLogic,
        Self::StateMachine,
        Self::SystemPlantSimulation,
        Self::TestAndHil,
    ];

    /// Plain-English label shown in the New Model dialog and example cards.
    pub const fn label(self) -> &'static str {
        match self {
            Self::ControlLogic => "Control Logic",
            Self::StateMachine => "State Machine",
            Self::SystemPlantSimulation => "System / Plant Simulation",
            Self::TestAndHil => "Test & HIL",
        }
    }
}

/// Generate a valid blank TOML model source for `name` and `domain`.
///
/// Always parses and lowers with zero errors and zero warnings.
pub fn blank_model_source(name: &str, domain: ModelDomain) -> String {
    let trimmed = name.trim();
    let effective = if trimmed.is_empty() {
        "untitled_model"
    } else {
        trimmed
    };
    let escaped = escape_toml_string(effective);
    format!(
        "# Primary domain: {}\nschema_version = 1\nname = \"{escaped}\"\ncomponents = []\n",
        domain.label()
    )
}

fn escape_toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// One embedded example model shown in the Project Hub's Examples gallery.
#[derive(Debug, Clone, Copy)]
pub struct ExampleModel {
    /// Stable identifier for widget IDs and lookup.
    pub id: &'static str,
    /// Engineer-friendly display title.
    pub title: &'static str,
    /// Primary engineering domain badge.
    pub domain: ModelDomain,
    /// Short plain-English description of what the model demonstrates.
    pub description: &'static str,
    /// Embedded model TOML source.
    pub source: &'static str,
}

/// Embedded reference examples. Add one entry here per new bundled model.
pub const EXAMPLES: &[ExampleModel] = &[
    ExampleModel {
        id: "robot",
        title: "Differential-Drive Mobile Robot",
        domain: ModelDomain::SystemPlantSimulation,
        description: "Two-wheel mobile robot with a closed-loop go-to-goal controller, four validation scenarios, and parameter sweeps.",
        source: include_str!("../../../models/robot.toml"),
    },
    ExampleModel {
        id: "thermostat",
        title: "HVAC Thermostat Controller",
        domain: ModelDomain::StateMachine,
        description: "Three-state heating and cooling controller with hysteresis thresholds and high/low temperature safety shutoffs.",
        source: include_str!("../../../models/thermostat.toml"),
    },
    ExampleModel {
        id: "speed_control",
        title: "Motor Speed Control",
        domain: ModelDomain::ControlLogic,
        description: "A PI speed controller and a DC motor, written in equations, with proofs that the voltage and the integrator stay in bounds.",
        source: include_str!("../../../models/speed_control.toml"),
    },
    ExampleModel {
        id: "heater",
        title: "Heater with a Hysteresis Switch",
        domain: ModelDomain::ControlLogic,
        description: "A switch with a memory of its own and a room that cools, written in equations.",
        source: include_str!("../../../models/heater.toml"),
    },
    ExampleModel {
        id: "robot_equations",
        title: "Mobile Robot in Equations",
        domain: ModelDomain::SystemPlantSimulation,
        description: "The differential-drive robot with its controller and its motion written out as equations.",
        source: include_str!("../../../models/robot_equations.toml"),
    },
];

/// A component box in a thumbnail block diagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagramNode {
    /// Component name drawn inside the box.
    pub name: String,
    /// Component kind used to pick a subtle accent color.
    pub kind: String,
}

/// Lightweight graph extracted from a parsed [`aluda_model::Model`] for
/// painting an example card's block-diagram thumbnail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiagramGraph {
    /// Components in declaration order.
    pub nodes: Vec<DiagramNode>,
    /// Deduplicated directed component-to-component edges `(src, dst)`.
    pub edges: Vec<(usize, usize)>,
}

impl DiagramGraph {
    /// Parse `source` and extract its components and inter-component edges.
    pub fn from_source(source: &str) -> Self {
        let (Some(model), _) = aluda_model::parse_with_diags(source) else {
            return Self::default();
        };
        Self::from_model(&model)
    }

    /// Build a diagram graph from an already-parsed [`aluda_model::Model`].
    pub fn from_model(model: &aluda_model::Model) -> Self {
        let nodes: Vec<DiagramNode> = model
            .components
            .iter()
            .map(|c| DiagramNode {
                name: c.name.clone(),
                kind: c.kind.clone(),
            })
            .collect();
        let mut edges: Vec<(usize, usize)> = Vec::new();
        for conn in &model.connections {
            let Some((src_name, _)) = conn.from.split_once('.') else {
                continue;
            };
            let Some((dst_name, _)) = conn.to.split_once('.') else {
                continue;
            };
            let src = nodes.iter().position(|n| n.name == src_name);
            let dst = nodes.iter().position(|n| n.name == dst_name);
            if let (Some(s), Some(d)) = (src, dst)
                && !edges.contains(&(s, d))
            {
                edges.push((s, d));
            }
        }
        Self { nodes, edges }
    }
}

/// Draw a compact block-diagram thumbnail for `graph` using `egui`'s painter.
pub fn draw_diagram_thumbnail(ui: &mut egui::Ui, graph: &DiagramGraph, size: egui::Vec2) {
    let (rect, _response) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter_at(rect);

    let bg = ui.visuals().extreme_bg_color;
    let border = ui.visuals().widgets.noninteractive.bg_stroke;
    painter.rect(rect, 6.0, bg, border, egui::StrokeKind::Inside);

    if graph.nodes.is_empty() {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Empty model",
            egui::FontId::proportional(11.0),
            ui.visuals().weak_text_color(),
        );
        return;
    }

    let boxes = layout_nodes(graph, rect.shrink2(egui::vec2(12.0, 14.0)));
    let edge_color = ui.visuals().text_color().gamma_multiply(0.65);

    for &(src, dst) in &graph.edges {
        if let (Some(&a), Some(&b)) = (boxes.get(src), boxes.get(dst)) {
            draw_edge(&painter, a, b, edge_color);
        }
    }

    for (node, &box_rect) in graph.nodes.iter().zip(&boxes) {
        draw_node_box(&painter, ui, node, box_rect);
    }
}

/// Assign each node a column based on non-feedback forward edges, then lay out
/// columns evenly left-to-right inside `area`.
fn layout_nodes(graph: &DiagramGraph, area: egui::Rect) -> Vec<egui::Rect> {
    let n = graph.nodes.len();
    let cols = assign_columns(graph);
    let max_col = cols.iter().copied().max().unwrap_or(0);
    let n_cols = max_col + 1;

    let mut per_col: Vec<Vec<usize>> = vec![Vec::new(); n_cols];
    for (idx, &col) in cols.iter().enumerate() {
        per_col[col].push(idx);
    }

    let col_w = area.width() / n_cols as f32;
    let mut rects = vec![egui::Rect::NOTHING; n];

    for (col_idx, members) in per_col.iter().enumerate() {
        let rows = members.len().max(1);
        let row_h = area.height() / rows as f32;
        let box_w = (col_w - 16.0).clamp(44.0, 96.0);
        let box_h = (row_h - 10.0).clamp(22.0, 34.0);
        let cx = area.left() + col_w * (col_idx as f32 + 0.5);

        for (row_idx, &node_idx) in members.iter().enumerate() {
            let cy = area.top() + row_h * (row_idx as f32 + 0.5);
            rects[node_idx] =
                egui::Rect::from_center_size(egui::pos2(cx, cy), egui::vec2(box_w, box_h));
        }
    }
    rects
}

/// Compute a left-to-right column index for every node, ignoring edges back
/// into `"plant"` blocks so feedback loops stay clean.
fn assign_columns(graph: &DiagramGraph) -> Vec<usize> {
    let n = graph.nodes.len();
    let mut cols = vec![0usize; n];
    for _ in 0..n {
        let mut changed = false;
        for &(src, dst) in &graph.edges {
            if src == dst || graph.nodes[dst].kind == "plant" {
                continue;
            }
            let target = cols[src] + 1;
            if target > cols[dst] {
                cols[dst] = target;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // If all nodes landed in column 0 (e.g. disconnected components), spread
    // them horizontally instead of stacking them all in one column.
    if n > 1 && cols.iter().all(|&c| c == 0) {
        return (0..n).collect();
    }
    cols
}

fn draw_edge(painter: &egui::Painter, from: egui::Rect, to: egui::Rect, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.4, color);
    if from.center().x < to.center().x - 4.0 {
        let start = egui::pos2(from.right(), from.center().y);
        let end = egui::pos2(to.left(), to.center().y);
        painter.line_segment([start, end], stroke);
        draw_arrowhead(painter, start, end, color);
    } else {
        // Feedback or reverse edge: arch cleanly below the boxes.
        let start = egui::pos2(from.center().x, from.bottom());
        let end = egui::pos2(to.center().x, to.bottom());
        let drop_y = from.bottom().max(to.bottom()) + 12.0;
        let mid1 = egui::pos2(start.x, drop_y);
        let mid2 = egui::pos2(end.x, drop_y);
        painter.line_segment([start, mid1], stroke);
        painter.line_segment([mid1, mid2], stroke);
        painter.line_segment([mid2, end], stroke);
        draw_arrowhead(painter, mid2, end, color);
    }
}

fn draw_arrowhead(
    painter: &egui::Painter,
    from: egui::Pos2,
    tip: egui::Pos2,
    color: egui::Color32,
) {
    let dir = (tip - from).normalized();
    if dir.length_sq() < 0.5 {
        return;
    }
    let perp = egui::vec2(-dir.y, dir.x);
    let p1 = tip - dir * 5.0 + perp * 3.0;
    let p2 = tip - dir * 5.0 - perp * 3.0;
    painter.add(egui::Shape::convex_polygon(
        vec![tip, p1, p2],
        color,
        egui::Stroke::NONE,
    ));
}

fn draw_node_box(painter: &egui::Painter, ui: &egui::Ui, node: &DiagramNode, rect: egui::Rect) {
    let accent = kind_color(&node.kind);
    let fill = accent.gamma_multiply(0.22);
    painter.rect(
        rect,
        4.0,
        fill,
        egui::Stroke::new(1.2, accent),
        egui::StrokeKind::Inside,
    );
    let label = truncate_label(&node.name, 11);
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(10.5),
        ui.visuals().strong_text_color(),
    );
}

fn kind_color(kind: &str) -> egui::Color32 {
    match kind {
        "plant" => egui::Color32::from_rgb(0x4e, 0xa8, 0xde),
        "controller" => egui::Color32::from_rgb(0x52, 0xb7, 0x88),
        "source" => egui::Color32::from_rgb(0xe9, 0xc4, 0x6a),
        "discriminator" => egui::Color32::from_rgb(0xb5, 0x83, 0x8d),
        _ => egui::Color32::from_rgb(0x8d, 0x99, 0xae),
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_owned();
    }
    let prefix: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn blank_models_parse_and_lower_without_diags() {
        for &domain in ModelDomain::ALL {
            for name in ["brake_ctrl", "My Model \"v1\"", "   "] {
                let src = blank_model_source(name, domain);
                let (model, diags) = aluda_model::parse_with_diags(&src);
                assert!(diags.is_empty(), "unexpected diags for {name}: {diags:?}");
                let model = model.expect("blank model must parse");
                assert!(model.components.is_empty());
                assert!(aluda_ir::lower(&model).is_ok());
            }
        }
    }

    #[test]
    fn embedded_examples_parse_and_produce_diagram_graphs() {
        assert!(EXAMPLES.len() >= 2);
        for ex in EXAMPLES {
            let (model, diags) = aluda_model::parse_with_diags(ex.source);
            assert!(
                !diags
                    .iter()
                    .any(|d| d.severity == aluda_model::Severity::Error),
                "example `{}` has error diags: {diags:?}",
                ex.id
            );
            let model = model.expect("example must parse");
            assert!(aluda_ir::lower(&model).is_ok());

            let graph = DiagramGraph::from_model(&model);
            assert!(
                !graph.nodes.is_empty(),
                "example `{}` must have nodes",
                ex.id
            );
            assert!(
                !graph.edges.is_empty(),
                "example `{}` must have edges",
                ex.id
            );
        }
    }
}
