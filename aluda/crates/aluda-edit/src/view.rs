//! What a model file holds, read leniently: a file with a mistake in one
//! place still shows everything else, so it can be edited out of it.

use toml_edit::{ImDocument, Item, TableLike, Value};

use crate::rows::tables;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct View {
    pub name: String,
    pub functions: Vec<String>,
    pub blocks: Vec<BlockView>,
    pub wires: Vec<WireView>,
    pub scenarios: Vec<ScenarioView>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BlockView {
    pub name: String,
    pub kind: String,
    /// Where the file places the block.
    pub at: Option<(f64, f64)>,
    pub sample_ms: Option<i64>,
    pub inputs: Vec<PortView>,
    pub outputs: Vec<PortView>,
    pub params: Vec<ParamView>,
    pub equations: String,
    pub requires: Vec<String>,
    pub ensures: Vec<String>,
    pub invariants: Vec<String>,
    /// It has a state machine, which is edited as text.
    pub machine: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PortView {
    pub name: String,
    pub unit: String,
    pub range: Option<(f64, f64)>,
    pub safe: Option<f64>,
    /// A condition and not a number.
    pub condition: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ParamView {
    pub name: String,
    pub value: f64,
    pub unit: String,
    pub range: Option<(f64, f64)>,
}

/// `from` and `to` as `component.port`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WireView {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ScenarioView {
    pub name: String,
    pub t_end_s: f64,
    /// `component.port` and its value.
    pub inputs: Vec<(String, f64)>,
    /// `component.param` and its value.
    pub overrides: Vec<(String, f64)>,
    pub expect: Vec<String>,
}

impl View {
    pub(crate) fn read(root: &dyn TableLike) -> Self {
        Self {
            name: string(root, "name"),
            functions: strings(root, "functions"),
            blocks: each(root, "components", block),
            wires: each(root, "connections", |t| WireView {
                from: string(t, "from"),
                to: string(t, "to"),
            }),
            scenarios: each(root, "scenarios", scenario),
        }
    }

    #[must_use]
    pub fn block(&self, name: &str) -> Option<&BlockView> {
        self.blocks.iter().find(|b| b.name == name)
    }

    /// What feeds an input, as `component.port`.
    #[must_use]
    pub fn source_of(&self, to: &str) -> Option<&str> {
        self.wires
            .iter()
            .find(|w| w.to == to)
            .map(|w| w.from.as_str())
    }
}

/// The name of the component whose definition holds this byte of a model
/// file, or nothing when the byte is elsewhere.
#[must_use]
pub fn block_at(source: &str, byte: usize) -> Option<String> {
    let doc = ImDocument::parse(source).ok()?;
    let inside = |t: &dyn TableLike, whole: Option<core::ops::Range<usize>>| {
        let own = whole.is_some_and(|s| s.contains(&byte));
        own || t.iter().any(|(_, item)| holds(item, byte))
    };
    match doc.get("components")? {
        Item::ArrayOfTables(list) => list
            .iter()
            .find(|t| inside(*t, t.span()))
            .map(|t| string(t, "name")),
        Item::Value(Value::Array(list)) => list
            .iter()
            .filter_map(|v| v.as_inline_table())
            .find(|t| inside(*t, t.span()))
            .map(|t| string(t, "name")),
        _ => None,
    }
}

fn holds(item: &Item, byte: usize) -> bool {
    let own = item.span().is_some_and(|s| s.contains(&byte));
    own || match item {
        Item::Table(t) => t.iter().any(|(_, i)| holds(i, byte)),
        Item::ArrayOfTables(list) => {
            let mut all = list.iter();
            all.any(|t| {
                t.span().is_some_and(|s| s.contains(&byte)) || t.iter().any(|(_, i)| holds(i, byte))
            })
        }
        _ => false,
    }
}

fn each<T>(t: &dyn TableLike, key: &str, read: impl Fn(&dyn TableLike) -> T) -> Vec<T> {
    tables(t.get(key)).into_iter().map(read).collect()
}

fn string(t: &dyn TableLike, key: &str) -> String {
    let text = t.get(key).and_then(Item::as_str);
    text.unwrap_or_default().to_owned()
}

fn strings(t: &dyn TableLike, key: &str) -> Vec<String> {
    let list = t.get(key).and_then(Item::as_array);
    let texts = list.into_iter().flatten().filter_map(Value::as_str);
    texts.map(str::to_owned).collect()
}

fn number(item: &Item) -> Option<f64> {
    let whole = item.as_integer().map(|i| i as f64);
    let condition = item.as_bool().map(|b| if b { 1.0 } else { 0.0 });
    item.as_float().or(whole).or(condition)
}

fn pair(item: Option<&Item>) -> Option<(f64, f64)> {
    let list = item?.as_array()?;
    let mut numbers = list.iter().map(|v| number(&Item::Value(v.clone())));
    match (numbers.next(), numbers.next(), numbers.next()) {
        (Some(Some(a)), Some(Some(b)), None) => Some((a, b)),
        _ => None,
    }
}

fn port(t: &dyn TableLike) -> PortView {
    PortView {
        name: string(t, "name"),
        unit: string(t, "unit"),
        range: pair(t.get("range")),
        safe: t.get("safe").and_then(number),
        condition: string(t, "type") == "bool",
    }
}

fn param(t: &dyn TableLike) -> ParamView {
    ParamView {
        name: string(t, "name"),
        value: t.get("value").and_then(number).unwrap_or(0.0),
        unit: string(t, "unit"),
        range: pair(t.get("range")),
    }
}

/// Parameters in the list form or the compact `{ name = value }` form.
fn params(t: &dyn TableLike) -> Vec<ParamView> {
    let compact = t.get("params").and_then(Item::as_table_like);
    match compact {
        Some(compact) => compact
            .iter()
            .map(|(name, value)| ParamView {
                name: name.to_owned(),
                value: number(value).unwrap_or(0.0),
                ..ParamView::default()
            })
            .collect(),
        None => each(t, "params", param),
    }
}

fn block(t: &dyn TableLike) -> BlockView {
    let equations = string(t, "equations");
    BlockView {
        name: string(t, "name"),
        kind: string(t, "kind"),
        at: pair(t.get("at")),
        sample_ms: t.get("sample_ms").and_then(Item::as_integer),
        inputs: each(t, "inputs", port),
        outputs: each(t, "outputs", port),
        params: params(t),
        equations: equations
            .strip_suffix('\n')
            .unwrap_or(&equations)
            .to_owned(),
        requires: strings(t, "requires"),
        ensures: strings(t, "ensures"),
        invariants: strings(t, "invariants"),
        machine: t.contains_key("state_machine"),
    }
}

/// What a scenario puts on ports, as `component.port` and its value.
pub(crate) fn inputs(t: &dyn TableLike) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    let parts = t.get("inputs").and_then(Item::as_table_like);
    for (component, ports) in parts.into_iter().flat_map(TableLike::iter) {
        let ports = ports.as_table_like().into_iter().flat_map(TableLike::iter);
        for (port, value) in ports {
            let value = number(value).unwrap_or(0.0);
            out.push((format!("{component}.{port}"), value));
        }
    }
    out
}

fn scenario(t: &dyn TableLike) -> ScenarioView {
    ScenarioView {
        name: string(t, "name"),
        t_end_s: t.get("t_end_s").and_then(number).unwrap_or(0.0),
        inputs: inputs(t),
        overrides: each(t, "overrides", |o| {
            let value = o.get("value").and_then(number);
            (string(o, "path"), value.unwrap_or(0.0))
        }),
        expect: strings(t, "expect"),
    }
}
