//! The language a model's behaviour is written in: equations, functions
//! and common math over `f64`.
//!
//! ```text
//! # a PI speed controller
//! err   = target - speed
//! state integ = 0
//! next  integ = clamp(integ + ki * err * dt, -1, 1)
//! duty  = clamp(kp * err + integ, 0, 1)
//! ```
//!
//! The pipeline is one direction and every stage is total:
//!
//! 1. [`parse`] turns text into statements with byte spans ([`ast`]);
//! 2. [`block`] resolves names, checks types and units, inlines functions
//!    and orders the equations, giving a [`dag::Dag`] of shared nodes plus
//!    the list of places where a value is only defined under a condition
//!    ([`block::Site`]: a divisor, a square root, a logarithm);
//! 3. [`lower`] turns the graph into a [`wire_core::real::Program`], the
//!    one representation the simulator interprets and the payload compiler
//!    emits operation for operation;
//! 4. [`interval`] bounds every node of the same graph over a box of
//!    inputs, with outward rounding.
//!
//! What the language leaves out is what would make those stages partial:
//! no recursion (functions are inlined, so the call graph must be
//! acyclic), no loops, no allocation, and memory only through `state`
//! with an initial value, so the state of a block has a size known here.
#![forbid(unsafe_code)]

pub mod ast;
pub mod block;
pub mod builtin;
pub mod dag;
pub mod functions;
pub mod interval;
pub mod lex;
pub mod lower;
pub mod parse;
pub mod units;

use core::ops::Range;

/// A byte range of the text an item was read from.
pub type Span = Range<usize>;

/// Something wrong (or doubtful) in an equation, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// A stable machine-readable code, e.g. `"eq-unknown-name"`.
    pub code: &'static str,
    /// Whether the text cannot be used as it stands.
    pub error: bool,
    /// Where in the text.
    pub span: Span,
    /// What is wrong, in plain words.
    pub msg: String,
}

impl Problem {
    /// A problem that stops the model from being used.
    #[must_use]
    pub fn error(code: &'static str, span: Span, msg: impl Into<String>) -> Self {
        Self {
            code,
            error: true,
            span,
            msg: msg.into(),
        }
    }

    /// A problem worth showing that does not stop anything.
    #[must_use]
    pub fn warning(code: &'static str, span: Span, msg: impl Into<String>) -> Self {
        Self {
            code,
            error: false,
            span,
            msg: msg.into(),
        }
    }
}
