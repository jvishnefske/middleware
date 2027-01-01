//! One component's equations, resolved and checked: [`Block`].
//!
//! [`build`] takes the text of a component with its ports, parameters and
//! contract and gives the graph of what one step computes. The equations
//! are declarative: they may be written in any order and are ordered here
//! by what reads what, and a loop that does not pass through a `state` is
//! refused with the loop spelled out.
//!
//! # The step a block takes
//!
//! A sampled block runs its step only when the step is known to make
//! sense ([`Block::ok`]): every input is an ordinary number, every input
//! is inside its declared range, every `requires` holds, and every result
//! is an ordinary number. Otherwise its outputs are their declared `safe`
//! values and its states stay as they were. That guard is part of the
//! graph, so it is simulated and deployed like the rest, and it is why
//! what is proved under `requires` is not lost when an input breaks it.
//!
//! An output that reads states only does not wait for the inputs, not
//! even through the guard: it is the block's memory of earlier steps, and
//! what lets two blocks feed each other.

use std::collections::BTreeMap;

use crate::ast::{BinOp, Expr, ExprKind, Stmt, StmtKind};
use crate::builtin::{self, Builtin};
use crate::dag::{Dag, Id, Node};
use crate::functions::{Functions, call_problem};
use crate::parse::{parse_block, parse_expr};
use crate::units::{Dim, Unit};
use crate::{Problem, Span};

/// Most equations in one block.
pub const MAX_EQUATIONS: usize = 512;
/// Most nodes one block may come to.
pub const MAX_BLOCK_NODES: usize = 16_000;
/// Most expressions visited while inlining functions.
const MAX_WORK: usize = 200_000;
/// Largest angle, in radians, for which the one sine every target
/// computes is accurate (`wire_core::real::sin_program`).
pub const MAX_ANGLE: f64 = 1e5;

/// A port of a block.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PortDecl {
    pub name: String,
    pub unit: Option<String>,
    /// Whether the port carries a condition (1 or 0 on the wire).
    pub boolean: bool,
    /// The values allowed on the port: assumed of an input (and checked as
    /// it arrives), promised of an output (and proved).
    pub range: Option<(f64, f64)>,
    /// What an output carries when the step cannot be taken.
    pub safe: f64,
}

/// A parameter of a block.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ParamDecl {
    pub name: String,
    pub value: f64,
    pub unit: Option<String>,
    /// The values the parameter may be tuned to. The proofs cover all of
    /// them; without a range they cover the value alone.
    pub range: Option<(f64, f64)>,
}

/// How a block meets time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Timing {
    /// A step every `dt` seconds; states move by `next`.
    Sampled { dt: f64 },
    /// Integrated; states move by `der`.
    Continuous,
}

/// Everything [`build`] reads.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub inputs: &'a [PortDecl],
    pub outputs: &'a [PortDecl],
    pub params: &'a [ParamDecl],
    pub timing: Timing,
    pub equations: &'a str,
    pub requires: &'a [String],
    pub ensures: &'a [String],
    pub invariants: &'a [String],
    pub functions: &'a Functions,
}

/// Which text a problem or a proof obligation belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    Equations,
    Requires(usize),
    Ensures(usize),
    Invariant(usize),
}

/// What must be true where a value is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteKind {
    /// A divisor must not be zero.
    Divisor,
    /// A square root's argument must not be negative.
    SquareRoot,
    /// A logarithm's argument must be above zero.
    Logarithm,
    /// An arcsine's argument must be within -1 and 1.
    UnitRange,
    /// An angle must be within [`MAX_ANGLE`].
    Angle,
    /// A lower limit must not be above the upper one.
    Limits,
}

impl SiteKind {
    /// What is asked, in plain words.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Divisor => "never divides by zero",
            Self::SquareRoot => "never takes the square root of a negative number",
            Self::Logarithm => "never takes the logarithm of zero or less",
            Self::UnitRange => "stays within -1 and 1, where asin and acos exist",
            Self::Angle => "keeps the angle within 100000 rad, where sine and cosine are accurate",
            Self::Limits => "keeps the lower limit at or below the upper one",
        }
    }
}

/// A place in the equations where a value exists only under a condition.
#[derive(Debug, Clone, PartialEq)]
pub struct Site {
    pub kind: SiteKind,
    pub place: Place,
    pub span: Span,
    /// The value being defined when the site was reached.
    pub within: String,
    /// When the value is used at all (the `if` branches around it).
    pub path: Id,
    /// What must hold there.
    pub goal: Id,
}

/// A clause of the contract.
#[derive(Debug, Clone, PartialEq)]
pub struct Clause {
    pub place: Place,
    pub text: String,
    pub id: Id,
}

/// A remembered value.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub name: String,
    pub boolean: bool,
    /// What it starts at, over the parameters.
    pub init: Id,
    /// Its next value (sampled) or its time derivative (continuous).
    pub next: Id,
    /// As `next`, before the guard: what the equation says.
    pub raw: Id,
}

/// An output.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub name: String,
    /// The value that leaves the block, guard included.
    pub id: Id,
    /// What the equation says, before the guard.
    pub raw: Id,
    /// That `raw` is inside the port's declared range, when it has one.
    pub in_range: Option<Id>,
    /// Whether the value depends on an input of the same step.
    pub feedthrough: Vec<usize>,
}

/// A block's step as a graph.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub dag: Dag,
    pub timing: Timing,
    pub inputs: Vec<PortDecl>,
    pub outputs: Vec<Output>,
    pub output_ports: Vec<PortDecl>,
    pub params: Vec<ParamDecl>,
    pub states: Vec<State>,
    /// The declared input ranges and the `requires` clauses, as one
    /// condition.
    pub assumed: Id,
    /// Whether this step is taken.
    pub ok: Id,
    pub requires: Vec<Clause>,
    pub ensures: Vec<Clause>,
    pub invariants: Vec<Clause>,
    pub sites: Vec<Site>,
    /// Named values of a step that are neither outputs nor states.
    pub locals: Vec<(String, Id)>,
}

/// Problems with the text each one is in.
pub type Problems = Vec<(Place, Problem)>;

/// Resolves and checks a block.
///
/// Warnings come back beside the block.
///
/// # Errors
///
/// Every problem found, warnings included, when at least one is an error.
pub fn build(source: &Source<'_>) -> Result<(Block, Problems), Problems> {
    let mut b = Builder::new(source);
    let block = b.run();
    b.problems.sort_by_key(|(place, p)| (*place, p.span.start));
    match block {
        Some(block) if !b.problems.iter().any(|(_, p)| p.error) => Ok((block, b.problems)),
        _ => Err(b.problems),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Value {
    id: Id,
    boolean: bool,
    dim: Dim,
}

/// What a name stands for while an expression is read.
type Scope = BTreeMap<String, Value>;

struct Builder<'a> {
    src: &'a Source<'a>,
    dag: Dag,
    problems: Problems,
    sites: Vec<Site>,
    /// Names with their values, filled in dependency order.
    scope: Scope,
    /// Names whose equation failed: using them is not a second mistake.
    broken: Vec<String>,
    place: Place,
    within: String,
    path: Id,
    /// The call being inlined: problems inside a function point at it.
    call: Option<(Span, String)>,
    work: usize,
}

/// An expression could not be read; the problem is already recorded.
struct Failed;
type Read<T> = Result<T, Failed>;

struct Parts<'t> {
    lets: Vec<&'t Stmt>,
    states: Vec<(&'t Stmt, Option<&'t Stmt>)>,
}

impl<'a> Builder<'a> {
    fn new(src: &'a Source<'a>) -> Self {
        let mut dag = Dag::new();
        let path = dag.truth(true);
        Self {
            src,
            dag,
            problems: Vec::new(),
            sites: Vec::new(),
            scope: Scope::new(),
            broken: Vec::new(),
            place: Place::Equations,
            within: String::new(),
            path,
            call: None,
            work: 0,
        }
    }

    fn report(&mut self, p: Problem) {
        self.problems.push((self.place, p));
    }

    /// Records an error at `span`, or at the call when inlining.
    fn fail<T>(&mut self, code: &'static str, span: &Span, msg: impl Into<String>) -> Read<T> {
        let p = match &self.call {
            Some((at, f)) => Problem::error(code, at.clone(), format!("in `{f}`: {}", msg.into())),
            None => Problem::error(code, span.clone(), msg),
        };
        self.report(p);
        Err(Failed)
    }

    fn run(&mut self) -> Option<Block> {
        let text = parse_block(self.src.equations);
        text.problems.into_iter().for_each(|p| self.report(p));
        self.broken = text.broken;
        let stmts = text.stmts;
        if stmts.len() > MAX_EQUATIONS {
            self.report(Problem::error(
                "eq-too-large",
                0..0,
                format!("a block has at most {MAX_EQUATIONS} equations"),
            ));
            return None;
        }
        self.declare_ports_and_params();
        let parts = self.split(&stmts);
        let inits = self.declare_states(&parts);
        self.solve_lets(&parts);
        let nexts = self.read_nexts(&parts);
        let raws = self.find_outputs(&parts);
        let requires = self.clauses(self.src.requires, Place::Requires);
        let ensures = self.clauses(self.src.ensures, Place::Ensures);
        let invariants = self.clauses(self.src.invariants, Place::Invariant);
        self.check_clause_names();
        self.warn_unused(&parts);
        if self.dag.nodes().len() > MAX_BLOCK_NODES {
            self.report(Problem::error(
                "eq-too-large",
                0..0,
                format!("the equations come to more than {MAX_BLOCK_NODES} operations"),
            ));
        }
        if self.problems.iter().any(|(_, p)| p.error) {
            return None;
        }
        let states: Vec<State> = parts
            .states
            .iter()
            .zip(inits.iter().zip(&nexts))
            .filter_map(|((s, _), (init, next))| {
                let (init, next) = ((*init)?, (*next)?);
                Some(State {
                    name: s.name.clone(),
                    boolean: init.boolean,
                    init: init.id,
                    next: next.id,
                    raw: next.id,
                })
            })
            .collect();
        let raws: Option<Vec<Id>> = raws.into_iter().collect();
        let locals = parts
            .lets
            .iter()
            .filter(|s| !self.src.outputs.iter().any(|o| o.name == s.name))
            .filter_map(|s| Some((s.name.clone(), self.scope.get(&s.name)?.id)))
            .collect();
        let block = self.assemble(states, &raws?, requires, ensures, invariants, locals);
        self.check_starts(&block, &parts);
        Some(block)
    }

    /// A state starts at an ordinary number, or nothing computed from it
    /// would be one.
    fn check_starts(&mut self, block: &Block, parts: &Parts<'_>) {
        let params: Vec<f64> = self.src.params.iter().map(|p| p.value).collect();
        let starts = crate::lower::starts(block, &params);
        for (start, (s, _)) in starts.iter().zip(&parts.states) {
            if !start.is_finite() {
                self.report(Problem::error(
                    "eq-start",
                    s.expr.span.clone(),
                    format!(
                        "state `{}` would start at {start}, which is not an ordinary number",
                        s.name
                    ),
                ));
            }
        }
    }

    fn declare_ports_and_params(&mut self) {
        let src = self.src;
        for (k, p) in src.inputs.iter().enumerate() {
            let mut id = self.dag.add(Node::Input(k as u32));
            if p.boolean {
                let zero = self.dag.num(0.0);
                let is_zero = self.dag.add(Node::Eq(id, zero));
                id = self.dag.not(is_zero);
            }
            let v = Value {
                id,
                boolean: p.boolean,
                dim: Dim::declared(p.unit.as_deref()),
            };
            self.scope.insert(p.name.clone(), v);
        }
        for (k, p) in src.params.iter().enumerate() {
            let id = self.dag.add(Node::Param(k as u32));
            let v = Value {
                id,
                boolean: false,
                dim: Dim::declared(p.unit.as_deref()),
            };
            if self.scope.insert(p.name.clone(), v).is_some() {
                self.report(Problem::error(
                    "eq-duplicate",
                    0..0,
                    format!("`{}` is both an input and a parameter", p.name),
                ));
            }
        }
    }

    /// Sorts the equations into values and states, refusing doubles and
    /// equations of the wrong kind for the block's timing.
    fn split<'t>(&mut self, stmts: &'t [Stmt]) -> Parts<'t> {
        let mut defined: BTreeMap<&str, &Stmt> = BTreeMap::new();
        let mut moves: BTreeMap<&str, &Stmt> = BTreeMap::new();
        for s in stmts {
            let table = match s.kind {
                StmtKind::Let | StmtKind::State => &mut defined,
                StmtKind::Next | StmtKind::Der => &mut moves,
            };
            let taken = self.scope.contains_key(&s.name)
                && matches!(s.kind, StmtKind::Let | StmtKind::State);
            if taken || table.contains_key(s.name.as_str()) {
                let what = if taken {
                    "is an input or a parameter and cannot be given a value here"
                } else {
                    "has two equations"
                };
                self.report(Problem::error(
                    "eq-duplicate",
                    s.name_span.clone(),
                    format!("`{}{}` {what}", s.kind.prefix(), s.name),
                ));
                continue;
            }
            table.insert(&s.name, s);
        }
        self.check_moves(&defined, &moves);
        let in_order = |kind| {
            let defined = &defined;
            stmts.iter().filter(move |s| {
                s.kind == kind && defined.get(s.name.as_str()).is_some_and(|d| *d == *s)
            })
        };
        let lets = in_order(StmtKind::Let).collect();
        let states = in_order(StmtKind::State)
            .map(|s| (s, moves.get(s.name.as_str()).copied()))
            .collect();
        Parts { lets, states }
    }

    fn check_moves(&mut self, defined: &BTreeMap<&str, &Stmt>, moves: &BTreeMap<&str, &Stmt>) {
        let (right, wrong, why) = match self.src.timing {
            Timing::Sampled { .. } => (
                StmtKind::Next,
                StmtKind::Der,
                "this component runs at a sample time, so a state moves by `next`",
            ),
            Timing::Continuous => (
                StmtKind::Der,
                StmtKind::Next,
                "this component is continuous, so a state moves by `der` \
                 (give it a `sample_ms` to use `next`)",
            ),
        };
        for s in moves.values() {
            if s.kind == wrong {
                self.report(Problem::error("eq-timing", s.name_span.clone(), why));
            }
            if defined.get(s.name.as_str()).map(|d| d.kind) != Some(StmtKind::State) {
                self.report(Problem::error(
                    "eq-not-a-state",
                    s.name_span.clone(),
                    format!(
                        "`{0}` is not a state: declare it with `state {0} = <start value>`",
                        s.name
                    ),
                ));
            }
        }
        for s in defined.values() {
            if s.kind == StmtKind::State && !moves.contains_key(s.name.as_str()) {
                self.report(Problem::warning(
                    "eq-state-never-moves",
                    s.name_span.clone(),
                    format!(
                        "state `{0}` has no `{1}{0} = ...`, so it keeps its start value",
                        s.name,
                        right.prefix()
                    ),
                ));
            }
        }
    }

    /// Reads the start values and puts every state in scope.
    fn declare_states(&mut self, parts: &Parts<'_>) -> Vec<Option<Value>> {
        let mut inits = Vec::new();
        for (s, _) in &parts.states {
            self.within = s.name.clone();
            let allowed = |n: &str| self.src.params.iter().any(|p| p.name == n) || n == "pi";
            let stray = s.expr.names().into_iter().find(|n| !allowed(n));
            let init = match stray {
                Some(n) => {
                    let msg = format!(
                        "the start value of `{}` can use only parameters and numbers, not `{n}`",
                        s.name
                    );
                    self.fail("eq-start-value", &s.expr.span, msg).ok()
                }
                None => self.expr(&s.expr, 0).ok(),
            };
            inits.push(init);
        }
        for (k, ((s, _), init)) in parts.states.iter().zip(&inits).enumerate() {
            let Some(init) = init else {
                self.broken.push(s.name.clone());
                continue;
            };
            let id = self.dag.add(Node::State(k as u32));
            let port = self.src.outputs.iter().find(|o| o.name == s.name);
            let declared = Dim::declared(port.and_then(|p| p.unit.as_deref()));
            let v = if init.boolean {
                let zero = self.dag.num(0.0);
                let is_zero = self.dag.add(Node::Eq(id, zero));
                Value {
                    id: self.dag.not(is_zero),
                    boolean: true,
                    dim: Dim::Unknown,
                }
            } else {
                Value {
                    id,
                    boolean: false,
                    dim: match init.dim {
                        Dim::Known(_) => init.dim,
                        _ => declared.join(Dim::Unknown),
                    },
                }
            };
            self.scope.insert(s.name.clone(), v);
        }
        inits
    }

    /// Reads the values in dependency order.
    fn solve_lets(&mut self, parts: &Parts<'_>) {
        let index: BTreeMap<&str, usize> = parts
            .lets
            .iter()
            .enumerate()
            .map(|(i, s)| (s.name.as_str(), i))
            .collect();
        let needs: Vec<Vec<usize>> = parts
            .lets
            .iter()
            .map(|s| {
                let mut n: Vec<usize> = s
                    .expr
                    .names()
                    .into_iter()
                    .filter_map(|n| index.get(n).copied())
                    .collect();
                n.sort_unstable();
                n.dedup();
                n
            })
            .collect();
        let mut done = vec![false; parts.lets.len()];
        loop {
            let ready: Vec<usize> = (0..done.len())
                .filter(|&i| !done[i] && needs[i].iter().all(|&n| done[n]))
                .collect();
            if ready.is_empty() {
                break;
            }
            for i in ready {
                done[i] = true;
                self.solve_one(parts.lets[i]);
            }
        }
        if let Some(first) = done.iter().position(|d| !d) {
            self.report_loop(parts, &needs, &done, first);
        }
    }

    fn solve_one(&mut self, s: &Stmt) {
        self.within = s.name.clone();
        let port = self.src.outputs.iter().find(|o| o.name == s.name);
        let Ok(mut v) = self.expr(&s.expr, 0) else {
            self.broken.push(s.name.clone());
            return;
        };
        if let Some(port) = port {
            v = self.as_port(v, port, &s.expr.span);
        }
        self.scope.insert(s.name.clone(), v);
    }

    /// Checks a value against the output port it drives; the declared unit
    /// wins for whoever reads the name next.
    fn as_port(&mut self, v: Value, port: &PortDecl, span: &Span) -> Value {
        let declared = Dim::declared(port.unit.as_deref());
        if v.boolean != port.boolean {
            let msg = if v.boolean {
                format!(
                    "`{}` is a condition: give the port `type = \"bool\"`, or write \
                     `if ... then 1 else 0`",
                    port.name
                )
            } else {
                format!(
                    "port `{}` is a bool, but its equation is a number",
                    port.name
                )
            };
            let _ = self.fail::<()>("eq-type", span, msg);
        } else if !v.dim.agrees(declared) {
            self.unit_warning(
                span,
                format!(
                    "`{}` is declared in {}, but its equation works out to {}",
                    port.name,
                    port.unit.as_deref().unwrap_or("?"),
                    v.dim
                ),
            );
        }
        Value {
            dim: match declared {
                Dim::Known(_) => declared,
                _ => v.dim,
            },
            ..v
        }
    }

    fn report_loop(
        &mut self,
        parts: &Parts<'_>,
        needs: &[Vec<usize>],
        done: &[bool],
        first: usize,
    ) {
        // Every unfinished equation needs another unfinished one, so this
        // walk must come back to somewhere it has been.
        let mut walk = vec![first];
        let mut at = first;
        while let Some(&next) = needs[at].iter().find(|&&n| !done[n]) {
            if let Some(from) = walk.iter().position(|&w| w == next) {
                walk.push(next);
                walk.drain(..from);
                break;
            }
            walk.push(next);
            at = next;
        }
        let names: Vec<&str> = walk.iter().map(|&i| parts.lets[i].name.as_str()).collect();
        self.report(Problem::error(
            "eq-loop",
            parts.lets[walk[0]].name_span.clone(),
            format!(
                "these equations need each other in the same step: {}. Put a `state` in the loop",
                names.join(" needs ")
            ),
        ));
        for (i, s) in parts.lets.iter().enumerate() {
            if !done[i] {
                self.broken.push(s.name.clone());
            }
        }
    }

    fn read_nexts(&mut self, parts: &Parts<'_>) -> Vec<Option<Value>> {
        let mut out = Vec::new();
        for (s, moved) in &parts.states {
            let Some(current) = self.scope.get(&s.name).copied() else {
                out.push(None);
                continue;
            };
            let continuous = self.src.timing == Timing::Continuous;
            let Some(m) = moved else {
                let still = if continuous {
                    Value {
                        id: self.dag.num(0.0),
                        ..current
                    }
                } else {
                    current
                };
                out.push(Some(still));
                continue;
            };
            self.within = s.name.clone();
            let Ok(v) = self.expr(&m.expr, 0) else {
                out.push(None);
                continue;
            };
            if v.boolean != current.boolean || (continuous && v.boolean) {
                let msg = format!(
                    "state `{}` starts as {} and cannot become {}",
                    s.name,
                    kind_of(current.boolean),
                    kind_of(v.boolean)
                );
                let _ = self.fail::<()>("eq-type", &m.expr.span, msg);
            }
            let want = if continuous {
                current.dim.over(Dim::declared(Some("s")))
            } else {
                current.dim
            };
            if !v.dim.agrees(want) {
                self.unit_warning(
                    &m.expr.span,
                    format!(
                        "`{}{}` should be in {want}, but its equation works out to {}",
                        m.kind.prefix(),
                        m.name,
                        v.dim
                    ),
                );
            }
            out.push(Some(v));
        }
        out
    }

    fn find_outputs(&mut self, parts: &Parts<'_>) -> Vec<Option<Id>> {
        let src = self.src;
        let mut out = Vec::new();
        for port in src.outputs {
            let Some(v) = self.scope.get(&port.name).copied() else {
                if !self.broken.contains(&port.name) {
                    self.report(Problem::error(
                        "eq-missing-output",
                        0..0,
                        format!("output `{}` has no equation", port.name),
                    ));
                }
                out.push(None);
                continue;
            };
            if let Some((s, _)) = parts.states.iter().find(|(s, _)| s.name == port.name) {
                self.as_port(v, port, &s.name_span);
            }
            if src.inputs.iter().any(|i| i.name == port.name) {
                self.report(Problem::error(
                    "eq-duplicate",
                    0..0,
                    format!("`{}` is both an input and an output", port.name),
                ));
            }
            out.push(Some(v.id));
        }
        out
    }

    /// Reads contract clauses. Each is its own text with its own place.
    fn clauses(&mut self, texts: &[String], place: impl Fn(usize) -> Place) -> Vec<Clause> {
        let mut out = Vec::new();
        for (i, text) in texts.iter().enumerate() {
            self.place = place(i);
            self.within.clear();
            let read = match parse_expr(text) {
                Ok(e) => self.expr(&e, 0).map(|v| (v, e.span)),
                Err(p) => {
                    self.report(p);
                    Err(Failed)
                }
            };
            if let Ok((v, span)) = read {
                if v.boolean {
                    out.push(Clause {
                        place: self.place,
                        text: text.trim().to_owned(),
                        id: v.id,
                    });
                } else {
                    let _ = self.fail::<()>(
                        "eq-type",
                        &span,
                        "a contract clause is a condition, such as `abs(x) <= 1`",
                    );
                }
            }
        }
        self.place = Place::Equations;
        out
    }

    /// `requires` may speak of inputs and parameters only, and an
    /// `invariant` of states and parameters only: the first is checked
    /// before the step is taken, the second between steps.
    fn check_clause_names(&mut self) {
        let src = self.src;
        let param = |n: &str| n == "pi" || n == "dt" || src.params.iter().any(|p| p.name == n);
        let input = |n: &str| src.inputs.iter().any(|p| p.name == n);
        let stmts = parse_block(src.equations).stmts;
        let state = |n: &str| {
            stmts
                .iter()
                .any(|s| s.kind == StmtKind::State && s.name == n)
        };
        let mut found = Vec::new();
        for (i, text) in src.requires.iter().enumerate() {
            let allowed = |n: &str| param(n) || input(n);
            found.extend(stray(text, allowed).map(|(n, span)| {
                let msg =
                    format!("`requires` can speak of inputs and parameters, and `{n}` is neither");
                (
                    Place::Requires(i),
                    Problem::error("contract-scope", span, msg),
                )
            }));
        }
        for (i, text) in src.invariants.iter().enumerate() {
            let allowed = |n: &str| param(n) || state(n);
            found.extend(stray(text, allowed).map(|(n, span)| {
                let msg =
                    format!("`invariant` can speak of states and parameters, and `{n}` is neither");
                (
                    Place::Invariant(i),
                    Problem::error("contract-scope", span, msg),
                )
            }));
        }
        self.problems.extend(found);
    }

    fn warn_unused(&mut self, parts: &Parts<'_>) {
        let src = self.src;
        let stmts = parse_block(src.equations).stmts;
        let mut used: Vec<String> = Vec::new();
        for s in &stmts {
            used.extend(s.expr.names().into_iter().map(str::to_owned));
        }
        for text in src.requires.iter().chain(src.ensures).chain(src.invariants) {
            if let Ok(e) = parse_expr(text) {
                used.extend(e.names().into_iter().map(str::to_owned));
            }
        }
        for s in &parts.lets {
            let output = src.outputs.iter().any(|o| o.name == s.name);
            if !output && !used.contains(&s.name) {
                self.report(Problem::warning(
                    "eq-unused",
                    s.name_span.clone(),
                    format!("nothing uses `{}`", s.name),
                ));
            }
        }
    }

    fn unit_warning(&mut self, span: &Span, msg: String) {
        let p = match &self.call {
            Some((at, f)) => {
                Problem::warning("unit-mismatch", at.clone(), format!("in `{f}`: {msg}"))
            }
            None => Problem::warning("unit-mismatch", span.clone(), msg),
        };
        self.report(p);
    }

    // ------------------------------------------------------ expressions

    fn expr(&mut self, e: &Expr, depth: usize) -> Read<Value> {
        self.work += 1;
        if self.work > MAX_WORK || self.dag.nodes().len() > MAX_BLOCK_NODES {
            return self.fail(
                "eq-too-large",
                &e.span,
                "the equations grow too large once functions are written out",
            );
        }
        match &e.kind {
            ExprKind::Num(v) => Ok(self.literal(*v)),
            ExprKind::Bool(b) => Ok(Value {
                id: self.dag.truth(*b),
                boolean: true,
                dim: Dim::Unknown,
            }),
            ExprKind::Name(n) => self.name(n, &e.span),
            ExprKind::Neg(a) => {
                let a = self.number(a, depth)?;
                let id = self.dag.add(Node::Neg(a.id));
                Ok(Value { id, ..a })
            }
            ExprKind::Not(a) => {
                let a = self.condition(a, depth)?;
                Ok(Value {
                    id: self.dag.not(a.id),
                    ..a
                })
            }
            ExprKind::Bin(op, a, b) => self.binary(*op, a, b, &e.span, depth),
            ExprKind::Pow(a, n) => self.power(a, *n, depth),
            ExprKind::Call(f, args) => self.call(f, args, e, depth),
            ExprKind::If(c, a, b) => self.choose(c, a, b, depth),
        }
    }

    fn literal(&mut self, v: f64) -> Value {
        Value {
            id: self.dag.num(v),
            boolean: false,
            dim: Dim::Literal,
        }
    }

    fn name(&mut self, n: &str, span: &Span) -> Read<Value> {
        if let Some(v) = self.scope.get(n) {
            return Ok(*v);
        }
        match n {
            "pi" => return Ok(self.literal(core::f64::consts::PI)),
            "dt" => {
                if let Timing::Sampled { dt } = self.src.timing {
                    return Ok(Value {
                        dim: Dim::declared(Some("s")),
                        ..self.literal(dt)
                    });
                }
                return self.fail(
                    "eq-timing",
                    span,
                    "`dt` is the sample time, and a continuous component has none",
                );
            }
            _ => {}
        }
        if self.broken.iter().any(|b| b == n) {
            return Err(Failed);
        }
        let close = self
            .scope
            .keys()
            .find(|k| close_spelling(k, n))
            .map(|k| format!("; did you mean `{k}`?"))
            .unwrap_or_default();
        self.fail(
            "eq-unknown-name",
            span,
            format!("`{n}` is not an input, a parameter, a state or a value defined here{close}"),
        )
    }

    fn number(&mut self, e: &Expr, depth: usize) -> Read<Value> {
        let v = self.expr(e, depth)?;
        if v.boolean {
            return self.fail(
                "eq-type",
                &e.span,
                "a number is needed here, and this is a condition (write `if ... then 1 else 0`)",
            );
        }
        Ok(v)
    }

    fn condition(&mut self, e: &Expr, depth: usize) -> Read<Value> {
        let v = self.expr(e, depth)?;
        if !v.boolean {
            return self.fail(
                "eq-type",
                &e.span,
                "a condition is needed here, and this is a number (write `x != 0`)",
            );
        }
        Ok(v)
    }

    fn binary(&mut self, op: BinOp, a: &Expr, b: &Expr, span: &Span, depth: usize) -> Read<Value> {
        if matches!(op, BinOp::And | BinOp::Or) {
            return self.logic(op, a, b, depth);
        }
        let (x, y) = (self.number(a, depth)?, self.number(b, depth)?);
        let real = |id, dim| Value {
            id,
            boolean: false,
            dim,
        };
        match op {
            BinOp::Mul => {
                let id = self.dag.add(Node::Mul(x.id, y.id));
                return Ok(real(id, x.dim.times(y.dim)));
            }
            BinOp::Div => {
                let id = self.divide(x.id, y.id, &b.span);
                return Ok(real(id, x.dim.over(y.dim)));
            }
            _ => {}
        }
        if !x.dim.agrees(y.dim) {
            self.unit_warning(
                span,
                format!(
                    "`{}` joins a value in {} and one in {}",
                    op.symbol(),
                    x.dim,
                    y.dim
                ),
            );
        }
        let (x_id, y_id) = (x.id, y.id);
        let truth = |id| Value {
            id,
            boolean: true,
            dim: Dim::Unknown,
        };
        Ok(match op {
            BinOp::Add => real(self.dag.add(Node::Add(x_id, y_id)), x.dim.join(y.dim)),
            BinOp::Sub => real(self.dag.add(Node::Sub(x_id, y_id)), x.dim.join(y.dim)),
            BinOp::Lt => truth(self.dag.add(Node::Lt(x_id, y_id))),
            BinOp::Le => truth(self.dag.add(Node::Le(x_id, y_id))),
            BinOp::Gt => truth(self.dag.add(Node::Lt(y_id, x_id))),
            BinOp::Ge => truth(self.dag.add(Node::Le(y_id, x_id))),
            BinOp::Ne => {
                let eq = self.dag.add(Node::Eq(x_id, y_id));
                truth(self.dag.not(eq))
            }
            _ => truth(self.dag.add(Node::Eq(x_id, y_id))),
        })
    }

    /// `and`, `or`: the right side matters only when the left does not
    /// decide, so a check on the left covers a division on the right.
    fn logic(&mut self, op: BinOp, a: &Expr, b: &Expr, depth: usize) -> Read<Value> {
        let x = self.condition(a, depth)?;
        let when = if op == BinOp::And {
            x.id
        } else {
            self.dag.not(x.id)
        };
        let y = self.under(when, |s| s.condition(b, depth))?;
        let id = if op == BinOp::And {
            self.dag.and(x.id, y.id)
        } else {
            self.dag.or(x.id, y.id)
        };
        Ok(Value { id, ..x })
    }

    /// Reads something that is used only when `when` holds.
    fn under<T>(&mut self, when: Id, read: impl FnOnce(&mut Self) -> Read<T>) -> Read<T> {
        let outer = self.path;
        self.path = self.dag.and(outer, when);
        let out = read(self);
        self.path = outer;
        out
    }

    fn choose(&mut self, c: &Expr, a: &Expr, b: &Expr, depth: usize) -> Read<Value> {
        let c = self.condition(c, depth)?;
        let x = self.under(c.id, |s| s.expr(a, depth))?;
        let other = self.dag.not(c.id);
        let y = self.under(other, |s| s.expr(b, depth))?;
        if x.boolean != y.boolean {
            return self.fail(
                "eq-type",
                &b.span,
                format!(
                    "both branches must be the same kind of value: this is {}, the other is {}",
                    kind_of(y.boolean),
                    kind_of(x.boolean)
                ),
            );
        }
        if !x.dim.agrees(y.dim) {
            self.unit_warning(
                &b.span,
                format!("one branch is in {} and the other in {}", x.dim, y.dim),
            );
        }
        Ok(Value {
            id: self.ite(c.id, x.id, y.id),
            boolean: x.boolean,
            dim: x.dim.join(y.dim),
        })
    }

    fn ite(&mut self, c: Id, a: Id, b: Id) -> Id {
        match self.dag.node(c) {
            Node::Truth(true) => a,
            Node::Truth(false) => b,
            _ if a == b => a,
            _ => self.dag.add(Node::Ite(c, a, b)),
        }
    }

    fn power(&mut self, a: &Expr, n: u32, depth: usize) -> Read<Value> {
        let a = self.number(a, depth)?;
        let mut id = self.dag.num(1.0);
        if n > 0 {
            id = a.id;
            for _ in 1..n {
                id = self.dag.add(Node::Mul(id, a.id));
            }
        }
        Ok(Value {
            id,
            boolean: false,
            dim: a.dim.pow(n),
        })
    }

    fn site(&mut self, kind: SiteKind, goal: Id, span: &Span) {
        if self.dag.node(goal) == Node::Truth(true) {
            return;
        }
        let span = self
            .call
            .as_ref()
            .map_or_else(|| span.clone(), |(s, _)| s.clone());
        let site = Site {
            kind,
            place: self.place,
            span,
            within: self.within.clone(),
            path: self.path,
            goal,
        };
        let same = |s: &Site| s.kind == kind && s.path == site.path && s.goal == goal;
        if !self.sites.iter().any(same) {
            self.sites.push(site);
        }
    }

    fn divide(&mut self, a: Id, b: Id, span: &Span) -> Id {
        let goal = self.not_zero(b);
        self.site(SiteKind::Divisor, goal, span);
        self.dag.add(Node::Div(a, b))
    }

    fn not_zero(&mut self, b: Id) -> Id {
        if let Node::Num(v) = self.dag.node(b) {
            return self.dag.truth(v != 0.0);
        }
        let zero = self.dag.num(0.0);
        let eq = self.dag.add(Node::Eq(b, zero));
        self.dag.not(eq)
    }

    /// `a <= b` as a goal, decided here when both are numbers.
    fn at_most(&mut self, a: Id, b: Id) -> Id {
        match (self.dag.node(a), self.dag.node(b)) {
            (Node::Num(x), Node::Num(y)) => self.dag.truth(x <= y),
            _ => self.dag.add(Node::Le(a, b)),
        }
    }

    // ------------------------------------------------------------ calls

    fn call(&mut self, name: &str, args: &[Expr], e: &Expr, depth: usize) -> Read<Value> {
        let functions = self.src.functions;
        if functions.is_broken(name) && builtin::find(name).is_none() {
            return Err(Failed);
        }
        let user = functions.get(name);
        let row = builtin::find(name);
        let arity = user
            .map(|f| (f.params.len(), f.params.len()))
            .or_else(|| row.map(|r| r.arity));
        if let Some(p) = call_problem(name, args.len(), arity, e) {
            return self.fail(p.code, &e.span, p.msg);
        }
        if let Some(f) = user {
            return self.inline(f, args, e, depth);
        }
        let Some(row) = row else { return Err(Failed) };
        let mut values = Vec::with_capacity(args.len());
        for a in args {
            values.push(self.number(a, depth)?);
        }
        self.builtin(row.builtin, &values, args, e)
    }

    fn inline(
        &mut self,
        f: &crate::parse::FunctionText,
        args: &[Expr],
        e: &Expr,
        depth: usize,
    ) -> Read<Value> {
        let mut scope = Scope::new();
        for (p, a) in f.params.iter().zip(args) {
            let v = self.expr(a, depth)?;
            scope.insert(p.clone(), v);
        }
        let outer_scope = core::mem::replace(&mut self.scope, scope);
        let outer_call = self.call.clone();
        if outer_call.is_none() {
            self.call = Some((e.span.clone(), f.name.clone()));
        }
        let out = self.expr(&f.body, depth + 1);
        self.scope = outer_scope;
        self.call = outer_call;
        out
    }

    fn builtin(&mut self, f: Builtin, v: &[Value], args: &[Expr], e: &Expr) -> Read<Value> {
        match f {
            Builtin::Min | Builtin::Max => Ok(self.extreme(f, v, &e.span)),
            Builtin::Clamp => Ok(self.clamp(v, &e.span)),
            Builtin::Table => self.table(v, args, e),
            Builtin::Lerp => {
                self.check_same(&v[..2], &e.span);
                let span = self.dag.add(Node::Sub(v[1].id, v[0].id));
                let part = self.dag.add(Node::Mul(span, v[2].id));
                let id = self.dag.add(Node::Add(v[0].id, part));
                Ok(real(id, v[0].dim.join(v[1].dim)))
            }
            Builtin::Deadzone => {
                self.check_same(v, &e.span);
                Ok(self.deadzone(v[0], v[1]))
            }
            Builtin::Hypot => {
                self.check_same(v, &e.span);
                let xx = self.dag.add(Node::Mul(v[0].id, v[0].id));
                let yy = self.dag.add(Node::Mul(v[1].id, v[1].id));
                let sum = self.dag.add(Node::Add(xx, yy));
                Ok(real(self.dag.add(Node::Sqrt(sum)), v[0].dim.join(v[1].dim)))
            }
            Builtin::Mod => {
                self.check_same(v, &e.span);
                let q = self.divide(v[0].id, v[1].id, &args[1].span);
                let q = self.dag.add(Node::Floor(q));
                let whole = self.dag.add(Node::Mul(q, v[1].id));
                Ok(real(self.dag.add(Node::Sub(v[0].id, whole)), v[0].dim))
            }
            Builtin::Abs => Ok(real(self.dag.add(Node::Abs(v[0].id)), v[0].dim)),
            Builtin::Floor | Builtin::Ceil | Builtin::Round => Ok(self.whole(f, v[0])),
            Builtin::Sign => Ok(self.sign(v[0])),
            Builtin::Sqrt => {
                let zero = self.dag.num(0.0);
                let goal = self.at_most(zero, v[0].id);
                self.site(SiteKind::SquareRoot, goal, &args[0].span);
                Ok(real(self.dag.add(Node::Sqrt(v[0].id)), v[0].dim.sqrt()))
            }
            _ => Ok(self.transcendental(f, v, args)),
        }
    }

    fn check_same(&mut self, v: &[Value], span: &Span) {
        let odd = v[1..].iter().find(|b| !v[0].dim.agrees(b.dim));
        if let Some(b) = odd {
            let msg = format!("the arguments mix {} and {}", v[0].dim, b.dim);
            self.unit_warning(span, msg);
        }
    }

    fn extreme(&mut self, f: Builtin, v: &[Value], span: &Span) -> Value {
        self.check_same(v, span);
        let mut acc = v[0];
        for b in &v[1..] {
            let id = self.dag.add(if f == Builtin::Min {
                Node::Min(acc.id, b.id)
            } else {
                Node::Max(acc.id, b.id)
            });
            acc = real(id, acc.dim.join(b.dim));
        }
        acc
    }

    fn clamp(&mut self, v: &[Value], span: &Span) -> Value {
        self.check_same(v, span);
        let goal = self.at_most(v[1].id, v[2].id);
        self.site(SiteKind::Limits, goal, span);
        let low = self.dag.add(Node::Max(v[0].id, v[1].id));
        let id = self.dag.add(Node::Min(low, v[2].id));
        real(id, v[0].dim.join(v[1].dim).join(v[2].dim))
    }

    fn deadzone(&mut self, x: Value, w: Value) -> Value {
        let minus = self.dag.add(Node::Neg(w.id));
        let above = self.dag.add(Node::Sub(x.id, w.id));
        let below = self.dag.add(Node::Add(x.id, w.id));
        let over = self.dag.add(Node::Lt(w.id, x.id));
        let under = self.dag.add(Node::Lt(x.id, minus));
        let zero = self.dag.num(0.0);
        let inner = self.ite(under, below, zero);
        real(self.ite(over, above, inner), x.dim.join(w.dim))
    }

    fn whole(&mut self, f: Builtin, x: Value) -> Value {
        let id = match f {
            Builtin::Floor => self.dag.add(Node::Floor(x.id)),
            Builtin::Ceil => {
                let n = self.dag.add(Node::Neg(x.id));
                let n = self.dag.add(Node::Floor(n));
                self.dag.add(Node::Neg(n))
            }
            _ => {
                let half = self.dag.num(0.5);
                let n = self.dag.add(Node::Add(x.id, half));
                self.dag.add(Node::Floor(n))
            }
        };
        real(id, x.dim)
    }

    fn sign(&mut self, x: Value) -> Value {
        let (zero, one, minus) = (self.dag.num(0.0), self.dag.num(1.0), self.dag.num(-1.0));
        let up = self.dag.add(Node::Lt(zero, x.id));
        let down = self.dag.add(Node::Lt(x.id, zero));
        let inner = self.ite(down, minus, zero);
        real(self.ite(up, one, inner), Dim::Literal)
    }

    /// The functions of angles and growth: what they take has no unit.
    fn transcendental(&mut self, f: Builtin, v: &[Value], args: &[Expr]) -> Value {
        let plain = Dim::Known(Unit::ONE);
        if f == Builtin::Atan2 {
            self.check_same(v, &args[0].span);
            return real(self.dag.add(Node::Atan2(v[0].id, v[1].id)), plain);
        }
        for (x, a) in v.iter().zip(args) {
            if !x.dim.agrees(plain) {
                let msg = format!("this function takes a plain number or rad, not {}", x.dim);
                self.unit_warning(&a.span, msg);
            }
        }
        let (x, span) = (v[0].id, &args[0].span);
        let id = match f {
            Builtin::Sin | Builtin::Cos | Builtin::Tan => self.circular(f, x, span),
            Builtin::Tanh => self.dag.add(Node::Tanh(x)),
            Builtin::Exp => self.dag.add(Node::Exp(x)),
            Builtin::Ln => self.ln(x, span),
            Builtin::Log10 => {
                let ln = self.ln(x, span);
                let scale = self.dag.num(core::f64::consts::LOG10_E);
                self.dag.add(Node::Mul(ln, scale))
            }
            Builtin::Pow => {
                let ln = self.ln(x, span);
                let y = self.dag.add(Node::Mul(v[1].id, ln));
                self.dag.add(Node::Exp(y))
            }
            Builtin::Atan => {
                let one = self.dag.num(1.0);
                self.dag.add(Node::Atan2(x, one))
            }
            _ => self.arc(f, x, span),
        };
        real(id, plain)
    }

    fn circular(&mut self, f: Builtin, x: Id, span: &Span) -> Id {
        let size = self.dag.add(Node::Abs(x));
        let most = self.dag.num(MAX_ANGLE);
        let goal = self.at_most(size, most);
        self.site(SiteKind::Angle, goal, span);
        match f {
            Builtin::Sin => self.dag.add(Node::Sin(x)),
            Builtin::Cos => self.dag.add(Node::Cos(x)),
            _ => {
                let s = self.dag.add(Node::Sin(x));
                let c = self.dag.add(Node::Cos(x));
                self.divide(s, c, span)
            }
        }
    }

    fn ln(&mut self, x: Id, span: &Span) -> Id {
        let zero = self.dag.num(0.0);
        let goal = self.dag.add(Node::Lt(zero, x));
        self.site(SiteKind::Logarithm, goal, span);
        self.dag.add(Node::Ln(x))
    }

    /// `asin x = atan2(x, sqrt(1 - x^2))`, `acos x = atan2(sqrt(1 - x^2), x)`.
    fn arc(&mut self, f: Builtin, x: Id, span: &Span) -> Id {
        let one = self.dag.num(1.0);
        let size = self.dag.add(Node::Abs(x));
        let goal = self.at_most(size, one);
        self.site(SiteKind::UnitRange, goal, span);
        let xx = self.dag.add(Node::Mul(x, x));
        let rest = self.dag.add(Node::Sub(one, xx));
        let root = self.dag.add(Node::Sqrt(rest));
        self.dag.add(if f == Builtin::Asin {
            Node::Atan2(x, root)
        } else {
            Node::Atan2(root, x)
        })
    }

    /// Straight lines through fixed points, flat outside them.
    fn table(&mut self, v: &[Value], args: &[Expr], e: &Expr) -> Read<Value> {
        let points: Option<Vec<f64>> = v[1..]
            .iter()
            .map(|p| match self.dag.node(p.id) {
                Node::Num(n) => Some(n),
                _ => None,
            })
            .collect();
        let Some(points) = points.filter(|p| p.len().is_multiple_of(2)) else {
            return self.fail(
                "eq-table",
                &e.span,
                "table(x, x1, y1, x2, y2, ...) takes x and then pairs of plain numbers",
            );
        };
        let pairs: Vec<(f64, f64)> = points.chunks_exact(2).map(|p| (p[0], p[1])).collect();
        if let Some(k) = (1..pairs.len()).find(|&k| pairs[k].0 <= pairs[k - 1].0) {
            return self.fail(
                "eq-table",
                &args[1 + 2 * k].span,
                "the x values of a table must go up from point to point",
            );
        }
        let x = v[0].id;
        // From the last piece back: each test picks the piece x is in.
        let mut acc = self.dag.num(pairs[pairs.len() - 1].1);
        for w in pairs.windows(2).rev() {
            let ((x0, y0), (x1, y1)) = (w[0], w[1]);
            let (from, slope) = (self.dag.num(x0), self.dag.num((y1 - y0) / (x1 - x0)));
            let run = self.dag.add(Node::Sub(x, from));
            let rise = self.dag.add(Node::Mul(run, slope));
            let base = self.dag.num(y0);
            let line = self.dag.add(Node::Add(base, rise));
            let end = self.dag.num(x1);
            let here = self.dag.add(Node::Lt(x, end));
            acc = self.ite(here, line, acc);
        }
        let (first_x, first_y) = (self.dag.num(pairs[0].0), self.dag.num(pairs[0].1));
        let before = self.dag.add(Node::Lt(x, first_x));
        Ok(real(self.ite(before, first_y, acc), Dim::Unknown))
    }

    // --------------------------------------------------------- assembly

    fn assemble(
        &mut self,
        mut states: Vec<State>,
        raws: &[Id],
        requires: Vec<Clause>,
        ensures: Vec<Clause>,
        invariants: Vec<Clause>,
        locals: Vec<(String, Id)>,
    ) -> Block {
        let src = self.src;
        let sampled = matches!(src.timing, Timing::Sampled { .. });
        let mut assumed = self.dag.truth(true);
        for (k, p) in src.inputs.iter().enumerate() {
            let x = self.dag.add(Node::Input(k as u32));
            let finite = self.dag.finite(x);
            assumed = self.dag.and(assumed, finite);
            if let Some(range) = p.range {
                let inside = self.in_range(x, range);
                assumed = self.dag.and(assumed, inside);
            }
        }
        for c in &requires {
            assumed = self.dag.and(assumed, c.id);
        }
        let mut ok = assumed;
        let numbers: Vec<Id> = raws
            .iter()
            .copied()
            .chain(states.iter().map(|s| s.raw))
            .filter(|&id| !self.dag.is_condition(id) && !self.plainly_finite(id))
            .collect();
        for id in numbers {
            let finite = self.dag.finite(id);
            ok = self.dag.and(ok, finite);
        }
        let mut outputs = Vec::new();
        for (port, &raw) in src.outputs.iter().zip(raws) {
            let value = self.as_number(raw);
            let id = if sampled {
                let guard = if self.inputs_read(raw).is_empty() {
                    self.dag.finite(value)
                } else {
                    ok
                };
                let safe = self.dag.num(port.safe);
                self.ite(guard, value, safe)
            } else {
                value
            };
            let feedthrough = self.inputs_read(id);
            let in_range = port.range.map(|range| self.in_range(value, range));
            outputs.push(Output {
                name: port.name.clone(),
                id,
                raw,
                in_range,
                feedthrough,
            });
        }
        for (k, s) in states.iter_mut().enumerate() {
            s.init = self.as_number(s.init);
            s.next = self.as_number(s.raw);
            if sampled {
                let now = self.dag.add(Node::State(k as u32));
                s.next = self.ite(ok, s.next, now);
            }
        }
        Block {
            dag: core::mem::take(&mut self.dag),
            timing: src.timing,
            inputs: src.inputs.to_vec(),
            outputs,
            output_ports: src.outputs.to_vec(),
            params: src.params.to_vec(),
            states,
            assumed,
            ok,
            requires,
            ensures,
            invariants,
            sites: core::mem::take(&mut self.sites),
            locals,
        }
    }

    fn in_range(&mut self, x: Id, (lo, hi): (f64, f64)) -> Id {
        let (lo, hi) = (self.dag.num(lo), self.dag.num(hi));
        let above = self.dag.add(Node::Le(lo, x));
        let below = self.dag.add(Node::Le(x, hi));
        self.dag.and(above, below)
    }

    /// The inputs a value depends on.
    fn inputs_read(&self, id: Id) -> Vec<usize> {
        let cone = self.dag.cone(&[id]);
        let mut read: Vec<usize> = self
            .dag
            .nodes()
            .iter()
            .zip(&cone)
            .filter_map(|(n, &used)| match n {
                Node::Input(k) if used => Some(*k as usize),
                _ => None,
            })
            .collect();
        read.sort_unstable();
        read
    }

    /// Whether a node is an ordinary number whatever happens: a literal,
    /// or a value the step starts from.
    fn plainly_finite(&self, id: Id) -> bool {
        matches!(
            self.dag.node(id),
            Node::Num(_) | Node::State(_) | Node::Input(_) | Node::Param(_)
        )
    }

    /// A condition as it goes on the wire or into a state: 1 or 0.
    fn as_number(&mut self, id: Id) -> Id {
        if !self.dag.is_condition(id) {
            return id;
        }
        let (one, zero) = (self.dag.num(1.0), self.dag.num(0.0));
        self.ite(id, one, zero)
    }
}

fn real(id: Id, dim: Dim) -> Value {
    Value {
        id,
        boolean: false,
        dim,
    }
}

const fn kind_of(boolean: bool) -> &'static str {
    if boolean { "a condition" } else { "a number" }
}

/// The names in a clause that `allowed` refuses.
fn stray<'t>(
    text: &'t str,
    allowed: impl Fn(&str) -> bool + 't,
) -> impl Iterator<Item = (String, Span)> + 't {
    let mut out = Vec::new();
    if let Ok(e) = parse_expr(text) {
        e.visit(&mut |e| {
            if let ExprKind::Name(n) = &e.kind
                && !allowed(n)
            {
                out.push((n.clone(), e.span.clone()));
            }
        });
    }
    out.into_iter()
}

/// Whether two names differ only in case or by one letter.
fn close_spelling(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    if a.len().abs_diff(b.len()) > 1 || a.len() < 3 {
        return false;
    }
    let front = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    let back = a
        .bytes()
        .rev()
        .zip(b.bytes().rev())
        .take_while(|(x, y)| x == y)
        .count();
    front + back + 1 >= a.len().max(b.len())
}
