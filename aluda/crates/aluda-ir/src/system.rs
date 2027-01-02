//! What a model's components compute and how they are wired: [`System`].
//!
//! Every component with `equations` becomes an [`aluda_math::block::Block`].
//! A component with a `sample_ms` runs at that period and holds its outputs
//! in between; one without is continuous and is integrated. A component of
//! kind `"source"` without equations offers its outputs to the scenario,
//! which sets them.
//!
//! Components are ordered by what they read within a step. An input that
//! only reaches a state is not waited for, so feedback through a state is
//! fine, and a loop that never meets one is an error that names its ports.

use core::ops::Range;

use aluda_math::block::{Block, ParamDecl, Place, PortDecl, Source, Timing, build as build_block};
use aluda_math::functions::Functions;
use aluda_math::{Problem, ast::ExprKind, parse::parse_expr};
use aluda_model::{Component, Diag, Model, Port, Scenario, Severity, SourceText};

/// What an input port reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    /// Output `port` of component `unit`.
    From { unit: usize, port: usize },
    /// Nothing: the scenario sets it, and it is 0 until it does.
    Free,
}

/// One component.
#[derive(Debug, Clone, PartialEq)]
pub struct Unit {
    pub name: String,
    /// What it computes; `None` for a source whose outputs the scenario
    /// sets.
    pub block: Option<Block>,
    pub inputs: Vec<Port>,
    pub outputs: Vec<Port>,
    /// What each input reads, in port order.
    pub wires: Vec<Wire>,
    /// The period in milliseconds; `None` when continuous.
    pub every_ms: Option<u32>,
}

impl Unit {
    /// Whether the component runs at a sample time, which is what can be
    /// deployed to a node.
    #[must_use]
    pub fn is_sampled(&self) -> bool {
        self.block.is_some() && self.every_ms.is_some()
    }

    /// The parameter values in the model.
    #[must_use]
    pub fn param_values(&self) -> Vec<f64> {
        self.block
            .as_ref()
            .map_or_else(Vec::new, |b| b.params.iter().map(|p| p.value).collect())
    }
}

/// One `expect` of a scenario: a condition over `component.name` values.
#[derive(Debug, Clone, PartialEq)]
pub struct Expectation {
    pub text: String,
    /// The values the condition reads, in the order of the block's inputs.
    pub reads: Vec<Probe>,
    /// A block with the condition as its one `ensures`.
    pub block: Block,
}

/// A value that can be looked at while a model runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    Output { unit: usize, port: usize },
    Input { unit: usize, port: usize },
    State { unit: usize, state: usize },
}

/// One scenario, resolved against the system.
#[derive(Debug, Clone, PartialEq)]
pub struct Case {
    pub name: String,
    pub t_end_s: f64,
    /// `(unit, parameter, value)`.
    pub overrides: Vec<(usize, usize, f64)>,
    /// Values for source outputs and free inputs.
    pub settings: Vec<(Probe, f64)>,
    pub expect: Vec<Expectation>,
}

/// A model whose behaviour is known.
#[derive(Debug, Clone, PartialEq)]
pub struct System {
    pub name: String,
    pub units: Vec<Unit>,
    /// The order in which outputs are computed within a step.
    pub order: Vec<usize>,
    pub cases: Vec<Case>,
}

impl System {
    /// The component called `name`.
    #[must_use]
    pub fn unit(&self, name: &str) -> Option<&Unit> {
        self.units.iter().find(|u| u.name == name)
    }

    /// The scenario called `name`.
    #[must_use]
    pub fn case(&self, name: &str) -> Option<&Case> {
        self.cases.iter().find(|c| c.name == name)
    }

    /// The components that can be deployed, in model order.
    pub fn sampled(&self) -> impl Iterator<Item = &Unit> {
        self.units.iter().filter(|u| u.is_sampled())
    }
}

/// Which inputs each component waits for within a step.
#[derive(Debug, Clone, Default)]
pub struct Feedthrough {
    /// Per component: the names of the inputs an output reads at once;
    /// `None` when the component has no (sound) equations.
    reads: Vec<Option<Vec<String>>>,
}

impl Feedthrough {
    /// Reads it from a model's equations.
    #[must_use]
    pub fn of(model: &Model) -> Self {
        if !model.has_equations() {
            return Self::default();
        }
        let functions = functions(model).0;
        let reads = model
            .components
            .iter()
            .map(|c| {
                let block = component_block(c, &functions)?.ok()?.0;
                Some(
                    block
                        .outputs
                        .iter()
                        .flat_map(|o| &o.feedthrough)
                        .map(|&k| block.inputs[k].name.clone())
                        .collect(),
                )
            })
            .collect();
        Self { reads }
    }

    /// Whether component `index` waits for its input `port`; `None` when
    /// its equations do not say.
    #[must_use]
    pub fn waits(&self, index: usize, port: &str) -> Option<bool> {
        let reads = self.reads.get(index)?.as_ref()?;
        Some(reads.iter().any(|r| r == port))
    }
}

fn functions(model: &Model) -> (Functions, Vec<Diag>) {
    let texts: Vec<&str> = model.functions.iter().map(|f| f.text.as_str()).collect();
    let (functions, problems) = Functions::new(&texts);
    let diags = problems
        .into_iter()
        .map(|(i, p)| diag(&p, model.functions.get(i), "functions"))
        .collect();
    (functions, diags)
}

/// A problem in a piece of the model's text, as a diagnostic on the model.
fn diag(p: &Problem, text: Option<&SourceText>, owner: &str) -> Diag {
    Diag {
        code: p.code.to_owned(),
        severity: if p.error {
            Severity::Error
        } else {
            Severity::Warning
        },
        span: text.and_then(|t| {
            if p.span.is_empty() && p.span.start == 0 {
                t.span.clone()
            } else {
                t.locate(&p.span)
            }
        }),
        msg: format!("{owner}: {}", p.msg),
    }
}

fn error(code: &str, span: Option<Range<usize>>, msg: String) -> Diag {
    Diag {
        code: code.to_owned(),
        severity: Severity::Error,
        span,
        msg,
    }
}

fn port_decl(p: &Port) -> PortDecl {
    PortDecl {
        name: p.name.clone(),
        unit: p.unit.clone(),
        boolean: p.boolean,
        range: p.range,
        safe: p.safe.unwrap_or(0.0),
    }
}

fn strings(texts: &[SourceText]) -> Vec<String> {
    texts.iter().map(|t| t.text.clone()).collect()
}

type Built = Result<(Block, aluda_math::block::Problems), aluda_math::block::Problems>;

/// The block of a component; `None` when it has no equations.
fn component_block(c: &Component, functions: &Functions) -> Option<Built> {
    let equations = c.equations.as_ref()?;
    let inputs: Vec<PortDecl> = c.inputs.iter().map(port_decl).collect();
    let outputs: Vec<PortDecl> = c.outputs.iter().map(port_decl).collect();
    let params: Vec<ParamDecl> = c
        .params
        .iter()
        .map(|p| ParamDecl {
            name: p.name.clone(),
            value: p.value,
            unit: p.unit.clone(),
            range: p.range,
        })
        .collect();
    Some(build_block(&Source {
        inputs: &inputs,
        outputs: &outputs,
        params: &params,
        timing: c
            .sample_ms
            .map_or(Timing::Continuous, |ms| Timing::Sampled {
                dt: f64::from(ms) / 1000.0,
            }),
        equations: &equations.text,
        requires: &strings(&c.requires),
        ensures: &strings(&c.ensures),
        invariants: &strings(&c.invariants),
        functions,
    }))
}

/// The text a problem is in.
fn place_text(c: &Component, place: Place) -> Option<&SourceText> {
    match place {
        Place::Equations => c.equations.as_ref(),
        Place::Requires(i) => c.requires.get(i),
        Place::Ensures(i) => c.ensures.get(i),
        Place::Invariant(i) => c.invariants.get(i),
    }
}

/// Builds the system of a model with equations, with every problem found.
/// Both are empty for a model without any.
#[must_use]
pub fn build(model: &Model) -> (Option<System>, Vec<Diag>) {
    if !model.has_equations() {
        return (None, unused_functions(model));
    }
    let (functions, mut diags) = functions(model);
    let units: Vec<Unit> = model
        .components
        .iter()
        .map(|c| unit(model, c, &functions, &mut diags))
        .collect();
    check_types(model, &mut diags);
    let sound = |diags: &[Diag]| !diags.iter().any(|d| d.severity == Severity::Error);
    if !sound(&diags) {
        return (None, diags);
    }
    let order = match order(&units) {
        Ok(order) => order,
        Err(d) => {
            diags.push(d);
            return (None, diags);
        }
    };
    let mut system = System {
        name: model.name.clone(),
        units,
        order,
        cases: Vec::new(),
    };
    system.cases = model
        .scenarios
        .iter()
        .map(|s| case(&system, model, s, &functions, &mut diags))
        .collect();
    let ok = sound(&diags);
    (ok.then_some(system), diags)
}

/// Functions in a model where nothing can call them.
fn unused_functions(model: &Model) -> Vec<Diag> {
    functions(model).1
}

fn unit(model: &Model, c: &Component, functions: &Functions, diags: &mut Vec<Diag>) -> Unit {
    let block = match component_block(c, functions) {
        Some(Ok((block, problems))) => {
            report(c, &problems, diags);
            Some(block)
        }
        Some(Err(problems)) => {
            report(c, &problems, diags);
            None
        }
        None => {
            if c.kind != "source" && !c.outputs.is_empty() {
                diags.push(error(
                    "no-behavior",
                    None,
                    format!(
                        "component `{}` has no `equations`, so nothing computes its outputs \
                         (a component the scenario drives is of kind \"source\")",
                        c.name
                    ),
                ));
            }
            None
        }
    };
    for p in c.params.iter().filter(|p| !p.value.is_finite()) {
        diags.push(error(
            "param-value",
            None,
            format!(
                "parameter `{}.{}` is not an ordinary number",
                c.name, p.name
            ),
        ));
    }
    let wires = c
        .inputs
        .iter()
        .map(|p| wire(model, c, &p.name, diags))
        .collect();
    Unit {
        name: c.name.clone(),
        block,
        inputs: c.inputs.clone(),
        outputs: c.outputs.clone(),
        wires,
        every_ms: c.sample_ms,
    }
}

fn report(c: &Component, problems: &[(Place, Problem)], diags: &mut Vec<Diag>) {
    for (place, p) in problems {
        diags.push(diag(p, place_text(c, *place), &c.name));
    }
}

fn wire(model: &Model, c: &Component, port: &str, diags: &mut Vec<Diag>) -> Wire {
    let to = format!("{}.{port}", c.name);
    let mut found = model
        .connections
        .iter()
        .filter(|k| k.to == to)
        .filter_map(|k| {
            let (from, out) = k.from.split_once('.')?;
            let unit = model.components.iter().position(|c| c.name == from)?;
            let port = model.components[unit]
                .outputs
                .iter()
                .position(|p| p.name == out)?;
            Some(Wire::From { unit, port })
        });
    let wire = found.next().unwrap_or(Wire::Free);
    if found.any(|other| other != wire) {
        diags.push(error(
            "input-driven-twice",
            None,
            format!("input `{to}` is connected to more than one output"),
        ));
    }
    wire
}

/// A condition cannot drive a number, or the other way round.
fn check_types(model: &Model, diags: &mut Vec<Diag>) {
    let boolean = |endpoint: &str, outputs: bool| {
        let (c, p) = endpoint.split_once('.')?;
        let c = model.components.iter().find(|k| k.name == c)?;
        let ports = if outputs { &c.outputs } else { &c.inputs };
        ports.iter().find(|q| q.name == p).map(|q| q.boolean)
    };
    for k in &model.connections {
        if let (Some(from), Some(to)) = (boolean(&k.from, true), boolean(&k.to, false))
            && from != to
        {
            let name = |b: bool| if b { "bool" } else { "number" };
            diags.push(error(
                "type-mismatch",
                None,
                format!(
                    "`{}` is a {} and `{}` is a {}",
                    k.from,
                    name(from),
                    k.to,
                    name(to)
                ),
            ));
        }
    }
}

/// Components in an order where each comes after the outputs it reads at
/// once; ties keep the model's order.
fn order(units: &[Unit]) -> Result<Vec<usize>, Diag> {
    // Which components each one waits for, and through which input.
    let waits: Vec<Vec<(usize, usize)>> = units
        .iter()
        .map(|u| {
            let read = |k: &usize| {
                u.block
                    .as_ref()
                    .is_some_and(|b| b.outputs.iter().any(|o| o.feedthrough.contains(k)))
            };
            (0..u.wires.len())
                .filter(read)
                .filter_map(|k| match u.wires[k] {
                    Wire::From { unit, .. } => Some((unit, k)),
                    Wire::Free => None,
                })
                .collect()
        })
        .collect();
    let mut placed = vec![false; units.len()];
    let mut order = Vec::with_capacity(units.len());
    while let Some(i) =
        (0..units.len()).find(|&i| !placed[i] && waits[i].iter().all(|&(w, _)| placed[w]))
    {
        placed[i] = true;
        order.push(i);
    }
    let Some(first) = placed.iter().position(|p| !p) else {
        return Ok(order);
    };
    // Every component left waits for another one left, so walking back
    // must come round.
    let mut walk: Vec<usize> = vec![first];
    let mut through: Vec<String> = Vec::new();
    while let Some(&(next, k)) = waits[walk[walk.len() - 1]]
        .iter()
        .find(|(w, _)| !placed[*w])
    {
        let at = walk[walk.len() - 1];
        through.push(format!("{}.{}", units[at].name, units[at].inputs[k].name));
        if let Some(from) = walk.iter().position(|&w| w == next) {
            through.drain(..from);
            break;
        }
        walk.push(next);
    }
    through.reverse();
    Err(error(
        "algebraic-loop",
        None,
        format!(
            "these inputs wait for each other in the same step: {}. Put a `state` in the loop",
            through.join(" -> ")
        ),
    ))
}

/// What `component.name` refers to. An output wins over a state of the
/// same name, which has the same value.
fn probe(system: &System, path: &str) -> Option<Probe> {
    let (unit, name) = path.split_once('.')?;
    let unit = system.units.iter().position(|u| u.name == unit)?;
    let u = &system.units[unit];
    let find = |ports: &[Port]| ports.iter().position(|p| p.name == name);
    if let Some(port) = find(&u.outputs) {
        return Some(Probe::Output { unit, port });
    }
    if let Some(port) = find(&u.inputs) {
        return Some(Probe::Input { unit, port });
    }
    let states = &u.block.as_ref()?.states;
    let state = states.iter().position(|s| s.name == name)?;
    Some(Probe::State { unit, state })
}

/// Whether a scenario may set the value.
fn can_set(system: &System, p: Probe) -> bool {
    match p {
        Probe::Output { unit, .. } => system.units[unit].block.is_none(),
        Probe::Input { unit, port } => system.units[unit].wires[port] == Wire::Free,
        Probe::State { .. } => false,
    }
}

fn case(
    system: &System,
    model: &Model,
    s: &Scenario,
    functions: &Functions,
    diags: &mut Vec<Diag>,
) -> Case {
    let mut overrides = Vec::new();
    for o in &s.overrides {
        let found = o.path.split_once('.').and_then(|(c, p)| {
            let unit = system.units.iter().position(|u| u.name == c)?;
            let block = system.units[unit].block.as_ref()?;
            let param = block.params.iter().position(|q| q.name == p)?;
            Some((unit, param))
        });
        match found {
            Some((unit, param)) if o.value.is_finite() => overrides.push((unit, param, o.value)),
            Some(_) => diags.push(error(
                "param-value",
                None,
                format!(
                    "scenario `{}`: `{}` is not an ordinary number",
                    s.name, o.path
                ),
            )),
            None => diags.push(error(
                "unknown-override",
                None,
                format!(
                    "scenario `{}` overrides `{}`, which is not a parameter",
                    s.name, o.path
                ),
            )),
        }
    }
    let mut settings = Vec::new();
    for i in &s.inputs {
        match probe(system, &i.path).filter(|p| can_set(system, *p)) {
            Some(p) => settings.push((p, i.value)),
            None => diags.push(error(
                "scenario-input",
                i.span.clone(),
                format!(
                    "scenario `{}` sets `{}`, which is neither an output of a source nor an \
                     unconnected input",
                    s.name, i.path
                ),
            )),
        }
    }
    let expect = s
        .expect
        .iter()
        .filter_map(|t| expectation(system, model, s, t, functions, diags))
        .collect();
    Case {
        name: s.name.clone(),
        t_end_s: s.t_end_s,
        overrides,
        settings,
        expect,
    }
}

fn expectation(
    system: &System,
    model: &Model,
    s: &Scenario,
    text: &SourceText,
    functions: &Functions,
    diags: &mut Vec<Diag>,
) -> Option<Expectation> {
    let owner = format!("scenario `{}`", s.name);
    let parsed = match parse_expr(&text.text) {
        Ok(e) => e,
        Err(p) => {
            diags.push(diag(&p, Some(text), &owner));
            return None;
        }
    };
    let mut names: Vec<String> = Vec::new();
    let mut unknown = false;
    parsed.visit(&mut |e| {
        let ExprKind::Name(n) = &e.kind else { return };
        if n == "pi" || names.contains(n) {
            return;
        }
        if probe(system, n).is_none() {
            unknown = true;
            let p = Problem::error(
                "eq-unknown-name",
                e.span.clone(),
                format!("`{n}` is not a value of this model; write `component.name`"),
            );
            diags.push(diag(&p, Some(text), &owner));
        }
        names.push(n.clone());
    });
    if unknown {
        return None;
    }
    let reads: Vec<Probe> = names.iter().filter_map(|n| probe(system, n)).collect();
    let inputs: Vec<PortDecl> = names
        .iter()
        .zip(&reads)
        .map(|(n, p)| probe_port(model, n, *p))
        .collect();
    let built = build_block(&Source {
        inputs: &inputs,
        outputs: &[],
        params: &[],
        timing: Timing::Continuous,
        equations: "",
        requires: &[],
        ensures: core::slice::from_ref(&text.text),
        invariants: &[],
        functions,
    });
    let (block, problems) = match built {
        Ok((b, p)) => (Some(b), p),
        Err(p) => (None, p),
    };
    diags.extend(problems.iter().map(|(_, p)| diag(p, Some(text), &owner)));
    Some(Expectation {
        text: text.text.trim().to_owned(),
        reads,
        block: block?,
    })
}

/// A probed value as an input of the expectation's block.
fn probe_port(model: &Model, name: &str, p: Probe) -> PortDecl {
    let port = match p {
        Probe::Output { unit, port } => model.components[unit].outputs.get(port),
        Probe::Input { unit, port } => model.components[unit].inputs.get(port),
        Probe::State { .. } => None,
    };
    PortDecl {
        name: name.to_owned(),
        unit: port.and_then(|p| p.unit.clone()),
        boolean: port.is_some_and(|p| p.boolean),
        ..PortDecl::default()
    }
}
