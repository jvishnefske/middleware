//! Names inside expressions.

/// What a name in an expression is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rename<'a> {
    /// A name of the component itself: `speed`.
    Own { from: &'a str, to: &'a str },
    /// A component, in `component.port`.
    Component { from: &'a str, to: &'a str },
    /// A port of a component, in `component.port`.
    Port {
        component: &'a str,
        from: &'a str,
        to: &'a str,
    },
}

/// Whether a name can be used in equations: a letter or `_`, then letters,
/// digits and `_`, at most 24 in all.
#[must_use]
pub fn is_name(s: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    (1..=24).contains(&s.len())
        && !s.starts_with(|c: char| c.is_ascii_digit())
        && s.chars().all(word)
}

/// A word of an expression: a name, a number, or what stands between them.
fn words(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let name = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let len = match first {
            '#' => rest.find('\n').unwrap_or(rest.len()),
            c if name(c) => rest.find(|c| !name(c)).unwrap_or(rest.len()),
            c => c.len_utf8(),
        };
        let (word, tail) = rest.split_at(len);
        out.push(word);
        rest = tail;
    }
    out
}

/// Whether an expression uses `name` as a name of its own.
#[must_use]
pub fn mentions(text: &str, name: &str) -> bool {
    let words = words(text);
    (0..words.len()).any(|i| words[i] == name && (i == 0 || words[i - 1] != "."))
}

/// The expression with a name changed. Comments stay as they are.
#[must_use]
pub fn rename(text: &str, change: Rename<'_>) -> String {
    let words = words(text);
    let at = |i: Option<usize>| i.and_then(|i| words.get(i)).copied().unwrap_or_default();
    let mut out = String::with_capacity(text.len());
    for (i, word) in words.iter().enumerate() {
        let before = at(i.checked_sub(1));
        let after = at(i.checked_add(1));
        let new = match change {
            Rename::Own { from, to } => (*word == from && before != ".").then_some(to),
            Rename::Component { from, to } => {
                (*word == from && before != "." && after == ".").then_some(to)
            }
            Rename::Port {
                component,
                from,
                to,
            } => {
                let owner = at(i.checked_sub(2));
                (*word == from && before == "." && owner == component).then_some(to)
            }
        };
        out.push_str(new.unwrap_or(word));
    }
    out
}
