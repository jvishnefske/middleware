//! The functions a model defines for itself.
//!
//! A definition is `name(a, b) = expression`. Functions are inlined where
//! they are called, so they may call each other but never themselves,
//! directly or round a loop: [`Functions::new`] refuses a cycle and names
//! it.

use std::collections::BTreeMap;

use crate::ast::{Expr, ExprKind};
use crate::parse::{FunctionText, parse_function};
use crate::{Problem, builtin};

/// Deepest chain of functions calling functions.
pub const MAX_CALL_DEPTH: usize = 8;

/// A model's own functions, checked against each other.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Functions {
    by_name: BTreeMap<String, FunctionText>,
    /// Names of definitions with a problem.
    bad: Vec<String>,
}

impl Functions {
    /// Reads and checks definitions. The problems come back with the index
    /// of the definition they are in; a definition with an error is left
    /// out, so calls to it are reported where they are made.
    #[must_use]
    pub fn new<S: AsRef<str>>(definitions: &[S]) -> (Self, Vec<(usize, Problem)>) {
        let mut problems = Vec::new();
        let mut by_name: BTreeMap<String, (usize, FunctionText)> = BTreeMap::new();
        let mut bad: Vec<String> = Vec::new();
        for (i, text) in definitions.iter().enumerate() {
            match parse_function(text.as_ref()).and_then(|f| check_header(&f).map(|()| f)) {
                Ok(f) if by_name.contains_key(&f.name) => problems.push((
                    i,
                    Problem::error(
                        "fn-duplicate",
                        f.name_span.clone(),
                        format!("function `{}` is defined twice", f.name),
                    ),
                )),
                Ok(f) => {
                    by_name.insert(f.name.clone(), (i, f));
                }
                Err(p) => {
                    problems.push((i, p));
                    bad.push(name_of(text.as_ref()).to_owned());
                }
            }
        }
        for (i, f) in by_name.values() {
            let found = check_body(f, &by_name);
            if !found.is_empty() {
                bad.push(f.name.clone());
            }
            problems.extend(found.into_iter().map(|p| (*i, p)));
        }
        for (name, (i, f)) in &by_name {
            if let Some(path) = chain_problem(name, &by_name) {
                bad.push(name.clone());
                problems.push((
                    *i,
                    Problem::error("fn-recursive", f.name_span.clone(), path),
                ));
            }
        }
        problems.sort_by_key(|(i, _)| *i);
        let by_name = by_name
            .into_iter()
            .filter(|(name, _)| !bad.contains(name))
            .map(|(name, (_, f))| (name, f))
            .collect();
        (Self { by_name, bad }, problems)
    }

    /// Whether `name` is defined but cannot be used, which
    /// [`Functions::new`] has said already.
    #[must_use]
    pub fn is_broken(&self, name: &str) -> bool {
        self.bad.iter().any(|b| b == name)
    }

    /// The function called `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&FunctionText> {
        self.by_name.get(name)
    }

    /// Every function, by name.
    pub fn iter(&self) -> impl Iterator<Item = &FunctionText> {
        self.by_name.values()
    }
}

/// The name a definition starts with, whether or not the rest can be read.
fn name_of(text: &str) -> &str {
    let text = text.trim_start();
    let end = text.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
    &text[..end.unwrap_or(text.len())]
}

fn check_header(f: &FunctionText) -> Result<(), Problem> {
    let refuse = |code, msg| Err(Problem::error(code, f.name_span.clone(), msg));
    if builtin::find(&f.name).is_some() {
        return refuse(
            "fn-shadows",
            format!("`{}` is a built-in function; choose another name", f.name),
        );
    }
    for (i, p) in f.params.iter().enumerate() {
        if f.params[..i].contains(p) {
            return refuse("fn-argument", format!("argument `{p}` appears twice"));
        }
    }
    Ok(())
}

/// Names and calls in a body, checked without knowing any argument.
fn check_body(f: &FunctionText, all: &BTreeMap<String, (usize, FunctionText)>) -> Vec<Problem> {
    let mut out = Vec::new();
    f.body.visit(&mut |e: &Expr| match &e.kind {
        ExprKind::Name(n) if n != "pi" && !f.params.contains(n) => out.push(Problem::error(
            "fn-name",
            e.span.clone(),
            format!(
                "`{n}` is not an argument of `{}`: a function sees only its arguments ({})",
                f.name,
                f.params.join(", ")
            ),
        )),
        ExprKind::Call(n, args) => {
            let arity = all
                .get(n)
                .map(|(_, g)| (g.params.len(), g.params.len()))
                .or_else(|| builtin::find(n).map(|r| r.arity));
            out.extend(call_problem(n, args.len(), arity, e));
        }
        _ => {}
    });
    out
}

/// What is wrong with calling `name` with `n` arguments, if anything.
pub(crate) fn call_problem(
    name: &str,
    n: usize,
    arity: Option<(usize, usize)>,
    call: &Expr,
) -> Option<Problem> {
    let Some((least, most)) = arity else {
        let hint = builtin::suggest(name)
            .map(|s| format!("; did you mean `{s}`?"))
            .unwrap_or_default();
        return Some(Problem::error(
            "eq-unknown-function",
            call.span.clone(),
            format!("there is no function `{name}`{hint}"),
        ));
    };
    if (least..=most).contains(&n) {
        return None;
    }
    let wants = if least == most {
        format!("{least}")
    } else {
        format!("{least} to {most}")
    };
    Some(Problem::error(
        "eq-arity",
        call.span.clone(),
        format!("`{name}` takes {wants} argument(s), not {n}"),
    ))
}

/// A message when following calls from `name` comes back to it or goes
/// too deep.
fn chain_problem(name: &str, all: &BTreeMap<String, (usize, FunctionText)>) -> Option<String> {
    let callees = |n: &str| -> Vec<String> {
        all.get(n).map_or_else(Vec::new, |(_, f)| {
            f.body
                .calls()
                .into_iter()
                .filter(|(c, _)| all.contains_key(*c))
                .map(|(c, _)| c.to_owned())
                .collect()
        })
    };
    // Every chain of calls from `name`, one level longer each round. A
    // chain is kept once per last function, so a round is bounded by the
    // number of functions.
    let mut chains: BTreeMap<String, Vec<String>> = BTreeMap::new();
    chains.insert(name.to_owned(), vec![name.to_owned()]);
    for _ in 0..=MAX_CALL_DEPTH {
        let mut next: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (last, chain) in &chains {
            for callee in callees(last) {
                let mut longer = chain.clone();
                longer.push(callee.clone());
                if callee == name {
                    return Some(format!(
                        "a function cannot call itself: {}",
                        longer.join(" calls ")
                    ));
                }
                next.entry(callee).or_insert(longer);
            }
        }
        if next.is_empty() {
            return None;
        }
        chains = next;
    }
    Some(format!(
        "calls from `{name}` go more than {MAX_CALL_DEPTH} functions deep"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(defs: &[&str]) -> Vec<(usize, &'static str)> {
        let (_, problems) = Functions::new(defs);
        problems.into_iter().map(|(i, p)| (i, p.code)).collect()
    }

    #[test]
    fn functions_may_call_each_other_in_any_order() {
        let (f, problems) = Functions::new(&[
            "wrap(a) = atan2(sin(a), cos(a))",
            "heading(a, b) = wrap(a - b)",
        ]);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(f.iter().count(), 2);
        assert!(f.get("wrap").is_some());
    }

    #[test]
    fn a_function_that_reaches_itself_is_refused_with_the_path() {
        assert_eq!(codes(&["f(x) = f(x)"]), [(0, "fn-recursive")]);
        let (f, problems) = Functions::new(&["a(x) = b(x)", "b(x) = c(x)", "c(x) = a(x) + 1"]);
        assert_eq!(problems.len(), 3);
        assert!(problems[0].1.msg.contains("a calls b calls c calls a"));
        assert_eq!(f.iter().count(), 0);
    }

    #[test]
    fn a_chain_that_is_too_deep_is_refused() {
        let defs: Vec<String> = (0..12)
            .map(|i| match i {
                11 => "f11(x) = x".to_owned(),
                _ => format!("f{i}(x) = f{}(x)", i + 1),
            })
            .collect();
        let (_, problems) = Functions::new(&defs);
        assert!(problems.iter().any(|(_, p)| p.msg.contains("deep")));
    }

    #[test]
    fn every_kind_of_mistake_has_its_code() {
        assert_eq!(codes(&["sin(x) = x"]), [(0, "fn-shadows")]);
        assert_eq!(codes(&["f(x, x) = x"]), [(0, "fn-argument")]);
        assert_eq!(codes(&["f(x) = y"]), [(0, "fn-name")]);
        assert_eq!(codes(&["f(x) = log(x)"]), [(0, "eq-unknown-function")]);
        assert_eq!(codes(&["f(x) = min(x)"]), [(0, "eq-arity")]);
        assert_eq!(codes(&["f(x) = x", "f(y) = y"]), [(1, "fn-duplicate")]);
        assert_eq!(codes(&["f() = 1"]), [(0, "eq-syntax")]);
        assert_eq!(codes(&["f(x) = x )"]), [(0, "eq-syntax")]);
    }
}
