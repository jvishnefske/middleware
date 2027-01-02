//! Edits to a model file, one at a time.
//!
//! A model is a text file that people also write by hand, with comments
//! and a layout of their own. So an edit made in the app changes the value
//! it is about and leaves the rest of the text as it is ([`rows`]).
//!
//! [`Editor`] holds the file; [`Editor::view`] reads it even when the
//! model in it is wrong, as it is for a moment while it is being edited.
//! An edit that has consequences makes them too: renaming a port renames
//! it in the connections, the equations, the contracts and the scenarios.
//!
//! An edit is refused, with the reason, only when it makes no sense (an
//! input connected to an input, a name that is taken). Whether the model
//! is *right* afterwards is for `aluda_model` and `aluda_ir` to say.

mod names;
mod rows;
mod view;

use core::fmt;

use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value};

pub use names::{is_name, mentions};
pub use view::{BlockView, ParamView, PortView, ScenarioView, View, WireView, block_at};

use names::{Rename, rename};
use rows::{Row, add_row, block_text, drop_rows, replace, rows, set, set_lines};

/// Why an edit was not made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl core::error::Error for Refused {}

fn refused<T>(why: impl Into<String>) -> Result<T, Refused> {
    Err(Refused(why.into()))
}

/// What a new component starts as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Starter {
    /// Runs on a node at a sample time.
    Controller,
    /// Part of the world: continuous.
    Plant,
    /// Gives a value that each scenario sets.
    Source,
}

/// The side of a component a port is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Input,
    Output,
}

impl Side {
    const fn key(self) -> &'static str {
        match self {
            Self::Input => "inputs",
            Self::Output => "outputs",
        }
    }
}

/// The lists of conditions a component can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contract {
    Requires,
    Ensures,
    Invariants,
}

impl Contract {
    const fn key(self) -> &'static str {
        match self {
            Self::Requires => "requires",
            Self::Ensures => "ensures",
            Self::Invariants => "invariants",
        }
    }
}

/// A model file being edited.
#[derive(Debug, Clone)]
pub struct Editor {
    doc: DocumentMut,
}

impl Editor {
    /// Opens a model file.
    ///
    /// # Errors
    ///
    /// When it is not TOML, so there is nothing to edit but the text.
    pub fn open(source: &str) -> Result<Self, Refused> {
        source
            .parse::<DocumentMut>()
            .map(|doc| Self { doc })
            .map_err(|e| Refused(format!("the file is not TOML: {}", e.message())))
    }

    /// The file as it is now.
    #[must_use]
    pub fn text(&self) -> String {
        self.doc.to_string()
    }

    #[must_use]
    pub fn view(&self) -> View {
        View::read(self.doc.as_table())
    }

    pub fn set_model_name(&mut self, name: &str) {
        set(self.doc.as_table_mut(), "name", Some(name.into()));
    }

    /// The model's own functions, one definition to an entry.
    pub fn set_functions(&mut self, functions: &[&str]) {
        // In a file that starts with tables, a new key has to come first.
        let root = self.doc.as_table_mut();
        set_lines(root, "functions", functions);
    }

    /// Adds a component and gives its name.
    pub fn add_block(&mut self, starter: Starter, at: Option<(f64, f64)>) -> String {
        let view = self.view();
        let (stem, kind) = match starter {
            Starter::Controller => ("controller", "controller"),
            Starter::Plant => ("plant", "plant"),
            Starter::Source => ("source", "source"),
        };
        let name = free(stem, &|n| view.blocks.iter().any(|b| b.name == n));
        let used = |n: &str| {
            let mut ports = view.blocks.iter().flat_map(|b| &b.outputs);
            ports.any(|p| p.name == n)
        };
        let mut t = Table::new();
        t.decor_mut().set_prefix("\n");
        set(&mut t, "name", Some(name.as_str().into()));
        set(&mut t, "kind", Some(kind.into()));
        set(&mut t, "at", at.map(point));
        match starter {
            Starter::Controller => {
                let out = free("command", &used);
                set(&mut t, "sample_ms", Some(10.into()));
                add_row(&mut t, "inputs", vec![("name", "error".into())]);
                add_row(&mut t, "params", gain());
                add_row(
                    &mut t,
                    "outputs",
                    vec![("name", out.as_str().into()), ("safe", 0.0.into())],
                );
                let text = format!("{out} = gain * error\n");
                set(&mut t, "equations", Some(block_text(&text)));
            }
            Starter::Plant => {
                let out = free("level", &used);
                add_row(&mut t, "inputs", vec![("name", "drive".into())]);
                add_row(&mut t, "params", lag());
                add_row(&mut t, "outputs", vec![("name", out.as_str().into())]);
                let text = format!("state {out} = 0\nder   {out} = (drive - {out}) / tau\n");
                set(&mut t, "equations", Some(block_text(&text)));
            }
            Starter::Source => {
                let out = free("target", &used);
                add_row(&mut t, "outputs", vec![("name", out.as_str().into())]);
            }
        }
        self.list("components").push(t);
        name
    }

    /// Removes a component with its connections and what the scenarios set
    /// on it.
    ///
    /// # Errors
    ///
    /// When there is no such component.
    pub fn remove_block(&mut self, name: &str) -> Result<(), Refused> {
        self.block(name)?;
        self.list("components").retain(|t| !is(t, "name", name));
        self.forget(&|component, _| component == name);
        Ok(())
    }

    /// Renames a component wherever the model refers to it.
    ///
    /// # Errors
    ///
    /// When the new name is taken or cannot be a name.
    pub fn rename_block(&mut self, from: &str, to: &str) -> Result<(), Refused> {
        self.block(from)?;
        if from == to {
            return Ok(());
        }
        new_name(to)?;
        if self.view().block(to).is_some() {
            return refused(format!("there is a component `{to}` already"));
        }
        set(self.block(from)?, "name", Some(to.into()));
        self.repath(|component, part| {
            (component == from).then(|| (to.to_owned(), part.to_owned()))
        });
        self.reword_scenarios(Rename::Component { from, to });
        Ok(())
    }

    /// # Errors
    ///
    /// When there is no such component.
    pub fn set_kind(&mut self, name: &str, kind: &str) -> Result<(), Refused> {
        set(self.block(name)?, "kind", Some(kind.into()));
        Ok(())
    }

    /// Where the component is drawn.
    ///
    /// # Errors
    ///
    /// When there is no such component.
    pub fn place(&mut self, name: &str, at: (f64, f64)) -> Result<(), Refused> {
        set(self.block(name)?, "at", Some(point(at)));
        Ok(())
    }

    /// The sample time, or none for a continuous component.
    ///
    /// # Errors
    ///
    /// When there is no such component.
    pub fn set_sample_ms(&mut self, name: &str, ms: Option<u32>) -> Result<(), Refused> {
        let ms = ms.map(|ms| i64::from(ms).into());
        set(self.block(name)?, "sample_ms", ms);
        Ok(())
    }

    /// # Errors
    ///
    /// When there is no such component.
    pub fn set_equations(&mut self, name: &str, text: &str) -> Result<(), Refused> {
        let value = (!text.trim().is_empty()).then(|| block_text(&format!("{text}\n")));
        set(self.block(name)?, "equations", value);
        Ok(())
    }

    /// # Errors
    ///
    /// When there is no such component.
    pub fn set_contract(
        &mut self,
        name: &str,
        which: Contract,
        lines: &[&str],
    ) -> Result<(), Refused> {
        set_lines(self.block(name)?, which.key(), lines);
        Ok(())
    }

    /// Adds a port and gives its name.
    ///
    /// # Errors
    ///
    /// When there is no such component.
    pub fn add_port(&mut self, block: &str, side: Side) -> Result<String, Refused> {
        self.block(block)?;
        let view = self.view();
        let taken = |n: &str| {
            let own = view.block(block).is_some_and(|b| used_in(b, n));
            // Signals are named by the output they come from.
            let all = || view.blocks.iter().flat_map(|b| &b.outputs);
            own || (side == Side::Output && all().any(|p| p.name == n))
        };
        let stem = match side {
            Side::Input => "input",
            Side::Output => "output",
        };
        let name = free(stem, &taken);
        let entry = vec![("name", name.as_str().into())];
        add_row(self.block(block)?, side.key(), entry);
        Ok(name)
    }

    /// Removes a port with its connections.
    ///
    /// # Errors
    ///
    /// When there is no such port.
    pub fn remove_port(&mut self, block: &str, side: Side, name: &str) -> Result<(), Refused> {
        self.row(block, side.key(), name)?;
        let t = self.block(block)?;
        if let Some(item) = t.get_mut(side.key()) {
            drop_rows(item, &|t| is(t, "name", name));
        }
        self.forget(&|component, part| component == block && part == name);
        Ok(())
    }

    /// Renames a port wherever the model refers to it.
    ///
    /// # Errors
    ///
    /// When the new name is in use in the component, or the component has a
    /// state machine, whose own text uses the name.
    pub fn rename_port(
        &mut self,
        block: &str,
        side: Side,
        from: &str,
        to: &str,
    ) -> Result<(), Refused> {
        self.rename_part(block, side.key(), from, to)
    }

    /// # Errors
    ///
    /// When there is no such port.
    pub fn set_port(&mut self, block: &str, side: Side, port: &PortView) -> Result<(), Refused> {
        let mut row = self.row(block, side.key(), &port.name)?;
        row.set("unit", text(&port.unit));
        row.set("type", port.condition.then(|| "bool".into()));
        row.set("range", port.range.map(point));
        let safe = port.safe.filter(|v| v.is_finite());
        row.set("safe", safe.map(Value::from));
        Ok(())
    }

    /// Adds a parameter and gives its name.
    ///
    /// # Errors
    ///
    /// When there is no such component.
    pub fn add_param(&mut self, block: &str) -> Result<String, Refused> {
        self.list_params(block)?;
        let view = self.view();
        let own = |n: &str| view.block(block).is_some_and(|b| used_in(b, n));
        let name = free("p", &own);
        let entry = vec![("name", name.as_str().into()), ("value", 1.0.into())];
        add_row(self.block(block)?, "params", entry);
        Ok(name)
    }

    /// Removes a parameter and the values scenarios give it.
    ///
    /// # Errors
    ///
    /// When there is no such parameter.
    pub fn remove_param(&mut self, block: &str, name: &str) -> Result<(), Refused> {
        self.list_params(block)?;
        self.row(block, "params", name)?;
        if let Some(item) = self.block(block)?.get_mut("params") {
            drop_rows(item, &|t| is(t, "name", name));
        }
        self.forget(&|component, part| component == block && part == name);
        Ok(())
    }

    /// Renames a parameter wherever the model refers to it.
    ///
    /// # Errors
    ///
    /// As [`Self::rename_port`].
    pub fn rename_param(&mut self, block: &str, from: &str, to: &str) -> Result<(), Refused> {
        self.list_params(block)?;
        self.rename_part(block, "params", from, to)
    }

    /// # Errors
    ///
    /// When there is no such parameter.
    pub fn set_param(&mut self, block: &str, param: &ParamView) -> Result<(), Refused> {
        let value = || finite(param.value);
        let compact = self.block(block)?.get_mut("params");
        if let Some(t) = compact.and_then(Item::as_table_like_mut)
            && param.unit.is_empty()
            && param.range.is_none()
            && t.contains_key(&param.name)
        {
            set(t, &param.name, Some(value()?));
            return Ok(());
        }
        self.list_params(block)?;
        let mut row = self.row(block, "params", &param.name)?;
        row.set("value", Some(value()?));
        row.set("unit", text(&param.unit));
        row.set("range", param.range.map(point));
        Ok(())
    }

    /// Connects an output to an input, in place of what fed the input.
    ///
    /// # Errors
    ///
    /// When `from` is no output or `to` no input.
    pub fn connect(&mut self, from: &str, to: &str) -> Result<(), Refused> {
        let view = self.view();
        let has = |path: &str, side: Side| {
            let (component, port) = path.split_once('.')?;
            let block = view.block(component)?;
            let ports = match side {
                Side::Input => &block.inputs,
                Side::Output => &block.outputs,
            };
            ports.iter().find(|p| p.name == port)
        };
        if has(from, Side::Output).is_none() {
            return refused(format!("`{from}` is not an output"));
        }
        if has(to, Side::Input).is_none() {
            return refused(format!("`{to}` is not an input"));
        }
        let list = self.list("connections");
        if let Some(t) = list.iter_mut().find(|t| is(&**t, "to", to)) {
            set(t, "from", Some(from.into()));
            return Ok(());
        }
        let mut t = Table::new();
        t.decor_mut().set_prefix("\n");
        set(&mut t, "from", Some(from.into()));
        set(&mut t, "to", Some(to.into()));
        list.push(t);
        Ok(())
    }

    /// Takes away what feeds an input.
    pub fn disconnect(&mut self, to: &str) {
        self.list("connections").retain(|t| !is(t, "to", to));
    }

    /// Adds a scenario and gives its name.
    pub fn add_scenario(&mut self) -> String {
        let view = self.view();
        let name = free("scenario", &|n| view.scenarios.iter().any(|s| s.name == n));
        let mut t = Table::new();
        t.decor_mut().set_prefix("\n");
        set(&mut t, "name", Some(name.as_str().into()));
        set(&mut t, "t_end_s", Some(5.0.into()));
        self.list("scenarios").push(t);
        name
    }

    /// Removes a scenario. A sweep of it stays, and is then reported.
    ///
    /// # Errors
    ///
    /// When there is no such scenario.
    pub fn remove_scenario(&mut self, name: &str) -> Result<(), Refused> {
        self.scenario(name)?;
        self.list("scenarios").retain(|t| !is(t, "name", name));
        Ok(())
    }

    /// Renames a scenario, also in the sweeps of it.
    ///
    /// # Errors
    ///
    /// When the new name is taken or cannot be a name.
    pub fn rename_scenario(&mut self, from: &str, to: &str) -> Result<(), Refused> {
        self.scenario(from)?;
        if from == to {
            return Ok(());
        }
        new_name(to)?;
        if self.scenario(to).is_ok() {
            return refused(format!("there is a scenario `{to}` already"));
        }
        set(self.scenario(from)?, "name", Some(to.into()));
        for mut sweep in self.root_rows("sweeps") {
            if sweep.str("scenario") == Some(from) {
                sweep.set("scenario", Some(to.into()));
            }
        }
        Ok(())
    }

    /// How long a scenario runs, in seconds.
    ///
    /// # Errors
    ///
    /// When there is no such scenario or the time is not a number.
    pub fn set_duration(&mut self, scenario: &str, seconds: f64) -> Result<(), Refused> {
        let value = finite(seconds)?;
        set(self.scenario(scenario)?, "t_end_s", Some(value));
        Ok(())
    }

    /// What a scenario puts on an unconnected input or a source, or
    /// nothing.
    ///
    /// # Errors
    ///
    /// When there is no such scenario or the path is not `component.port`.
    pub fn set_input(
        &mut self,
        scenario: &str,
        path: &str,
        value: Option<f64>,
    ) -> Result<(), Refused> {
        let Some((component, port)) = path.split_once('.') else {
            return refused(format!("`{path}` is not a component and a port"));
        };
        let value = value.map(finite).transpose()?;
        let t = self.scenario(scenario)?;
        put_input(t, component, port, value);
        Ok(())
    }

    /// The value a scenario gives a parameter, or the model's own.
    ///
    /// # Errors
    ///
    /// When there is no such scenario.
    pub fn set_override(
        &mut self,
        scenario: &str,
        path: &str,
        value: Option<f64>,
    ) -> Result<(), Refused> {
        let value = value.map(finite).transpose()?;
        let t = self.scenario(scenario)?;
        let item = t.entry("overrides").or_insert_with(|| Array::new().into());
        match value {
            None => drop_rows(item, &|o| is(o, "path", path)),
            Some(value) => {
                let mut known = rows(item)
                    .into_iter()
                    .filter(|o| o.str("path") == Some(path));
                if let Some(mut row) = known.next() {
                    row.set("value", Some(value));
                } else {
                    drop(known);
                    add_row(
                        t,
                        "overrides",
                        vec![("path", path.into()), ("value", value)],
                    );
                }
            }
        }
        if t.get("overrides").is_some_and(is_empty) {
            t.remove("overrides");
        }
        Ok(())
    }

    /// What has to hold in a scenario, one condition to an entry.
    ///
    /// # Errors
    ///
    /// When there is no such scenario.
    pub fn set_expect(&mut self, scenario: &str, lines: &[&str]) -> Result<(), Refused> {
        set_lines(self.scenario(scenario)?, "expect", lines);
        Ok(())
    }

    /// A list of tables of the model, made if it is not there. One written
    /// inline is rewritten as `[[key]]` tables, which can hold the rest.
    fn list(&mut self, key: &str) -> &mut ArrayOfTables {
        let item = self.doc.entry(key).or_insert(Item::None);
        if !item.is_array_of_tables() {
            let inline = core::mem::take(item).into_array_of_tables();
            *item = Item::ArrayOfTables(inline.unwrap_or_default());
        }
        match item {
            Item::ArrayOfTables(list) => list,
            _ => unreachable!("it was just made one"),
        }
    }

    fn named(&mut self, key: &str, name: &str) -> Option<&mut Table> {
        self.list(key).iter_mut().find(|t| is(&**t, "name", name))
    }

    fn block(&mut self, name: &str) -> Result<&mut Table, Refused> {
        self.named("components", name)
            .ok_or_else(|| Refused(format!("there is no component `{name}`")))
    }

    fn scenario(&mut self, name: &str) -> Result<&mut Table, Refused> {
        self.named("scenarios", name)
            .ok_or_else(|| Refused(format!("there is no scenario `{name}`")))
    }

    fn row(&mut self, block: &str, key: &str, name: &str) -> Result<Row<'_>, Refused> {
        let item = self.block(block)?.get_mut(key);
        item.and_then(|i| rows(i).into_iter().find(|r| r.str("name") == Some(name)))
            .ok_or_else(|| Refused(format!("`{block}` has no `{name}`")))
    }

    fn root_rows(&mut self, key: &str) -> Vec<Row<'_>> {
        self.doc.get_mut(key).map(rows).unwrap_or_default()
    }

    /// Rewrites `{ name = value }` parameters as a list, which has room for
    /// units and ranges. Comments come along.
    fn list_params(&mut self, block: &str) -> Result<(), Refused> {
        let t = self.block(block)?;
        let Some(compact) = t.get("params").and_then(Item::as_table_like) else {
            return Ok(());
        };
        let mut list = Array::new();
        let mut above = String::from("\n  ");
        for (name, item) in compact.iter() {
            let Some(value) = item.as_value() else {
                continue;
            };
            let before = compact
                .key(name)
                .and_then(|k| k.leaf_decor().prefix()?.as_str());
            let notes = before.into_iter().flat_map(str::lines).map(str::trim);
            for note in notes.filter(|n| n.starts_with('#')) {
                above.push_str(note);
                above.push_str("\n  ");
            }
            let after = value.decor().suffix().and_then(|s| s.as_str());
            let after = after.unwrap_or_default().trim_end().to_owned();
            let mut value = value.clone();
            value.decor_mut().clear();
            let mut row = InlineTable::new();
            row.insert("name", name.into());
            row.insert("value", value);
            let mut row = Value::from(row);
            row.decor_mut().set_prefix(above);
            list.push_formatted(row);
            above = format!("{after}\n  ");
        }
        above.truncate(above.len() - 2);
        list.set_trailing(above);
        list.set_trailing_comma(!list.is_empty());
        t.remove("params");
        t.insert("params", list.into());
        Ok(())
    }

    fn rename_part(&mut self, block: &str, key: &str, from: &str, to: &str) -> Result<(), Refused> {
        self.row(block, key, from)?;
        if from == to {
            return Ok(());
        }
        new_name(to)?;
        let view = self.view();
        if let Some(b) = view.block(block) {
            if b.machine {
                return refused(format!(
                    "`{block}` has a state machine that uses its names: rename `{from}` in the \
                     text of the model"
                ));
            }
            if used_in(b, to) {
                return refused(format!("`{block}` uses the name `{to}` already"));
            }
        }
        self.row(block, key, from)?.set("name", Some(to.into()));
        let own = Rename::Own { from, to };
        let t = self.block(block)?;
        if let Some(text) = t.get("equations").and_then(Item::as_str) {
            let new = block_text(&rename(text, own));
            set(t, "equations", Some(new));
        }
        for which in [Contract::Requires, Contract::Ensures, Contract::Invariants] {
            reword(t, which.key(), own);
        }
        self.repath(|component, part| {
            (component == block && part == from).then(|| (component.to_owned(), to.to_owned()))
        });
        self.reword_scenarios(Rename::Port {
            component: block,
            from,
            to,
        });
        Ok(())
    }

    /// Changes every `component.part` that is written as a path: the ends
    /// of connections, and what scenarios and sweeps set.
    fn repath(&mut self, new: impl Fn(&str, &str) -> Option<(String, String)>) {
        let change = |row: &mut Row<'_>, key: &str| {
            let old = row.str(key).and_then(|p| p.split_once('.'));
            if let Some((component, part)) = old.and_then(|(c, p)| new(c, p)) {
                row.set(key, Some(format!("{component}.{part}").into()));
            }
        };
        for mut wire in self.root_rows("connections") {
            change(&mut wire, "from");
            change(&mut wire, "to");
        }
        for t in self.list("scenarios").iter_mut() {
            for mut o in t.get_mut("overrides").map(rows).unwrap_or_default() {
                change(&mut o, "path");
            }
            for (path, value) in view::inputs(t) {
                let Some((component, part)) = path.split_once('.') else {
                    continue;
                };
                if let Some((c, p)) = new(component, part) {
                    put_input(t, component, part, None);
                    put_input(t, &c, &p, Some(value.into()));
                }
            }
        }
        for sweep in self.list("sweeps").iter_mut() {
            for mut axis in sweep.get_mut("axes").map(rows).unwrap_or_default() {
                change(&mut axis, "param");
            }
        }
    }

    /// Drops the connections, scenario values and overrides of parts that
    /// are gone.
    fn forget(&mut self, gone: &dyn Fn(&str, &str) -> bool) {
        let lost = |path: Option<&Item>| {
            let path = path.and_then(Item::as_str).and_then(|p| p.split_once('.'));
            path.is_some_and(|(c, p)| gone(c, p))
        };
        self.list("connections")
            .retain(|t| !lost(t.get("from")) && !lost(t.get("to")));
        for t in self.list("scenarios").iter_mut() {
            if let Some(item) = t.get_mut("overrides") {
                drop_rows(item, &|o| lost(o.get("path")));
                if is_empty(item) {
                    t.remove("overrides");
                }
            }
            let paths = view::inputs(t).into_iter().map(|(path, _)| path);
            for path in paths.collect::<Vec<_>>() {
                if let Some((component, port)) = path.split_once('.')
                    && gone(component, port)
                {
                    put_input(t, component, port, None);
                }
            }
        }
    }

    fn reword_scenarios(&mut self, change: Rename<'_>) {
        for t in self.list("scenarios").iter_mut() {
            reword(t, "expect", change);
        }
    }
}

/// Changes a name in every expression of a list.
fn reword(t: &mut Table, key: &str, change: Rename<'_>) {
    let list = t.get_mut(key).and_then(Item::as_array_mut);
    for v in list.into_iter().flat_map(Array::iter_mut) {
        if let Some(text) = v.as_str() {
            let new = rename(text, change);
            if new != text {
                replace(v, new.into());
            }
        }
    }
}

/// Writes or removes `inputs = { component.port = value }`.
fn put_input(t: &mut Table, component: &str, port: &str, value: Option<Value>) {
    if t.get("inputs").and_then(Item::as_table_like).is_none() {
        t.insert("inputs", Item::Value(InlineTable::new().into()));
    }
    let Some(inputs) = t.get_mut("inputs").and_then(Item::as_table_like_mut) else {
        return;
    };
    if inputs
        .get(component)
        .and_then(Item::as_table_like)
        .is_none()
    {
        let mut ports = InlineTable::new();
        ports.set_dotted(true);
        inputs.insert(component, Item::Value(ports.into()));
    }
    if let Some(ports) = inputs.get_mut(component).and_then(Item::as_table_like_mut) {
        set(ports, port, value);
        if ports.is_empty() {
            inputs.remove(component);
        }
    }
    let none = inputs.is_empty();
    if none {
        t.remove("inputs");
    } else if let Some(Item::Value(Value::InlineTable(inline))) = t.get_mut("inputs") {
        tidy(inline);
    }
}

/// Spaces an inline table anew, dotted keys included. Inline tables hold
/// no comments.
fn tidy(t: &mut InlineTable) {
    t.fmt();
    for (_, v) in t.iter_mut() {
        if let Value::InlineTable(inner) = v
            && inner.is_dotted()
        {
            inner.fmt();
        }
    }
}

fn is(t: &dyn toml_edit::TableLike, key: &str, value: &str) -> bool {
    t.get(key).and_then(Item::as_str) == Some(value)
}

fn is_empty(item: &Item) -> bool {
    match item {
        Item::ArrayOfTables(list) => list.is_empty(),
        Item::Value(Value::Array(list)) => list.is_empty(),
        _ => false,
    }
}

fn text(s: &str) -> Option<Value> {
    (!s.is_empty()).then(|| s.into())
}

fn point((x, y): (f64, f64)) -> Value {
    [x, y].into_iter().collect::<Array>().into()
}

fn finite(v: f64) -> Result<Value, Refused> {
    if v.is_finite() {
        Ok(v.into())
    } else {
        refused(format!("{v} is not a number a model can have"))
    }
}

fn new_name(name: &str) -> Result<(), Refused> {
    if is_name(name) {
        return Ok(());
    }
    refused(format!(
        "`{name}` cannot be a name: use letters, digits and _, not a digit first, at most 24"
    ))
}

/// Whether a component uses a name for something.
fn used_in(b: &BlockView, name: &str) -> bool {
    let ports = b.inputs.iter().chain(&b.outputs).any(|p| p.name == name);
    ports || b.params.iter().any(|p| p.name == name) || mentions(&b.equations, name)
}

/// `stem`, or the first of `stem_2`, `stem_3`, … that is not taken.
fn free(stem: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let numbered = (2..).map(|n: u32| format!("{stem}_{n}"));
    core::iter::once(stem.to_owned())
        .chain(numbered)
        .find(|n| !taken(n))
        .unwrap_or_else(|| stem.to_owned())
}

fn gain() -> Vec<(&'static str, Value)> {
    vec![("name", "gain".into()), ("value", 1.0.into())]
}

fn lag() -> Vec<(&'static str, Value)> {
    vec![
        ("name", "tau".into()),
        ("value", 1.0.into()),
        ("unit", "s".into()),
    ]
}
