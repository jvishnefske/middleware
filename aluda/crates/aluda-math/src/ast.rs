//! The syntax tree of expressions and equation blocks.

use crate::Span;

/// A two-operand operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

impl BinOp {
    /// The operator as it is written.
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::And => "and",
            Self::Or => "or",
        }
    }
}

/// What an expression is.
#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    /// A number.
    Num(f64),
    /// `true` or `false`.
    Bool(bool),
    /// A name, possibly dotted (`plant.x`).
    Name(String),
    /// `-a`.
    Neg(Box<Expr>),
    /// `not a`.
    Not(Box<Expr>),
    /// `a op b`.
    Bin(BinOp, Box<Expr>, Box<Expr>),
    /// `a ^ n` with a whole number `n` from 0 to [`crate::parse::MAX_POWER`].
    Pow(Box<Expr>, u32),
    /// `name(args)`.
    Call(String, Vec<Expr>),
    /// `if c then a else b`.
    If(Box<Expr>, Box<Expr>, Box<Expr>),
}

/// An expression and where it was written.
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
    /// How many expressions deep the tree is here, bounded by the parser
    /// ([`crate::parse::MAX_HEIGHT`]) so that walking it cannot run out of
    /// stack.
    pub height: u32,
}

/// What an equation defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StmtKind {
    /// `name = expr`: an output or a local value of this step.
    Let,
    /// `state name = expr`: a remembered value and what it starts at.
    State,
    /// `next name = expr`: a state's value at the next sample.
    Next,
    /// `der name = expr`: a state's time derivative.
    Der,
}

impl StmtKind {
    /// The keyword in front of the name, with its space.
    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Let => "",
            Self::State => "state ",
            Self::Next => "next ",
            Self::Der => "der ",
        }
    }
}

/// One equation.
#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub name: String,
    pub name_span: Span,
    pub expr: Expr,
}

impl ExprKind {
    /// The height of the tallest part.
    pub(crate) fn parts_height(&self) -> u32 {
        match self {
            Self::Num(_) | Self::Bool(_) | Self::Name(_) => 0,
            Self::Neg(a) | Self::Not(a) | Self::Pow(a, _) => a.height,
            Self::Bin(_, a, b) => a.height.max(b.height),
            Self::Call(_, args) => args.iter().map(|a| a.height).max().unwrap_or(0),
            Self::If(c, a, b) => c.height.max(a.height).max(b.height),
        }
    }
}

impl Expr {
    /// Every name the expression uses, in order of appearance.
    pub fn names(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.visit(&mut |e| {
            if let ExprKind::Name(n) = &e.kind {
                out.push(n.as_str());
            }
        });
        out
    }

    /// Every function the expression calls, in order of appearance.
    pub fn calls(&self) -> Vec<(&str, &Span)> {
        let mut out = Vec::new();
        self.visit(&mut |e| {
            if let ExprKind::Call(n, _) = &e.kind {
                out.push((n.as_str(), &e.span));
            }
        });
        out
    }

    /// Calls `f` on this expression and then on its parts, left to right.
    pub fn visit<'a>(&'a self, f: &mut impl FnMut(&'a Expr)) {
        // A dyn inner function: a generic one would recurse in its type.
        fn go<'a>(e: &'a Expr, f: &mut dyn FnMut(&'a Expr)) {
            f(e);
            match &e.kind {
                ExprKind::Num(_) | ExprKind::Bool(_) | ExprKind::Name(_) => {}
                ExprKind::Neg(a) | ExprKind::Not(a) | ExprKind::Pow(a, _) => go(a, f),
                ExprKind::Bin(_, a, b) => {
                    go(a, f);
                    go(b, f);
                }
                ExprKind::Call(_, args) => args.iter().for_each(|a| go(a, f)),
                ExprKind::If(c, a, b) => {
                    go(c, f);
                    go(a, f);
                    go(b, f);
                }
            }
        }
        go(self, f);
    }
}
