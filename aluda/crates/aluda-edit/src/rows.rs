//! Changing one value of a TOML document and nothing around it: layout,
//! order and comments stay as they were written.

use toml_edit::{Array, InlineTable, Item, Table, TableLike, Value};

/// One entry of a list of tables, in either way TOML writes it.
pub enum Row<'a> {
    Block(&'a mut Table),
    Inline(&'a mut InlineTable),
}

impl Row<'_> {
    pub fn table(&self) -> &dyn TableLike {
        match self {
            Self::Block(t) => &**t,
            Self::Inline(t) => &**t,
        }
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        self.table().get(key)?.as_str()
    }

    /// Writes or removes one key.
    pub fn set(&mut self, key: &str, value: Option<Value>) {
        match self {
            Self::Block(t) => set(*t, key, value),
            Self::Inline(t) => {
                let known = t.contains_key(key) && value.is_some();
                set(*t, key, value);
                if !known {
                    // The spaces inside the braces belong to the entries
                    // at the ends, which are others now.
                    t.fmt();
                }
            }
        }
    }
}

/// Writes or removes one key of a table, keeping what stands around the
/// old value.
pub fn set(t: &mut dyn TableLike, key: &str, value: Option<Value>) {
    let Some(value) = value else {
        t.remove(key);
        return;
    };
    match t.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) => replace(old, value),
        None => {
            t.insert(key, Item::Value(value));
        }
    }
}

/// Puts a value in the place of another.
pub fn replace(old: &mut Value, mut new: Value) {
    *new.decor_mut() = old.decor().clone();
    *old = new;
}

/// The entries of a list of tables. What is not a table is left out.
pub fn rows(item: &mut Item) -> Vec<Row<'_>> {
    match item {
        Item::ArrayOfTables(list) => list.iter_mut().map(Row::Block).collect(),
        Item::Value(Value::Array(list)) => list
            .iter_mut()
            .filter_map(Value::as_inline_table_mut)
            .map(Row::Inline)
            .collect(),
        _ => Vec::new(),
    }
}

/// The entries of a list of tables, to read.
pub fn tables(item: Option<&Item>) -> Vec<&dyn TableLike> {
    match item {
        Some(Item::ArrayOfTables(list)) => list.iter().map(|t| t as &dyn TableLike).collect(),
        Some(Item::Value(Value::Array(list))) => list
            .iter()
            .filter_map(Value::as_inline_table)
            .map(|t| t as &dyn TableLike)
            .collect(),
        _ => Vec::new(),
    }
}

/// Adds an entry `{ key = value, … }` at the end of the list at `key`.
pub fn add_row(t: &mut Table, key: &str, entries: Vec<(&str, Value)>) {
    let item = t.entry(key).or_insert_with(|| Array::new().into());
    match item {
        Item::ArrayOfTables(list) => {
            let mut row = Table::new();
            for (k, v) in entries {
                row.insert(k, Item::Value(v));
            }
            list.push(row);
        }
        _ => {
            if item.as_array().is_none() {
                *item = Array::new().into();
            }
            if let Some(list) = item.as_array_mut() {
                let row: InlineTable = entries.into_iter().collect();
                insert(list, list.len(), row.into());
            }
        }
    }
}

/// Removes the entries of a list of tables that `gone` picks.
pub fn drop_rows(item: &mut Item, gone: &dyn Fn(&dyn TableLike) -> bool) {
    match item {
        Item::ArrayOfTables(list) => list.retain(|t| !gone(t)),
        Item::Value(Value::Array(list)) => {
            for i in (0..list.len()).rev() {
                let row = list.get(i).and_then(Value::as_inline_table);
                if row.is_some_and(|t| gone(t)) {
                    remove(list, i);
                }
            }
        }
        _ => {}
    }
}

fn prefix(v: &Value) -> &str {
    let raw = v.decor().prefix();
    raw.and_then(|p| p.as_str()).unwrap_or_default()
}

fn suffix(v: &Value) -> &str {
    let raw = v.decor().suffix();
    raw.and_then(|p| p.as_str()).unwrap_or_default()
}

/// Inserts a value into an array, on a line of its own if the others are.
///
/// A comment behind an entry and its comma belongs, in the document, to
/// what comes next: the following entry, or the end of the array.
pub fn insert(list: &mut Array, at: usize, mut value: Value) {
    let end = list.trailing().as_str().unwrap_or_default().to_owned();
    let lines = list
        .iter()
        .any(|v| prefix(v).contains('\n') || suffix(v).contains('\n'));
    if at < list.len() {
        let before = list.get(at).map(prefix).unwrap_or_default().to_owned();
        let (comment, indent) = split_line(&before);
        if lines {
            value.decor_mut().set_prefix(before.clone());
            if let Some(next) = list.get_mut(at) {
                next.decor_mut().set_prefix(indent);
            }
        } else {
            debug_assert!(comment.is_empty() || lines);
            value.decor_mut().set_prefix(if at == 0 { "" } else { " " });
            if let Some(next) = list.get_mut(at) {
                next.decor_mut().set_prefix(" ");
            }
        }
        list.insert_formatted(at, value);
        return;
    }
    if !lines && !end.contains('\n') && !list.is_empty() {
        value.decor_mut().set_prefix(" ");
        list.push_formatted(value);
        return;
    }
    let indent = list.iter().last().map(|v| split_line(prefix(v)).1);
    let indent = indent.map(|i| i.rsplit('\n').next().unwrap_or_default().to_owned());
    let indent = indent
        .filter(|i| !i.is_empty())
        .unwrap_or_else(|| "  ".to_owned());
    // Whatever stood behind the last entry stays behind it.
    let mut behind = end;
    let last = list.len().wrapping_sub(1);
    if let Some(last) = list.get_mut(last)
        && !suffix(last).is_empty()
    {
        behind = format!("{}{behind}", suffix(last));
        last.decor_mut().set_suffix("");
    }
    let mut above = behind.trim_end_matches([' ', '\t']).to_owned();
    if !above.ends_with('\n') {
        above.push('\n');
    }
    value.decor_mut().set_prefix(format!("{above}{indent}"));
    list.push_formatted(value);
    list.set_trailing("\n");
    list.set_trailing_comma(true);
}

/// Removes a value from an array with the comment behind it, and keeps
/// the one behind the value before it.
pub fn remove(list: &mut Array, at: usize) {
    let Some(gone) = list.get(at).map(|v| prefix(v).to_owned()) else {
        return;
    };
    let (kept, own_line) = split_line(&gone);
    let joined = |next: &str| match split_line(next) {
        (_, "") => gone.clone(),
        (_, rest) => format!("{kept}{rest}"),
    };
    if at + 1 < list.len() {
        let next = list.get(at + 1).map(prefix).unwrap_or_default();
        // The first entry may stand right behind the bracket.
        let new = if own_line.is_empty() {
            gone.clone()
        } else {
            joined(next)
        };
        if let Some(next) = list.get_mut(at + 1) {
            next.decor_mut().set_prefix(new);
        }
    } else {
        let end = list.trailing().as_str().unwrap_or_default().to_owned();
        if end.contains('\n') {
            list.set_trailing(joined(&end));
        } else if !kept.trim().is_empty() {
            list.set_trailing(format!("{kept}\n"));
        }
    }
    list.remove(at);
}

/// A comment behind the previous value, and the rest from its line end.
fn split_line(s: &str) -> (&str, &str) {
    s.split_at(s.find('\n').unwrap_or(s.len()))
}

/// Makes the array at `key` hold `lines`, touching only the entries that
/// differ. No lines removes it.
pub fn set_lines(t: &mut dyn TableLike, key: &str, lines: &[&str]) {
    if lines.is_empty() {
        t.remove(key);
        return;
    }
    if t.get(key).and_then(Item::as_array).is_none() {
        t.insert(key, Array::new().into());
    }
    let Some(list) = t.get_mut(key).and_then(Item::as_array_mut) else {
        return;
    };
    let same = |v: Option<&Value>, line: Option<&&str>| match (v, line) {
        (Some(v), Some(line)) => v.as_str() == Some(line),
        _ => false,
    };
    let mut head = 0;
    while same(list.get(head), lines.get(head)) {
        head += 1;
    }
    let shorter = list.len().min(lines.len());
    let mut tail = 0;
    while head + tail < shorter
        && same(
            list.get(list.len() - 1 - tail),
            lines.get(lines.len() - 1 - tail),
        )
    {
        tail += 1;
    }
    while list.len() > lines.len() {
        remove(list, head);
    }
    while list.len() < lines.len() {
        insert(list, list.len() - tail, Value::from(""));
    }
    for (i, line) in lines.iter().enumerate().take(lines.len() - tail).skip(head) {
        if let Some(v) = list.get_mut(i) {
            replace(v, Value::from(*line));
        }
    }
}

/// Text of several lines, written as people write it.
pub fn block_text(text: &str) -> Value {
    for quotes in ["\"\"\"", "'''"] {
        let written = format!("{quotes}\n{text}{quotes}");
        if let Ok(v) = written.parse::<Value>()
            && v.as_str() == Some(text)
        {
            return v;
        }
    }
    Value::from(text)
}
