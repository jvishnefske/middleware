//! Reads what a solver answers.
//!
//! The text comes from another program, so reading it is total: anything
//! unexpected is an answer of "unknown", and a number that is not written
//! plainly (`root-obj`, a name) is left out.

/// What the solver said.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// Nothing satisfies the formula.
    Unsat,
    /// Something does; the values asked for, where they could be read.
    Sat(Vec<Option<f64>>),
    /// The solver gave up, ran out of time or said something else.
    Unknown(String),
}

/// Deepest nesting read.
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq)]
enum Tree {
    Word(String),
    List(Vec<Tree>),
}

/// Reads the whole output for a script that asked for `count` values.
#[must_use]
pub fn read(text: &str, count: usize) -> Reply {
    let trimmed = text.trim_start();
    let first = trimmed.split_whitespace().next().unwrap_or_default();
    match first {
        "unsat" => Reply::Unsat,
        "sat" => Reply::Sat(values(&trimmed[first.len()..], count)),
        "unknown" | "timeout" => Reply::Unknown("the solver ran out of time".to_owned()),
        _ => {
            let said: String = trimmed
                .chars()
                .filter(|c| !c.is_control())
                .take(120)
                .collect();
            Reply::Unknown(format!("the solver said: {said}"))
        }
    }
}

/// `((x0 1.5) (x2 (- (/ 1.0 3.0))))`, one pair per value in order.
fn values(text: &str, count: usize) -> Vec<Option<f64>> {
    let mut out = vec![None; count];
    if let Some(Tree::List(pairs)) = tree(text) {
        for (slot, pair) in out.iter_mut().zip(&pairs) {
            if let Tree::List(two) = pair
                && let [_, value] = two.as_slice()
            {
                *slot = number(value).filter(|v| v.is_finite());
            }
        }
    }
    out
}

/// The first expression of the text.
fn tree(text: &str) -> Option<Tree> {
    let mut open: Vec<Vec<Tree>> = Vec::new();
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let done = match rest.as_bytes()[0] {
            b'(' => {
                if open.len() >= MAX_DEPTH {
                    return None;
                }
                open.push(Vec::new());
                rest = &rest[1..];
                None
            }
            b')' => {
                rest = &rest[1..];
                Some(Tree::List(open.pop()?))
            }
            _ => {
                let end = rest
                    .find(|c: char| c.is_whitespace() || c == '(' || c == ')')
                    .unwrap_or(rest.len());
                let word = rest[..end].to_owned();
                rest = &rest[end..];
                Some(Tree::Word(word))
            }
        };
        if let Some(done) = done {
            match open.last_mut() {
                Some(list) => list.push(done),
                None => return Some(done),
            }
        }
        rest = rest.trim_start();
    }
    None
}

fn number(t: &Tree) -> Option<f64> {
    match t {
        // A cut-off decimal is written with a question mark.
        Tree::Word(w) => {
            let w = w.trim_end_matches('?');
            let plain = w.bytes().all(|b| b.is_ascii_digit() || b == b'.');
            plain.then(|| w.parse().ok()).flatten()
        }
        Tree::List(items) => match items.as_slice() {
            [Tree::Word(op), a] if op == "-" => number(a).map(|v| -v),
            [Tree::Word(op), a, b] if op == "/" => Some(number(a)? / number(b)?),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read() {
        assert_eq!(read("unsat\n(error \"no model\")", 2), Reply::Unsat);
        assert_eq!(
            read(
                "sat\n((x0 1.5)\n (x1 (- (/ 1.0 4.0))) (x2 2.5625?) (x3 (/ 1 0)))",
                5
            ),
            Reply::Sat(vec![Some(1.5), Some(-0.25), Some(2.5625), None, None])
        );
        assert_eq!(
            read("sat ((x0 (root-obj (+ (^ x 2) (- 2)) 2)) (x1 7))", 2),
            Reply::Sat(vec![None, Some(7.0)])
        );
        assert!(matches!(read("unknown", 1), Reply::Unknown(_)));
        assert!(matches!(read("", 1), Reply::Unknown(_)));
        assert_eq!(read("sat\n((x0 ", 1), Reply::Sat(vec![None]));
        let deep = format!("sat {}", "(".repeat(100_000));
        assert_eq!(read(&deep, 1), Reply::Sat(vec![None]));
    }
}
