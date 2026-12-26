//! Optional per-component state-machine section of the model schema.
//!
//! The section maps 1:1 onto [`state_table`]'s model: `states` (with
//! entry actions), `events`, and `rows` `{state, event, guard, next,
//! actions}`. Guards are boolean expressions over the machine's declared
//! `inputs` (grammar: identifiers, `!`, `&`, `|`, parentheses); each
//! input lowers to a [`state_table::Node::Pin`] leaf, each declared
//! output to a writable pin, so the analog predicates of the legacy
//! Python thermostat become boolean discriminator inputs computed
//! outside the table (see `docs/python-parity.md`).
//!
//! Actions use a closed five-verb grammar lowering onto
//! [`state_table::Action`]: `set <output>`, `clear <output>`,
//! `toggle <output>`, `log <constant text>`, `raise <event>`.
//!
//! Syntax-level problems (guard or action grammar, ports that are not
//! declared on the component, exact duplicate rows) are reported in this
//! crate's own [`Diag`] style. The deep semantic checks are **not**
//! re-implemented: the parsed machine is lowered ([`Lowered`]) to a
//! [`state_table::Machine`] and run through [`state_table::check`];
//! every issue is mirrored into a [`Diag`] whose code is `SM-<kind>`
//! (e.g. `SM-unknown-state`, `SM-unreachable`, `SM-guard-overlap`),
//! spanned to the offending row or state where recoverable, else to the
//! `state_machine` table header.

use core::ops::Range;

use serde::{Deserialize, Serialize};
use state_table::{
    Action, Event, Guard, GuardError, Issue, IssueKind, KeyProblem, List, Machine, Node, Pin,
    PinUse, Row, Severity as TableSeverity, State, check,
};
use toml_edit::TableLike;

use crate::{Diag, Port, req_string, table_list, warn_ident, warn_unknown_keys};

/// A boolean guard expression over the machine's declared inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuardExpr {
    /// A declared boolean input (lowers to a pin leaf).
    Input(String),
    /// Logical negation.
    Not(Box<GuardExpr>),
    /// Both operands true.
    And(Box<GuardExpr>, Box<GuardExpr>),
    /// Either operand true.
    Or(Box<GuardExpr>, Box<GuardExpr>),
}

/// One action of a row or a state entry (the closed verb set).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmAction {
    /// Drive a declared output high (`set <output>`).
    Set(String),
    /// Drive a declared output low (`clear <output>`).
    Clear(String),
    /// Invert a declared output (`toggle <output>`).
    Toggle(String),
    /// Log constant text (`log <text>`).
    Log(String),
    /// Raise an event of this machine (`raise <event>`).
    Raise(String),
}

/// A state: its name and entry actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmState {
    pub name: String,
    /// Run on entering the state (the initial state's at init).
    #[serde(default)]
    pub entry: Vec<SmAction>,
}

/// A transition row, in `state_table` row semantics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmRow {
    pub state: String,
    pub event: String,
    /// The condition, or `None` for the cell's default.
    #[serde(default)]
    pub guard: Option<GuardExpr>,
    pub next: String,
    #[serde(default)]
    pub actions: Vec<SmAction>,
}

/// A component's state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateMachine {
    /// The state entered at init.
    pub initial: String,
    /// Boolean discriminator inputs readable by guards; each must name an
    /// input port of the owning component.
    #[serde(default)]
    pub inputs: Vec<String>,
    /// Boolean outputs written by `set`/`clear`/`toggle`; each must name
    /// an output port of the owning component.
    #[serde(default)]
    pub outputs: Vec<String>,
    /// The event vocabulary.
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub states: Vec<SmState>,
    /// Transition rows, dispatched in table order by `state_table::step`.
    #[serde(default)]
    pub rows: Vec<SmRow>,
}

/// Source spans recorded while parsing a state machine, for mirroring
/// `state_table` issues onto the offending TOML.
pub(crate) struct SmSpans {
    pub header: Range<usize>,
    pub states: Vec<Range<usize>>,
    pub rows: Vec<Range<usize>>,
}

// --------------------------------------------------------------- parsing

/// Parse `[components.state_machine]`, pushing diagnostics (including the
/// mirrored `state_table::check` issues) into `diags`. `id` is the owning
/// component's name (the machine id); `inputs` / `outputs` are the
/// component's ports, which the machine's declared pins must name.
pub(crate) fn parse_state_machine(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    header: &Range<usize>,
    id: Option<&str>,
    inputs: &[Port],
    outputs: &[Port],
) -> Option<StateMachine> {
    warn_unknown_keys(
        diags,
        t,
        &["initial", "inputs", "outputs", "events", "states", "rows"],
        "state_machine",
    );
    let initial = req_string(diags, t, "initial", header, "state_machine");

    let sm_inputs = string_list(diags, t, "inputs", header, "state_machine input");
    let sm_outputs = string_list(diags, t, "outputs", header, "state_machine output");
    let events = string_list(diags, t, "events", header, "state_machine event");
    for (name, port_kind, ports) in [
        (&sm_inputs, "input", inputs),
        (&sm_outputs, "output", outputs),
    ]
    .iter()
    .flat_map(|(list, kind, ports)| list.iter().map(move |n| (n, *kind, *ports)))
    {
        if !ports.iter().any(|p| p.name == *name) {
            diags.push(Diag::error(
                "sm-port-unknown",
                Some(header.clone()),
                format!(
                    "state_machine {port_kind} `{name}` is not an {port_kind} port of the component"
                ),
            ));
        }
    }

    let mut states = Vec::new();
    let mut state_spans = Vec::new();
    if let Some((_, item)) = t.get_key_value("states") {
        for (st, span) in table_list(diags, item, "state_machine states", header) {
            warn_unknown_keys(diags, st, &["name", "entry"], "state_machine state");
            let Some(name) = req_string(diags, st, "name", &span, "state_machine state") else {
                continue;
            };
            warn_ident(diags, st, "name", &name, "state_machine state", &span);
            let entry = action_list(diags, st, "entry", &span);
            states.push(SmState { name, entry });
            state_spans.push(span);
        }
    }

    let mut rows = Vec::new();
    let mut row_spans = Vec::new();
    if let Some((_, item)) = t.get_key_value("rows") {
        for (rt, span) in table_list(diags, item, "state_machine rows", header) {
            warn_unknown_keys(
                diags,
                rt,
                &["state", "event", "guard", "next", "actions"],
                "state_machine row",
            );
            let state = req_string(diags, rt, "state", &span, "state_machine row");
            let event = req_string(diags, rt, "event", &span, "state_machine row");
            let next = req_string(diags, rt, "next", &span, "state_machine row");
            let guard = match crate::opt_string(diags, rt, "guard", "state_machine row") {
                None => None,
                Some(src) => match parse_guard(&src) {
                    Ok(g) => Some(g),
                    Err(err) => {
                        diags.push(Diag::error(
                            "sm-guard-syntax",
                            rt.get_key_value("guard")
                                .and_then(|(_, i)| i.span())
                                .or_else(|| Some(span.clone())),
                            format!("cannot parse guard `{src}`: {err}"),
                        ));
                        None
                    }
                },
            };
            let actions = action_list(diags, rt, "actions", &span);
            let (Some(state), Some(event), Some(next)) = (state, event, next) else {
                continue;
            };
            rows.push(SmRow {
                state,
                event,
                guard,
                next,
                actions,
            });
            row_spans.push(span);
        }
    }

    // Exact duplicate rows (same cell, same guard): cheap spanned check;
    // overlapping-but-different guards are left to the mirrored deep check.
    for (i, row) in rows.iter().enumerate() {
        if let Some(first) = rows[..i]
            .iter()
            .position(|r| r.state == row.state && r.event == row.event && r.guard == row.guard)
        {
            diags.push(Diag::error(
                "sm-duplicate-row",
                row_spans.get(i).cloned().or_else(|| Some(header.clone())),
                format!(
                    "duplicate row for state `{}` and event `{}` (first at row {first})",
                    row.state, row.event
                ),
            ));
        }
    }

    let sm = StateMachine {
        initial: initial?,
        inputs: sm_inputs,
        outputs: sm_outputs,
        events,
        states,
        rows,
    };
    if let Some(id) = id {
        let spans = SmSpans {
            header: header.clone(),
            states: state_spans,
            rows: row_spans,
        };
        diags.extend(check_diags(id, &sm, &spans));
    }
    Some(sm)
}

/// Parse an array-of-strings key, warning on the identifier contract.
fn string_list(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    key: &str,
    fallback: &Range<usize>,
    ctx: &str,
) -> Vec<String> {
    let Some((_, item)) = t.get_key_value(key) else {
        return Vec::new();
    };
    let Some(arr) = item.as_array() else {
        diags.push(Diag::error(
            "type-error",
            item.span().or_else(|| Some(fallback.clone())),
            format!("`{key}` must be an array of strings"),
        ));
        return Vec::new();
    };
    let mut out = Vec::new();
    for v in arr.iter() {
        match v.as_str() {
            Some(s) => {
                warn_ident(diags, t, key, s, ctx, fallback);
                out.push(s.to_owned());
            }
            None => diags.push(Diag::error(
                "type-error",
                v.span().or_else(|| Some(fallback.clone())),
                format!("each entry in `{key}` must be a string"),
            )),
        }
    }
    out
}

/// Parse an optional array of action strings under `key`.
fn action_list(
    diags: &mut Vec<Diag>,
    t: &dyn TableLike,
    key: &str,
    fallback: &Range<usize>,
) -> Vec<SmAction> {
    let Some((_, item)) = t.get_key_value(key) else {
        return Vec::new();
    };
    let span = item.span().or_else(|| Some(fallback.clone()));
    let Some(arr) = item.as_array() else {
        diags.push(Diag::error(
            "type-error",
            span,
            format!("`{key}` must be an array of action strings"),
        ));
        return Vec::new();
    };
    let mut out = Vec::new();
    for v in arr.iter() {
        let Some(s) = v.as_str() else {
            diags.push(Diag::error(
                "type-error",
                v.span().or_else(|| span.clone()),
                format!("each entry in `{key}` must be an action string"),
            ));
            continue;
        };
        match parse_action(s) {
            Ok(a) => out.push(a),
            Err(err) => diags.push(Diag::error(
                "sm-action-syntax",
                v.span().or_else(|| span.clone()),
                err,
            )),
        }
    }
    out
}

/// Parse one action string of the closed verb grammar.
fn parse_action(src: &str) -> Result<SmAction, String> {
    let s = src.trim();
    let (verb, rest) = s.split_once(' ').unwrap_or((s, ""));
    let rest = rest.trim();
    let one_ident = |rest: &str| -> Result<String, String> {
        if rest.is_empty() || rest.contains(char::is_whitespace) {
            Err(format!(
                "cannot parse action `{s}`: `{verb}` takes exactly one identifier"
            ))
        } else {
            Ok(rest.to_owned())
        }
    };
    match verb {
        "set" => Ok(SmAction::Set(one_ident(rest)?)),
        "clear" => Ok(SmAction::Clear(one_ident(rest)?)),
        "toggle" => Ok(SmAction::Toggle(one_ident(rest)?)),
        "raise" => Ok(SmAction::Raise(one_ident(rest)?)),
        "log" if !rest.is_empty() => Ok(SmAction::Log(rest.to_owned())),
        _ => Err(format!(
            "cannot parse action `{s}`: expected `set|clear|toggle <output>`, \
             `raise <event>` or `log <text>`"
        )),
    }
}

// ---------------------------------------------------------- guard parser

/// Parse a guard expression: `or := and ('|' and)*`, `and := unary
/// ('&' unary)*`, `unary := '!' unary | '(' or ')' | ident`.
fn parse_guard(src: &str) -> Result<GuardExpr, String> {
    let mut p = GuardParser {
        s: src.as_bytes(),
        i: 0,
        depth: 0,
        nodes: 0,
    };
    let e = p.or_expr()?;
    p.skip_ws();
    match p.peek() {
        None => Ok(e),
        Some(c) => Err(format!("unexpected `{}` at byte {}", char::from(c), p.i)),
    }
}

/// Deepest `!` / `(` nesting the guard parser follows. The parser recurses
/// once per level, so the bound is what keeps an untrusted model file from
/// overflowing the stack. Far above what `state_table` accepts (its
/// `MAX_GUARD_DEPTH`), so a realistic oversized guard still gets that
/// check's own diagnostic.
const MAX_GUARD_NESTING: usize = 64;

/// Most nodes (inputs, `!`, `&`, `|`) one guard may build. A long `a&a&…`
/// chain nests as deeply as it is long, and dropping or lowering the tree
/// recurses over it, so the size is bounded too. Far above `state_table`'s
/// `MAX_GUARD_NODES`, for the same reason as [`MAX_GUARD_NESTING`].
const MAX_GUARD_NODES: usize = 256;

struct GuardParser<'s> {
    s: &'s [u8],
    i: usize,
    /// Current `!` / `(` nesting.
    depth: usize,
    /// Nodes built so far.
    nodes: usize,
}

impl GuardParser<'_> {
    /// Counts one more node, refusing a guard past [`MAX_GUARD_NODES`].
    fn node(&mut self) -> Result<(), String> {
        self.nodes += 1;
        if self.nodes > MAX_GUARD_NODES {
            return Err(format!(
                "guard has more than {MAX_GUARD_NODES} terms and operators (at byte {})",
                self.i
            ));
        }
        Ok(())
    }

    /// Enters one `!` / `(` level, refusing one past [`MAX_GUARD_NESTING`].
    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_GUARD_NESTING {
            return Err(format!(
                "guard nested deeper than {MAX_GUARD_NESTING} levels at byte {}",
                self.i
            ));
        }
        Ok(())
    }
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.skip_ws();
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn or_expr(&mut self) -> Result<GuardExpr, String> {
        let mut e = self.and_expr()?;
        while self.eat(b'|') {
            self.node()?;
            e = GuardExpr::Or(Box::new(e), Box::new(self.and_expr()?));
        }
        Ok(e)
    }

    fn and_expr(&mut self) -> Result<GuardExpr, String> {
        let mut e = self.unary()?;
        while self.eat(b'&') {
            self.node()?;
            e = GuardExpr::And(Box::new(e), Box::new(self.unary()?));
        }
        Ok(e)
    }

    fn unary(&mut self) -> Result<GuardExpr, String> {
        if self.eat(b'!') {
            self.node()?;
            self.enter()?;
            let e = GuardExpr::Not(Box::new(self.unary()?));
            self.depth -= 1;
            return Ok(e);
        }
        if self.eat(b'(') {
            self.enter()?;
            let e = self.or_expr()?;
            if !self.eat(b')') {
                return Err(format!("expected `)` at byte {}", self.i));
            }
            self.depth -= 1;
            return Ok(e);
        }
        self.node()?;
        self.ident()
    }

    fn ident(&mut self) -> Result<GuardExpr, String> {
        self.skip_ws();
        let start = self.i;
        while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || c == b'_') {
            self.i += 1;
        }
        if self.i == start {
            return Err(format!("expected an input name at byte {start}"));
        }
        let name = self
            .s
            .get(start..self.i)
            .and_then(|b| core::str::from_utf8(b).ok())
            .unwrap_or_default();
        Ok(GuardExpr::Input(name.to_owned()))
    }
}

// -------------------------------------------------------------- lowering

/// Owned lowering of a parsed [`StateMachine`] to `state_table` form.
///
/// The `state_table` views borrow; this struct owns the lowered action
/// lists, guard arenas and pin table, and [`Lowered::with_machine`] hands
/// out a fully-borrowed [`Machine`] plus its pin table for the duration
/// of a closure (to run [`state_table::check`], `step`, …).
pub struct Lowered<'m> {
    id: &'m str,
    initial: &'m str,
    pins: Vec<Pin<'m>>,
    state_names: Vec<&'m str>,
    entries: Vec<Vec<Action<'m>>>,
    event_names: Vec<&'m str>,
    row_heads: Vec<(&'m str, &'m str, &'m str)>,
    row_actions: Vec<Vec<Action<'m>>>,
    guards: Vec<Option<Vec<Node<'m>>>>,
}

impl<'m> Lowered<'m> {
    /// Lower `sm` for machine id `id` (the owning component's name).
    pub fn new(id: &'m str, sm: &'m StateMachine) -> Self {
        let pins = sm
            .inputs
            .iter()
            .map(|n| Pin {
                label: n.as_str(),
                func: PinUse::Input,
            })
            .chain(sm.outputs.iter().map(|n| Pin {
                label: n.as_str(),
                func: PinUse::Output,
            }))
            .collect();
        Lowered {
            id,
            initial: &sm.initial,
            pins,
            state_names: sm.states.iter().map(|s| s.name.as_str()).collect(),
            entries: sm
                .states
                .iter()
                .map(|s| s.entry.iter().map(lower_action).collect())
                .collect(),
            event_names: sm.events.iter().map(String::as_str).collect(),
            row_heads: sm
                .rows
                .iter()
                .map(|r| (r.state.as_str(), r.event.as_str(), r.next.as_str()))
                .collect(),
            row_actions: sm
                .rows
                .iter()
                .map(|r| r.actions.iter().map(lower_action).collect())
                .collect(),
            guards: sm
                .rows
                .iter()
                .map(|r| {
                    r.guard.as_ref().map(|g| {
                        let mut nodes = Vec::new();
                        flatten_guard(g, &mut nodes);
                        nodes
                    })
                })
                .collect(),
        }
    }

    /// Build the borrowed [`Machine`] and pin table and pass them to `f`.
    pub fn with_machine<R>(&self, f: impl FnOnce(Machine<'_>, &[Pin<'_>]) -> R) -> R {
        let states: Vec<State<'_>> = self
            .state_names
            .iter()
            .zip(&self.entries)
            .map(|(name, entry)| State { name, entry })
            .collect();
        let events: Vec<Event<'_>> = self.event_names.iter().map(|name| Event { name }).collect();
        let rows: Vec<Row<'_>> = self
            .row_heads
            .iter()
            .zip(&self.row_actions)
            .zip(&self.guards)
            .map(|((&(state, event, next), actions), guard)| Row {
                state,
                event,
                guard: guard.as_ref().map(|nodes| Guard { nodes }),
                next,
                actions,
            })
            .collect();
        let machine = Machine {
            id: self.id,
            initial: self.initial,
            states: &states,
            events: &events,
            rows: &rows,
        };
        f(machine, &self.pins)
    }
}

fn lower_action<'m>(a: &'m SmAction) -> Action<'m> {
    match a {
        SmAction::Set(label) => Action::Write { label, level: true },
        SmAction::Clear(label) => Action::Write {
            label,
            level: false,
        },
        SmAction::Toggle(label) => Action::Toggle { label },
        SmAction::Log(text) => Action::Log { text },
        SmAction::Raise(event) => Action::Raise {
            machine: None,
            event,
        },
    }
}

/// Flatten a guard tree into a `state_table` arena (children first).
fn flatten_guard<'m>(g: &'m GuardExpr, out: &mut Vec<Node<'m>>) -> usize {
    let node = match g {
        GuardExpr::Input(name) => Node::Pin(name),
        GuardExpr::Not(a) => Node::Not(flatten_guard(a, out)),
        GuardExpr::And(a, b) => {
            let (a, b) = (flatten_guard(a, out), flatten_guard(b, out));
            Node::And(a, b)
        }
        GuardExpr::Or(a, b) => {
            let (a, b) = (flatten_guard(a, out), flatten_guard(b, out));
            Node::Or(a, b)
        }
    };
    out.push(node);
    out.len() - 1
}

// ------------------------------------------------- deep checks (mirror)

/// Lower `sm` and run [`state_table::check`], mirroring every issue into
/// a [`Diag`] with code `SM-<kind>`.
pub(crate) fn check_diags(id: &str, sm: &StateMachine, spans: &SmSpans) -> Vec<Diag> {
    let lowered = Lowered::new(id, sm);
    let mut out = Vec::new();
    lowered.with_machine(|machine, pins| {
        let machines = [machine];
        check(
            &machines,
            pins,
            |_: &str| Ok::<(), KeyProblem>(()),
            &mut |issue| {
                out.push(mirror(&issue, spans));
            },
        );
    });
    out
}

fn mirror(issue: &Issue<'_>, spans: &SmSpans) -> Diag {
    let span = match (issue.list, issue.index) {
        (List::Rows, Some(i)) => spans.rows.get(i).cloned(),
        (List::States, Some(i)) => spans.states.get(i).cloned(),
        _ => None,
    }
    .or_else(|| Some(spans.header.clone()));
    let (code, msg) = describe(&issue.kind);
    Diag {
        code,
        severity: match issue.severity {
            TableSeverity::Error => crate::Severity::Error,
            TableSeverity::Warning => crate::Severity::Warning,
        },
        span,
        msg,
    }
}

fn pin_use(u: PinUse) -> &'static str {
    match u {
        PinUse::Output => "gpio-out",
        PinUse::Input => "gpio-in",
        PinUse::Other => "another function",
    }
}

fn guard_error(e: GuardError) -> String {
    match e {
        GuardError::Empty => "the guard arena is empty".to_owned(),
        GuardError::TooLarge { nodes } => format!("the guard has {nodes} nodes (over the limit)"),
        GuardError::BadChild { node } => {
            format!("guard node {node} refers to itself or a later node")
        }
        GuardError::TooDeep { depth } => format!("the guard nests {depth} deep (over the limit)"),
    }
}

fn near_hint(near: Option<&str>) -> String {
    near.map(|n| format!(" (did you mean `{n}`?)"))
        .unwrap_or_default()
}

/// The `SM-<kind>` code and rendered message of a `state_table` issue.
#[allow(clippy::too_many_lines)]
fn describe(kind: &IssueKind<'_>) -> (String, String) {
    let (code, msg) = match *kind {
        IssueKind::IdInvalid { id } => (
            "id-invalid",
            format!("machine id `{id}` is not an identifier"),
        ),
        IssueKind::IdDuplicate { id, .. } => {
            ("id-duplicate", format!("machine id `{id}` is duplicated"))
        }
        IssueKind::NoStates => ("no-states", "the machine has no states".to_owned()),
        IssueKind::TooManyStates { count } => (
            "too-many-states",
            format!("{count} states (over the limit)"),
        ),
        IssueKind::TooManyEvents { count } => (
            "too-many-events",
            format!("{count} events (over the limit)"),
        ),
        IssueKind::TooManyRows { count } => {
            ("too-many-rows", format!("{count} rows (over the limit)"))
        }
        IssueKind::NameInvalid { name } => {
            ("name-invalid", format!("`{name}` is not an identifier"))
        }
        IssueKind::NameDuplicate { name, other } => (
            "name-duplicate",
            format!("`{name}` duplicates entry {other} (ignoring case)"),
        ),
        IssueKind::InitialUnknown { name, .. } => (
            "initial-unknown",
            format!("initial state `{name}` is not a state"),
        ),
        IssueKind::UnknownState { name, near } => (
            "unknown-state",
            format!("row names unknown state `{name}`{}", near_hint(near)),
        ),
        IssueKind::UnknownEvent { name, near } => (
            "unknown-event",
            format!("row names unknown event `{name}`{}", near_hint(near)),
        ),
        IssueKind::GuardMalformed(e) => ("guard-malformed", guard_error(e)),
        IssueKind::GuardMachineUnknown { machine, near } => (
            "guard-machine-unknown",
            format!("guard tests unknown machine `{machine}`{}", near_hint(near)),
        ),
        IssueKind::GuardStateUnknown {
            machine,
            state,
            near,
        } => (
            "guard-state-unknown",
            format!(
                "guard tests unknown state `{state}` of machine `{machine}`{}",
                near_hint(near)
            ),
        ),
        IssueKind::UnknownPin { label, near, .. } => (
            "unknown-pin",
            format!(
                "`{label}` is not a declared state_machine input or output{}",
                near_hint(near)
            ),
        ),
        IssueKind::WrongPinUse { label, has, .. } => (
            "wrong-pin-use",
            format!(
                "`{label}` is {} here, which this use cannot touch",
                pin_use(has)
            ),
        ),
        IssueKind::TooManyActions { count } => (
            "too-many-actions",
            format!("{count} actions (over the limit)"),
        ),
        IssueKind::BadKey { key, .. } => ("bad-key", format!("publish key `{key}` is refused")),
        IssueKind::TextTooLong { len, .. } => (
            "text-too-long",
            format!("publish/log text is {len} bytes (over the limit)"),
        ),
        IssueKind::RaiseUnknown { event, near, .. } => (
            "raise-unknown",
            format!("raise names unknown event `{event}`{}", near_hint(near)),
        ),
        IssueKind::RaiseNoMachine { .. } => (
            "raise-no-machine",
            "raise must name a machine here".to_owned(),
        ),
        IssueKind::RaiseMachineUnknown { machine, near, .. } => (
            "raise-machine-unknown",
            format!("raise names unknown machine `{machine}`{}", near_hint(near)),
        ),
        IssueKind::RaiseUnknownIn {
            machine,
            event,
            near,
            ..
        } => (
            "raise-unknown-in",
            format!(
                "raise names unknown event `{event}` of machine `{machine}`{}",
                near_hint(near)
            ),
        ),
        IssueKind::DuplicateUnguarded { first } => (
            "duplicate-unguarded",
            format!("second unguarded row in its cell (the first is row {first})"),
        ),
        IssueKind::GuardOverlap { other, witness } => {
            let mut levels = String::new();
            for (leaf, high) in witness.levels() {
                if let state_table::Leaf::Pin(label) = leaf {
                    if !levels.is_empty() {
                        levels.push_str(", ");
                    }
                    levels.push_str(label);
                    levels.push('=');
                    levels.push(if high { '1' } else { '0' });
                }
            }
            (
                "guard-overlap",
                format!("this row's guard and row {other}'s can both be true (witness: {levels})"),
            )
        }
        IssueKind::OverlapUnchecked { other, pins } => (
            "overlap-unchecked",
            format!("overlap with row {other} was not checked ({pins} distinct pins)"),
        ),
        IssueKind::GuardNeverTrue => (
            "guard-never-true",
            "the guard is never true, so the row never fires".to_owned(),
        ),
        IssueKind::Unreachable { name } => (
            "unreachable",
            format!("state `{name}` is unreachable from the initial state"),
        ),
        IssueKind::DeadEvent { name } => {
            ("dead-event", format!("event `{name}` is handled by no row"))
        }
    };
    (format!("SM-{code}"), msg)
}
