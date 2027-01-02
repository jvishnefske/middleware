//! Runs any model whose components carry equations.
//!
//! [`run`] takes the [`System`] that `aluda_ir::system::build` gives and
//! one of its scenarios. Every component is evaluated through the same
//! [`wire_core::real::Program`] that the payload compiler emits, so a
//! deployed component computes what was simulated, bit for bit.
//!
//! # Time
//!
//! The base step is [`STEP_S`]. At every base step, in this order:
//!
//! 1. outputs are computed in the system's order, sampled components only
//!    when their period has come round (they all start at time 0);
//! 2. the sampled components that ran take their new states;
//! 3. values are recorded and the contracts are checked;
//! 4. all continuous components are integrated together over one step by
//!    [`Rk4`], with the sampled outputs held.
//!
//! Time is an integer step count, as everywhere in this crate.
//!
//! # Contracts
//!
//! A run checks every `ensures`, `invariants`, output range and input
//! range, and every division, root, logarithm and angle, at every step and reports the first time each fails. That is a
//! test, not a proof: it speaks for this run alone.

use core::cell::RefCell;

use aluda_ir::system::{Case, Probe, System, Unit, Wire};
use aluda_math::dag::Id;
use aluda_math::lower;
use wire_core::real::{Helpers, Program};

use crate::{Dynamics, Recorder, Rk4};

/// The base step in seconds.
pub const STEP_S: f64 = 1e-3;
/// Longest run, in base steps (ten simulated minutes).
pub const MAX_STEPS: usize = 600_000;

/// Something the model promised that did not hold.
#[derive(Debug, Clone, PartialEq)]
pub struct Breach {
    pub unit: String,
    /// What was promised.
    pub what: String,
    /// When it first failed, in seconds.
    pub first_s: f64,
    /// At how many steps it failed.
    pub steps: usize,
}

/// One `expect` of the scenario after the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub text: String,
    pub holds: bool,
}

/// What a run gave.
#[derive(Debug, Clone)]
pub struct SystemRun {
    pub scenario: String,
    /// Every output, then every state that is not one, as
    /// `component.name`, at every base step.
    pub recorder: Recorder,
    pub breaches: Vec<Breach>,
    pub expect: Vec<Outcome>,
    /// The time reached: the scenario's end, unless the run stopped.
    pub t_end_s: f64,
    /// Why the run stopped early.
    pub stopped: Option<String>,
}

impl SystemRun {
    /// Whether the run reached its end with every promise kept and every
    /// expectation met.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.stopped.is_none() && self.breaches.is_empty() && self.expect.iter().all(|e| e.holds)
    }

    /// The last value of a recorded signal.
    #[must_use]
    pub fn last(&self, name: &str) -> Option<f64> {
        self.recorder.trace(name)?.last().map(|&(_, v)| v)
    }
}

/// A promise checked while running: a condition that must be 1 whenever
/// the step's assumptions hold.
struct Watch {
    unit: usize,
    what: String,
    /// Whether it is only promised while the assumptions hold.
    assumes: bool,
    first: Option<usize>,
    steps: usize,
}

/// One component ready to run.
struct Machine {
    /// Base steps between two runs; 0 when continuous.
    every: usize,
    inputs: usize,
    outputs: Program,
    /// The next state, or its derivative.
    moves: Program,
    /// The assumptions, then every watched condition.
    checks: Program,
}

fn machine(unit: &Unit, params: &[f64], watches: &mut Vec<Watch>, index: usize) -> Option<Machine> {
    let b = unit.block.as_ref()?;
    let n = b.inputs.len();
    let mut dag = b.dag.clone();
    let outputs: Vec<Id> = b.outputs.iter().map(|o| o.id).collect();
    let moves: Vec<Id> = b.states.iter().map(|s| s.next).collect();
    let mut checks = vec![b.assumed, b.ok];
    let mut watch = |what: String, assumes: bool| {
        watches.push(Watch {
            unit: index,
            what,
            assumes,
            first: None,
            steps: 0,
        });
    };
    watch(
        "takes its step: its inputs are in range and its results are numbers".to_owned(),
        false,
    );
    for s in &b.sites {
        let unused = dag.not(s.path);
        checks.push(dag.or(unused, s.goal));
        watch(format!("`{}` {}", s.within, s.kind.describe()), false);
    }
    for (o, port) in b.outputs.iter().zip(&b.output_ports) {
        if let (Some(id), Some((lo, hi))) = (o.in_range, port.range) {
            checks.push(id);
            watch(format!("`{}` within {lo} and {hi}", o.name), true);
        }
    }
    for c in b.ensures.iter().chain(&b.invariants) {
        checks.push(c.id);
        watch(c.text.clone(), true);
    }
    let compile = |roots: &[Id]| lower::program(&dag, n, params, roots);
    Some(Machine {
        every: unit.every_ms.map_or(0, |ms| ms as usize),
        inputs: n,
        outputs: compile(&outputs),
        moves: compile(&moves),
        checks: compile(&checks),
    })
}

/// The values of a running system.
struct Values {
    /// Input words then state words of each component.
    words: Vec<Vec<f64>>,
    outputs: Vec<Vec<f64>>,
}

struct Engine<'a> {
    system: &'a System,
    machines: Vec<Option<Machine>>,
    helpers: Helpers,
}

impl Engine<'_> {
    /// Copies the values a component reads into its input words.
    fn latch(&self, v: &mut Values, unit: usize) {
        for (k, wire) in self.system.units[unit].wires.iter().enumerate() {
            if let Wire::From { unit: from, port } = *wire {
                v.words[unit][k] = v.outputs[from][port];
            }
        }
    }

    /// Computes the outputs of the components `due` says, in order.
    fn outputs(&self, v: &mut Values, due: impl Fn(&Machine) -> bool) {
        for &u in &self.system.order {
            let Some(m) = self.machines[u].as_ref().filter(|m| due(m)) else {
                continue;
            };
            self.latch(v, u);
            v.outputs[u] = lower::run(&m.outputs, &v.words[u], &self.helpers);
        }
    }

    /// The new states, or derivatives, of one component.
    fn moves(&self, v: &mut Values, unit: usize, m: &Machine) -> Vec<f64> {
        self.latch(v, unit);
        lower::run(&m.moves, &v.words[unit], &self.helpers)
    }

    fn continuous(&self) -> impl Iterator<Item = (usize, &Machine)> {
        self.machines
            .iter()
            .enumerate()
            .filter_map(|(u, m)| Some((u, m.as_ref()?)))
            .filter(|(_, m)| m.every == 0)
    }
}

/// The continuous components as one set of differential equations.
struct Flow<'a, 'b> {
    engine: &'a Engine<'b>,
    /// The sampled outputs are held here; the rest is scratch.
    values: RefCell<&'a mut Values>,
    size: usize,
}

impl Dynamics for Flow<'_, '_> {
    fn n_states(&self) -> usize {
        self.size
    }

    fn deriv(&self, _t: f64, x: &[f64], _u: &[f64], dx: &mut [f64]) {
        let mut values = self.values.borrow_mut();
        load(self.engine, &mut values, x);
        self.engine.outputs(&mut values, |m| m.every == 0);
        let mut at = 0;
        for (u, m) in self.engine.continuous() {
            let d = self.engine.moves(&mut values, u, m);
            dx[at..at + d.len()].copy_from_slice(&d);
            at += d.len();
        }
    }
}

/// Puts the flat continuous state into the components' words.
fn load(engine: &Engine<'_>, v: &mut Values, x: &[f64]) {
    let mut at = 0;
    for (u, m) in engine.continuous() {
        let states = &mut v.words[u][m.inputs..];
        states.copy_from_slice(&x[at..at + states.len()]);
        at += states.len();
    }
}

fn probe(system: &System, v: &Values, p: Probe) -> f64 {
    match p {
        Probe::Output { unit, port } => v.outputs[unit][port],
        Probe::Input { unit, port } => match system.units[unit].wires[port] {
            Wire::From { unit, port } => v.outputs[unit][port],
            Wire::Free => v.words[unit][port],
        },
        Probe::State { unit, state } => v.words[unit][system.units[unit].inputs.len() + state],
    }
}

/// The names of what is recorded, with what to read.
fn signals(system: &System) -> Vec<(String, Probe)> {
    let mut out = Vec::new();
    for (unit, u) in system.units.iter().enumerate() {
        for (port, p) in u.outputs.iter().enumerate() {
            out.push((
                format!("{}.{}", u.name, p.name),
                Probe::Output { unit, port },
            ));
        }
        let states = u.block.iter().flat_map(|b| &b.states).enumerate();
        for (state, s) in states {
            if !u.outputs.iter().any(|p| p.name == s.name) {
                out.push((
                    format!("{}.{}", u.name, s.name),
                    Probe::State { unit, state },
                ));
            }
        }
    }
    out
}

/// One sample of a component, as it was simulated: what a payload in its
/// place is given and has to answer.
#[derive(Debug, Clone, Copy)]
pub struct Sample<'a> {
    /// The component's position in the system.
    pub unit: usize,
    /// How many samples it took before this one.
    pub index: usize,
    /// Its inputs, in port order.
    pub inputs: &'a [f64],
    /// The outputs of every component at this time, its own included.
    pub outputs: &'a [Vec<f64>],
}

/// Runs one scenario.
#[must_use]
pub fn run(system: &System, case: &Case) -> SystemRun {
    run_watched(system, case, &mut |_| {})
}

/// The parameter values of component `unit` in a scenario.
#[must_use]
pub fn case_params(system: &System, case: &Case, unit: usize) -> Vec<f64> {
    let mut params = system.units[unit].param_values();
    for &(_, param, value) in case.overrides.iter().filter(|o| o.0 == unit) {
        params[param] = value;
    }
    params
}

/// As [`run`], and shows every sample of every sampled component to
/// `watch` as it is taken.
#[must_use]
pub fn run_watched(system: &System, case: &Case, watch: &mut dyn FnMut(&Sample<'_>)) -> SystemRun {
    let mut watches = Vec::new();
    let mut values = Values {
        words: Vec::new(),
        outputs: Vec::new(),
    };
    let mut machines = Vec::new();
    for (i, unit) in system.units.iter().enumerate() {
        let params = case_params(system, case, i);
        let mut words = vec![0.0; unit.inputs.len()];
        if let Some(b) = &unit.block {
            words.extend(lower::starts(b, &params));
        }
        values.words.push(words);
        values.outputs.push(vec![0.0; unit.outputs.len()]);
        machines.push(machine(unit, &params, &mut watches, i));
    }
    for &(p, value) in &case.settings {
        match p {
            Probe::Output { unit, port } => values.outputs[unit][port] = value,
            Probe::Input { unit, port } => values.words[unit][port] = value,
            Probe::State { .. } => {}
        }
    }
    let engine = Engine {
        system,
        machines,
        helpers: Helpers::new(),
    };
    simulate(&engine, case, values, watches, watch)
}

fn simulate(
    engine: &Engine<'_>,
    case: &Case,
    mut values: Values,
    mut watches: Vec<Watch>,
    watch: &mut dyn FnMut(&Sample<'_>),
) -> SystemRun {
    let system = engine.system;
    let signals = signals(system);
    let wanted = libm::floor(case.t_end_s / STEP_S + 0.5).max(0.0) as usize;
    let steps = wanted.min(MAX_STEPS);
    let mut recorder = Recorder::new();
    let mut stopped = None;
    let mut reached = steps;
    let mut x: Vec<f64> = engine
        .continuous()
        .flat_map(|(u, m)| values.words[u][m.inputs..].to_vec())
        .collect();
    for i in 0..=steps {
        let t = i as f64 * STEP_S;
        let due = |m: &Machine| m.every == 0 || i % m.every == 0;
        engine.outputs(&mut values, due);
        check(engine, &mut values, &mut watches, i, due);
        for (unit, m) in engine.machines.iter().enumerate() {
            if let Some(m) = m.as_ref().filter(|m| m.every != 0 && due(m)) {
                watch(&Sample {
                    unit,
                    index: i / m.every,
                    inputs: &values.words[unit][..m.inputs],
                    outputs: &values.outputs,
                });
            }
        }
        for (name, p) in &signals {
            recorder.push(name, t, probe(system, &values, *p));
        }
        let broken = signals
            .iter()
            .find(|(_, p)| !probe(system, &values, *p).is_finite());
        if let Some((name, _)) = broken {
            stopped = Some(format!("`{name}` stopped being a number at {t:.3} s"));
            reached = i;
            break;
        }
        if i == steps {
            break;
        }
        // Every component that ran sees the same outputs, so the new
        // states are taken together.
        let moved: Vec<(usize, Vec<f64>)> = engine
            .machines
            .iter()
            .enumerate()
            .filter_map(|(u, m)| Some((u, m.as_ref()?)))
            .filter(|(_, m)| m.every != 0 && due(m))
            .map(|(u, m)| (u, engine.moves(&mut values, u, m)))
            .collect();
        for (u, states) in moved {
            let n = system.units[u].inputs.len();
            values.words[u][n..].copy_from_slice(&states);
        }
        if !x.is_empty() {
            let flow = Flow {
                engine,
                size: x.len(),
                values: RefCell::new(&mut values),
            };
            Rk4.step(&flow, t, STEP_S, &mut x, &[]);
            load(engine, &mut values, &x);
        }
    }
    if stopped.is_none() && steps < wanted {
        stopped = Some(format!(
            "a run is at most {} s long",
            MAX_STEPS as f64 * STEP_S
        ));
    }
    SystemRun {
        scenario: case.name.clone(),
        recorder,
        breaches: breaches(system, watches),
        expect: expectations(engine, case, &values),
        t_end_s: reached as f64 * STEP_S,
        stopped,
    }
}

fn check(
    engine: &Engine<'_>,
    values: &mut Values,
    watches: &mut [Watch],
    step: usize,
    due: impl Fn(&Machine) -> bool,
) {
    let mut at = 0;
    for (u, m) in engine.machines.iter().enumerate() {
        let Some(m) = m else { continue };
        let count = m.checks.outputs.len() - 1;
        let mine = &mut watches[at..at + count];
        at += count;
        if !due(m) {
            continue;
        }
        engine.latch(values, u);
        let held = lower::run(&m.checks, &values.words[u], &engine.helpers);
        for (w, &h) in mine.iter_mut().zip(&held[1..]) {
            if h == 0.0 && (!w.assumes || held[0] != 0.0) {
                w.first.get_or_insert(step);
                w.steps += 1;
            }
        }
    }
}

fn breaches(system: &System, watches: Vec<Watch>) -> Vec<Breach> {
    watches
        .into_iter()
        .filter_map(|w| {
            Some(Breach {
                unit: system.units[w.unit].name.clone(),
                what: w.what,
                first_s: w.first? as f64 * STEP_S,
                steps: w.steps,
            })
        })
        .collect()
}

fn expectations(engine: &Engine<'_>, case: &Case, values: &Values) -> Vec<Outcome> {
    case.expect
        .iter()
        .map(|e| {
            let words: Vec<f64> = e
                .reads
                .iter()
                .map(|&p| probe(engine.system, values, p))
                .collect();
            let roots: Vec<Id> = e.block.ensures.iter().map(|c| c.id).collect();
            let p = lower::program(&e.block.dag, words.len(), &[], &roots);
            Outcome {
                text: e.text.clone(),
                holds: lower::run(&p, &words, &engine.helpers)
                    .iter()
                    .all(|&v| v != 0.0),
            }
        })
        .collect()
}

/// The cells of a sweep: the scenario of each, named `<sweep>#<i>`, with
/// the axis values that set it apart.
#[must_use]
pub fn sweep_cases(
    system: &System,
    name: &str,
    base: &Case,
    config: &crate::sweep::SweepConfig,
) -> Vec<(Case, Vec<(String, f64)>)> {
    let find = |path: &str| {
        let (unit, param) = path.split_once('.')?;
        let unit = system.units.iter().position(|u| u.name == unit)?;
        let params = &system.units[unit].block.as_ref()?.params;
        Some((unit, params.iter().position(|p| p.name == param)?))
    };
    crate::sweep::cell_overrides(config)
        .into_iter()
        .enumerate()
        .map(|(i, values)| {
            let mut case = base.clone();
            case.name = format!("{name}#{i}");
            case.overrides.extend(
                values
                    .iter()
                    .filter_map(|(path, v)| find(path).map(|(unit, param)| (unit, param, *v))),
            );
            (case, values)
        })
        .collect()
}
