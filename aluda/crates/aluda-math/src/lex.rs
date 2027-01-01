//! Text to tokens.
//!
//! A newline ends an equation unless the expression plainly goes on:
//! inside brackets, after an operator, `then` or `else`, or before one.
//! `#` starts a comment that runs to the end of the line.

use crate::{Problem, Span};

/// Words with a meaning of their own, which no signal or parameter may
/// take.
pub const KEYWORDS: [&str; 13] = [
    "if", "then", "else", "and", "or", "not", "true", "false", "state", "next", "der", "pi", "dt",
];

/// One token.
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Num(f64),
    /// A name or a keyword; dotted names (`plant.x`) are one token.
    Word(String),
    /// An operator or bracket, as written.
    Sym(&'static str),
    /// The end of an equation: a newline outside brackets, or `;`.
    End,
}

/// Two-character symbols first, so `<=` is not read as `<`.
const SYMBOLS: [&str; 17] = [
    "<=", ">=", "==", "!=", "+", "-", "*", "/", "^", "(", ")", ",", "<", ">", "=", "[", "]",
];

/// Splits `text` into tokens with their spans.
///
/// # Errors
///
/// A character that belongs to no token, or a number that is not one.
pub fn tokens(text: &str) -> Result<Vec<(Tok, Span)>, Problem> {
    let bytes = text.as_bytes();
    let mut out: Vec<(Tok, Span)> = Vec::new();
    let mut depth = 0usize;
    let mut at = 0usize;
    while let Some(&c) = bytes.get(at) {
        let start = at;
        if c == b'#' {
            at += line_rest(bytes, at);
        } else if c == b'\n' || c == b';' {
            at += 1;
            let open = depth > 0 || out.last().is_some_and(|(t, _)| joins(t));
            if c == b';' || !open {
                out.push((Tok::End, start..at));
            }
        } else if c.is_ascii_whitespace() {
            at += 1;
        } else if c.is_ascii_digit() || (c == b'.' && digit_at(bytes, at + 1)) {
            at = number_end(bytes, at);
            out.push((number(text, start..at)?, start..at));
        } else if c.is_ascii_alphabetic() || c == b'_' {
            at = word_end(bytes, at);
            let word = Tok::Word(text[start..at].to_owned());
            go_on(text, &mut out, &word);
            out.push((word, start..at));
        } else {
            let Some(sym) = SYMBOLS
                .iter()
                .find(|s| bytes[at..].starts_with(s.as_bytes()))
            else {
                return Err(unexpected(text, at));
            };
            match *sym {
                "(" => depth += 1,
                ")" => depth = depth.saturating_sub(1),
                _ => {}
            }
            at += sym.len();
            go_on(text, &mut out, &Tok::Sym(sym));
            out.push((Tok::Sym(sym), start..at));
        }
    }
    Ok(out)
}

/// Whether a token stands between two halves of an expression, so the
/// newline beside it ends nothing.
fn joins(t: &Tok) -> bool {
    match t {
        Tok::Word(w) => matches!(w.as_str(), "then" | "else" | "and" | "or"),
        Tok::Sym(s) => !matches!(*s, "(" | ")" | "[" | "]" | "="),
        Tok::Num(_) | Tok::End => false,
    }
}

/// Takes back the newlines before a token that goes on with the equation.
fn go_on(text: &str, out: &mut Vec<(Tok, Span)>, next: &Tok) {
    if !joins(next) {
        return;
    }
    while let Some((Tok::End, span)) = out.last() {
        if text.as_bytes().get(span.start) != Some(&b'\n') {
            return;
        }
        out.pop();
    }
}

fn line_rest(bytes: &[u8], at: usize) -> usize {
    bytes[at..].iter().take_while(|&&b| b != b'\n').count()
}

fn digit_at(bytes: &[u8], at: usize) -> bool {
    bytes.get(at).is_some_and(u8::is_ascii_digit)
}

fn digits_end(bytes: &[u8], mut at: usize) -> usize {
    while digit_at(bytes, at) {
        at += 1;
    }
    at
}

fn number_end(bytes: &[u8], at: usize) -> usize {
    let mut at = digits_end(bytes, at);
    if bytes.get(at) == Some(&b'.') {
        at = digits_end(bytes, at + 1);
    }
    if matches!(bytes.get(at), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(at + 1), Some(b'+' | b'-')));
        if digit_at(bytes, at + 1 + sign) {
            at = digits_end(bytes, at + 1 + sign);
        }
    }
    at
}

fn number(text: &str, span: Span) -> Result<Tok, Problem> {
    let word = &text[span.clone()];
    match word.parse::<f64>() {
        Ok(v) if v.is_finite() => Ok(Tok::Num(v)),
        _ => Err(Problem::error(
            "eq-number",
            span,
            format!("`{word}` is not a number this tool can hold"),
        )),
    }
}

fn word_end(bytes: &[u8], mut at: usize) -> usize {
    let part = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let first = |b: u8| b.is_ascii_alphabetic() || b == b'_';
    loop {
        while bytes.get(at).copied().is_some_and(part) {
            at += 1;
        }
        // A dot continues the name only when another name follows it.
        let dotted = bytes.get(at) == Some(&b'.') && bytes.get(at + 1).copied().is_some_and(first);
        if !dotted {
            return at;
        }
        at += 1;
    }
}

fn unexpected(text: &str, at: usize) -> Problem {
    let c = text[at..].chars().next().unwrap_or(' ');
    let hint = match c {
        '&' => " (write `and`)",
        '|' => " (write `or`, or `abs(x)` for a magnitude)",
        '!' => " (write `not`)",
        '%' => " (write `mod(a, b)`)",
        _ => "",
    };
    Problem::error(
        "eq-syntax",
        at..at + c.len_utf8(),
        format!("`{c}` does not belong in an equation{hint}"),
    )
}
