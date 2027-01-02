//! Tokens to a syntax tree.
//!
//! ```text
//! block   := { [stmt] END }
//! stmt    := ['state' | 'next' | 'der'] name '=' expr
//! expr    := 'if' expr 'then' expr 'else' expr | or
//! or      := and { 'or' and }
//! and     := not { 'and' not }
//! not     := 'not' not | compare
//! compare := sum [ ('<' | '<=' | '>' | '>=' | '==' | '!=') sum ]
//! sum     := term { ('+' | '-') term }
//! term    := unary { ('*' | '/') unary }
//! unary   := '-' unary | power
//! power   := primary [ '^' whole-number ]
//! primary := number | 'true' | 'false' | name | name '(' expr { ',' expr } ')' | '(' expr ')'
//! ```
//!
//! `-x^2` is `-(x^2)`, as in mathematics. A comparison does not chain:
//! `0 < x < 1` is refused with the spelling that works.

use crate::ast::{BinOp, Expr, ExprKind, Stmt, StmtKind};
use crate::lex::{KEYWORDS, Tok, tokens};
use crate::{Problem, Span};

/// Longest text of one block or expression, in bytes.
pub const MAX_TEXT: usize = 64 * 1024;
/// Deepest nesting of one expression.
pub const MAX_DEPTH: usize = 32;
/// Tallest syntax tree: also the longest chain of one operator, such as
/// the number of terms in a sum written without brackets.
pub const MAX_HEIGHT: u32 = 100;
/// Most syntax nodes in one text.
pub const MAX_NODES: usize = 16 * 1024;
/// Largest whole exponent of `^`.
pub const MAX_POWER: u32 = 16;

type Parsed<T> = Result<T, Problem>;

struct Parser {
    toks: Vec<(Tok, Span)>,
    at: usize,
    end: usize,
    nodes: usize,
}

/// What a block of equations parsed to.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BlockText {
    pub stmts: Vec<Stmt>,
    pub problems: Vec<Problem>,
    /// Names that an unreadable equation may have been about, so that
    /// nothing is said of their having no value.
    pub broken: Vec<String>,
}

/// Parses a block of equations. Every equation that parses is returned
/// beside the problems of those that do not, so an editor can keep
/// checking the rest of a block while one line is half typed.
#[must_use]
pub fn parse_block(text: &str) -> BlockText {
    let mut out = BlockText::default();
    let mut p = match Parser::new(text) {
        Ok(p) => p,
        Err(e) => {
            out.problems.push(e);
            let word = |c: char| !(c.is_ascii_alphanumeric() || c == '_');
            out.broken = text.split(word).map(str::to_owned).collect();
            return out;
        }
    };
    while p.at < p.toks.len() {
        if p.eat_end() {
            continue;
        }
        let start = p.at;
        match p.stmt() {
            Ok(s) => out.stmts.push(s),
            Err(e) => {
                out.problems.push(e);
                let words = p.toks[start..].iter().map_while(|(t, _)| match t {
                    Tok::Word(w) => Some(w.clone()),
                    _ => None,
                });
                out.broken.extend(words);
                p.skip_statement();
            }
        }
    }
    out
}

/// Parses one expression, which must be the whole text.
///
/// # Errors
///
/// The first problem in the text.
pub fn parse_expr(text: &str) -> Parsed<Expr> {
    let mut p = Parser::new(text)?;
    while p.eat_end() {}
    let e = p.expr(0)?;
    while p.eat_end() {}
    match p.peek() {
        None => Ok(e),
        Some(_) => Err(p.trailing()),
    }
}

/// The names and bodies of a function definition `name(a, b) = expr`.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionText {
    pub name: String,
    pub name_span: Span,
    pub params: Vec<String>,
    pub body: Expr,
}

/// Parses a function definition `name(a, b) = expr`.
///
/// # Errors
///
/// The first problem in the text.
pub fn parse_function(text: &str) -> Parsed<FunctionText> {
    let mut p = Parser::new(text)?;
    while p.eat_end() {}
    let (name, name_span) = p.new_name("a function")?;
    p.expect("(")?;
    let mut params = vec![p.new_name("an argument")?.0];
    while p.eat(",") {
        params.push(p.new_name("an argument")?.0);
    }
    p.expect(")")?;
    p.expect("=")?;
    let body = p.expr(0)?;
    while p.eat_end() {}
    if p.peek().is_some() {
        return Err(p.trailing());
    }
    Ok(FunctionText {
        name,
        name_span,
        params,
        body,
    })
}

fn compare_op(sym: &str) -> Option<BinOp> {
    Some(match sym {
        "<" => BinOp::Lt,
        "<=" => BinOp::Le,
        ">" => BinOp::Gt,
        ">=" => BinOp::Ge,
        "==" => BinOp::Eq,
        "!=" => BinOp::Ne,
        _ => return None,
    })
}

impl Parser {
    fn new(text: &str) -> Parsed<Self> {
        if text.len() > MAX_TEXT {
            return Err(Problem::error(
                "eq-too-large",
                0..0,
                format!("the text is longer than {MAX_TEXT} bytes"),
            ));
        }
        Ok(Self {
            toks: tokens(text)?,
            at: 0,
            end: text.len(),
            nodes: 0,
        })
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at).map(|(t, _)| t)
    }

    /// The span of the next token, or the end of the text.
    fn here(&self) -> Span {
        self.toks
            .get(self.at)
            .map_or(self.end..self.end, |(_, s)| s.clone())
    }

    fn eat(&mut self, sym: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Sym(s)) if *s == sym);
        self.at += usize::from(hit);
        hit
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Word(w)) if w == word);
        self.at += usize::from(hit);
        hit
    }

    fn eat_end(&mut self) -> bool {
        let hit = matches!(self.peek(), Some(Tok::End));
        self.at += usize::from(hit);
        hit
    }

    fn skip_statement(&mut self) {
        while self.at < self.toks.len() && !self.eat_end() {
            self.at += 1;
        }
    }

    fn found(&self) -> String {
        match self.peek() {
            None | Some(Tok::End) => "the equation ends here".to_owned(),
            Some(Tok::Num(v)) => format!("found `{v}`"),
            Some(Tok::Word(w)) => format!("found `{w}`"),
            Some(Tok::Sym(s)) => format!("found `{s}`"),
        }
    }

    fn wanted(&self, what: &str) -> Problem {
        Problem::error(
            "eq-syntax",
            self.here(),
            format!("{what} is missing: {}", self.found()),
        )
    }

    fn trailing(&self) -> Problem {
        let msg = match self.peek() {
            Some(Tok::Sym(")")) => "this `)` has no `(`".to_owned(),
            Some(Tok::Sym("=")) => "a comparison is written `==`".to_owned(),
            Some(Tok::Num(_) | Tok::Word(_) | Tok::Sym("(")) => {
                format!("an operator is missing: {}", self.found())
            }
            _ => format!("the expression should end before this: {}", self.found()),
        };
        Problem::error("eq-syntax", self.here(), msg)
    }

    fn expect(&mut self, sym: &str) -> Parsed<()> {
        if self.eat(sym) {
            Ok(())
        } else {
            Err(self.wanted(&format!("`{sym}`")))
        }
    }

    fn expect_word(&mut self, word: &str) -> Parsed<()> {
        if self.eat_word(word) {
            Ok(())
        } else {
            Err(self.wanted(&format!("`{word}`")))
        }
    }

    /// A name being defined: undotted and not a keyword.
    fn new_name(&mut self, what: &str) -> Parsed<(String, Span)> {
        let span = self.here();
        let Some(Tok::Word(w)) = self.peek() else {
            return Err(self.wanted(&format!("{what} name")));
        };
        let w = w.clone();
        if KEYWORDS.contains(&w.as_str()) {
            return Err(Problem::error(
                "eq-reserved",
                span,
                format!("`{w}` is a word of the language and cannot name {what}"),
            ));
        }
        if w.contains('.') {
            return Err(Problem::error(
                "eq-syntax",
                span,
                format!("`{w}` cannot be defined here: a block defines its own names only"),
            ));
        }
        self.at += 1;
        Ok((w, span))
    }

    fn stmt(&mut self) -> Parsed<Stmt> {
        let kind = if self.eat_word("state") {
            StmtKind::State
        } else if self.eat_word("next") {
            StmtKind::Next
        } else if self.eat_word("der") {
            StmtKind::Der
        } else {
            StmtKind::Let
        };
        let (name, name_span) = self.new_name("a value")?;
        self.expect("=")?;
        let expr = self.expr(0)?;
        if self.peek().is_some() && !self.eat_end() {
            return Err(self.trailing());
        }
        Ok(Stmt {
            kind,
            name,
            name_span,
            expr,
        })
    }

    fn node(&mut self, kind: ExprKind, span: Span) -> Parsed<Expr> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return Err(Problem::error(
                "eq-too-large",
                span,
                format!("more than {MAX_NODES} terms in one text"),
            ));
        }
        let height = kind.parts_height() + 1;
        if height > MAX_HEIGHT {
            return Err(Problem::error(
                "eq-too-deep",
                span,
                format!("more than {MAX_HEIGHT} operations in a row: give parts of it a name"),
            ));
        }
        Ok(Expr { kind, span, height })
    }

    fn bin(&mut self, op: BinOp, a: Expr, b: Expr) -> Parsed<Expr> {
        let span = a.span.start..b.span.end;
        self.node(ExprKind::Bin(op, Box::new(a), Box::new(b)), span)
    }

    fn deeper(&self, depth: usize) -> Parsed<usize> {
        if depth >= MAX_DEPTH {
            return Err(Problem::error(
                "eq-too-deep",
                self.here(),
                format!("nested more than {MAX_DEPTH} deep"),
            ));
        }
        Ok(depth + 1)
    }

    fn expr(&mut self, depth: usize) -> Parsed<Expr> {
        let depth = self.deeper(depth)?;
        let start = self.here().start;
        if !self.eat_word("if") {
            return self.or(depth);
        }
        let c = self.expr(depth)?;
        self.expect_word("then")?;
        let a = self.expr(depth)?;
        self.expect_word("else")?;
        let b = self.expr(depth)?;
        let span = start..b.span.end;
        self.node(ExprKind::If(Box::new(c), Box::new(a), Box::new(b)), span)
    }

    fn or(&mut self, depth: usize) -> Parsed<Expr> {
        let mut left = self.and(depth)?;
        while self.eat_word("or") {
            let right = self.and(depth)?;
            left = self.bin(BinOp::Or, left, right)?;
        }
        Ok(left)
    }

    fn and(&mut self, depth: usize) -> Parsed<Expr> {
        let mut left = self.not(depth)?;
        while self.eat_word("and") {
            let right = self.not(depth)?;
            left = self.bin(BinOp::And, left, right)?;
        }
        Ok(left)
    }

    fn not(&mut self, depth: usize) -> Parsed<Expr> {
        let start = self.here().start;
        if !self.eat_word("not") {
            return self.compare(depth);
        }
        let depth = self.deeper(depth)?;
        let a = self.not(depth)?;
        let span = start..a.span.end;
        self.node(ExprKind::Not(Box::new(a)), span)
    }

    fn compare(&mut self, depth: usize) -> Parsed<Expr> {
        let left = self.sum(depth)?;
        let Some(op) = self.eat_compare() else {
            return Ok(left);
        };
        let right = self.sum(depth)?;
        let whole = self.bin(op, left, right)?;
        let span = self.here();
        if self.eat_compare().is_some() {
            return Err(Problem::error(
                "eq-syntax",
                span,
                "comparisons do not chain: write `0 < x and x < 1`",
            ));
        }
        Ok(whole)
    }

    fn eat_compare(&mut self) -> Option<BinOp> {
        let Some(Tok::Sym(s)) = self.peek() else {
            return None;
        };
        let op = compare_op(s)?;
        self.at += 1;
        Some(op)
    }

    fn sum(&mut self, depth: usize) -> Parsed<Expr> {
        let mut left = self.term(depth)?;
        loop {
            let op = if self.eat("+") {
                BinOp::Add
            } else if self.eat("-") {
                BinOp::Sub
            } else {
                return Ok(left);
            };
            let right = self.term(depth)?;
            left = self.bin(op, left, right)?;
        }
    }

    fn term(&mut self, depth: usize) -> Parsed<Expr> {
        let mut left = self.unary(depth)?;
        loop {
            let op = if self.eat("*") {
                BinOp::Mul
            } else if self.eat("/") {
                BinOp::Div
            } else {
                return Ok(left);
            };
            let right = self.unary(depth)?;
            left = self.bin(op, left, right)?;
        }
    }

    fn unary(&mut self, depth: usize) -> Parsed<Expr> {
        let start = self.here().start;
        if !self.eat("-") {
            return self.power(depth);
        }
        let depth = self.deeper(depth)?;
        let a = self.unary(depth)?;
        let span = start..a.span.end;
        // A minus in front of a literal is part of the number.
        let kind = match a.kind {
            ExprKind::Num(v) => ExprKind::Num(-v),
            _ => ExprKind::Neg(Box::new(a)),
        };
        self.node(kind, span)
    }

    fn power(&mut self, depth: usize) -> Parsed<Expr> {
        let base = self.primary(depth)?;
        if !self.eat("^") {
            return Ok(base);
        }
        let at = self.here();
        let n = match self.peek() {
            Some(Tok::Num(v)) if v.fract() == 0.0 && *v <= f64::from(MAX_POWER) => *v as u32,
            _ => {
                return Err(Problem::error(
                    "eq-power",
                    at,
                    format!(
                        "`^` takes a whole number from 0 to {MAX_POWER}; otherwise use pow(a, b)"
                    ),
                ));
            }
        };
        self.at += 1;
        let span = base.span.start..at.end;
        self.node(ExprKind::Pow(Box::new(base), n), span)
    }

    fn primary(&mut self, depth: usize) -> Parsed<Expr> {
        let span = self.here();
        match self.peek().cloned() {
            Some(Tok::Num(v)) => {
                self.at += 1;
                self.node(ExprKind::Num(v), span)
            }
            Some(Tok::Sym("(")) => {
                self.at += 1;
                let mut inner = self.expr(depth)?;
                let end = self.here().end;
                self.expect(")")?;
                inner.span = span.start..end;
                Ok(inner)
            }
            Some(Tok::Word(w)) => self.word(w, span, depth),
            _ => Err(self.wanted("a number, a name or `(`")),
        }
    }

    fn word(&mut self, w: String, span: Span, depth: usize) -> Parsed<Expr> {
        match w.as_str() {
            "true" | "false" => {
                self.at += 1;
                return self.node(ExprKind::Bool(w == "true"), span);
            }
            "if" => return self.expr(depth),
            "pi" | "dt" => {}
            k if KEYWORDS.contains(&k) => {
                return Err(self.wanted("a number, a name or `(`"));
            }
            _ => {}
        }
        self.at += 1;
        if !self.eat("(") {
            return self.node(ExprKind::Name(w), span);
        }
        let mut args = vec![self.expr(depth)?];
        while self.eat(",") {
            args.push(self.expr(depth)?);
        }
        let end = self.here().end;
        self.expect(")")?;
        self.node(ExprKind::Call(w, args), span.start..end)
    }
}
