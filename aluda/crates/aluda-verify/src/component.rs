//! The promises of one component, and how each is settled.

use aluda_math::block::{Block, Place, Timing};
use aluda_math::dag::{Dag, Id, Node};
use aluda_math::interval::{Range, Region};
use aluda_math::lower::{open_program, run};
use wire_core::real::Helpers;

use crate::question::{Point, Question, Space};
use crate::sample::{self, Draw};
use crate::{Example, Feed, Found, Solver, Spot, Verdict, boxes};

/// Steps followed from the start when looking for a run that breaks a
/// promise.
pub const MAX_TRACE: usize = 60;
/// Runs followed.
const RUNS: usize = 60;
/// Steps written out for the solver.
const MAX_UNROLL: usize = 3;

/// A promise: `goal` holds whenever all of `given` do.
struct Promise {
    spot: Spot,
    what: String,
    given: Vec<Id>,
    goal: Id,
}

/// A component being checked.
pub(crate) struct Subject<'a> {
    block: &'a Block,
    dag: Dag,
    space: Space,
    solver: Option<Solver<'a>>,
    sampled: bool,
    /// Invariants that are proved, which every later promise may use.
    known: Vec<Id>,
    /// Whether every one of them is proved for the running arithmetic.
    known_exactly: bool,
    /// The next state as the equations say, as numbers.
    nexts: Vec<Id>,
}

/// How a question ended.
enum Answer {
    None { by: String, exact_only: bool },
    Point(Point),
    Open(String),
}

pub(crate) fn feed_text(port: &str, f: &Feed) -> String {
    format!(
        "`{port}` stays within {} and {}, which `{}` relies on",
        f.range.0, f.range.1, f.to
    )
}

impl<'a> Subject<'a> {
    pub(crate) fn new(block: &'a Block, solver: Option<Solver<'a>>) -> Self {
        let range = |r: Option<(f64, f64)>, boolean: bool| match r {
            _ if boolean => Range::new(0.0, 1.0),
            Some((lo, hi)) => Range::new(lo, hi),
            None => Range::FINITE,
        };
        let inputs: Vec<Range> = block
            .inputs
            .iter()
            .map(|p| range(p.range, p.boolean))
            .collect();
        let states = block
            .states
            .iter()
            .map(|s| range(None, s.boolean))
            .collect();
        let params: Vec<Range> = block
            .params
            .iter()
            .map(|p| match p.range {
                Some((lo, hi)) => Range::new(lo, hi),
                None => Range::point(p.value),
            })
            .collect();
        let booleans = block
            .inputs
            .iter()
            .map(|p| p.boolean)
            .chain(block.states.iter().map(|s| s.boolean))
            .chain(params.iter().map(|_| false))
            .collect();
        let mut dag = block.dag.clone();
        let nexts = block.states.iter().map(|s| dag.as_number(s.raw)).collect();
        Self {
            block,
            dag,
            space: Space {
                region: Region {
                    inputs,
                    states,
                    params,
                },
                booleans,
            },
            solver,
            sampled: matches!(block.timing, Timing::Sampled { .. }),
            known: Vec::new(),
            known_exactly: true,
            nexts,
        }
    }

    pub(crate) fn check(&mut self, feeds: &[Feed]) -> Vec<Found> {
        let mut out = Vec::new();
        if let Some(found) = self.assumptions() {
            // Everything follows from a contradiction, so nothing else is
            // worth saying.
            return vec![found];
        }
        if self.sampled && !self.nexts.is_empty() {
            let starts: Vec<Id> = self.block.states.iter().map(|s| s.init).collect();
            self.space.region.states = boxes::reachable(
                &self.dag,
                &self.space,
                &starts,
                &self.nexts,
                &[self.block.ok],
            );
        }
        self.invariants(&mut out);
        let promises = self.promises(feeds);
        let runs = self.follow_runs(&promises);
        for (p, run) in promises.iter().zip(runs) {
            let verdict = match run {
                Some(example) => Verdict::Fails(example),
                None => self.settle(p),
            };
            let verdict = self.soften(p, verdict);
            out.push((p.spot.clone(), p.what.clone(), verdict));
        }
        out
    }

    /// A problem when no input satisfies what the component assumes.
    fn assumptions(&self) -> Option<Found> {
        let facts = [self.block.assumed];
        let broken = match self.ask(&facts) {
            Answer::None { .. } => "its assumptions contradict each other: no input meets them all",
            _ => return None,
        };
        Some((
            self.block
                .requires
                .first()
                .map_or(Spot::Nowhere, |c| Spot::Whole(c.place)),
            "can take a step at all".to_owned(),
            Verdict::Unknown(broken.to_owned()),
        ))
    }

    /// Proves the invariants together: each step may rely on all of them,
    /// so when one is not kept the rest are tried again without it.
    fn invariants(&mut self, out: &mut Vec<Found>) {
        let clauses = &self.block.invariants;
        if !self.sampled {
            out.extend(clauses.iter().map(|c| {
                let how = "checked while simulating: the component is continuous";
                let verdict = Verdict::Checked(how.to_owned());
                (Spot::Whole(c.place), c.text.clone(), verdict)
            }));
            return;
        }
        let mut verdicts: Vec<Option<Verdict>> = clauses.iter().map(|_| None).collect();
        let starts: Vec<Promise> = clauses
            .iter()
            .map(|c| {
                let goal = self.at_start(c.id);
                self.promise(Spot::Whole(c.place), &c.text, &[], goal)
            })
            .collect();
        let held: Vec<Promise> = clauses
            .iter()
            .map(|c| self.promise(Spot::Whole(c.place), &c.text, &[], c.id))
            .collect();
        let runs = self.follow_runs(&held);
        for (i, run) in runs.into_iter().enumerate() {
            verdicts[i] = match run {
                Some(example) => Some(Verdict::Fails(example)),
                None => Some(self.settle(&starts[i])).filter(|v| !v.is_settled()),
            };
        }
        loop {
            let left: Vec<usize> = (0..clauses.len())
                .filter(|&i| verdicts[i].is_none())
                .collect();
            let given: Vec<Id> = left.iter().map(|&i| clauses[i].id).collect();
            let steps: Vec<(usize, Verdict)> = left
                .iter()
                .map(|&i| (i, self.kept(clauses[i].id, &given)))
                .collect();
            if let Some((i, v)) = steps.iter().find(|(_, v)| !v.is_settled()) {
                verdicts[*i] = Some(v.clone());
                continue;
            }
            self.known_exactly = steps
                .iter()
                .all(|(_, v)| matches!(v, Verdict::Proved { .. }));
            for (i, v) in steps {
                verdicts[i] = Some(v);
            }
            self.known = given;
            break;
        }
        let verdicts = verdicts.into_iter().flatten();
        out.extend(
            clauses
                .iter()
                .zip(verdicts)
                .map(|(c, v)| (Spot::Whole(c.place), c.text.clone(), v)),
        );
    }

    /// Whether a step that starts with `given` ends with `clause`.
    fn kept(&mut self, clause: Id, given: &[Id]) -> Verdict {
        let after = self.after_step(clause);
        let mut given = given.to_vec();
        given.push(self.block.ok);
        let p = self.promise(Spot::Nowhere, "", &given, after);
        match self.settle(&p) {
            Verdict::Proved { by } => Verdict::Proved {
                by: format!("induction, {by}"),
            },
            Verdict::ProvedExact { by } => Verdict::ProvedExact {
                by: format!("induction, {by}"),
            },
            other => other,
        }
    }

    fn at_start(&mut self, id: Id) -> Id {
        let states = &self.block.states;
        self.dag.substitute(&[id], |n| match n {
            Node::State(k) => Some(states[k as usize].init),
            _ => None,
        })[0]
    }

    fn after_step(&mut self, id: Id) -> Id {
        let nexts = &self.nexts;
        self.dag.substitute(&[id], |n| match n {
            Node::State(k) => Some(nexts[k as usize]),
            _ => None,
        })[0]
    }

    fn promise(&self, spot: Spot, what: &str, given: &[Id], goal: Id) -> Promise {
        Promise {
            spot,
            what: what.to_owned(),
            given: given.to_vec(),
            goal,
        }
    }

    /// Everything but the invariants.
    fn promises(&mut self, feeds: &[Feed]) -> Vec<Promise> {
        let b = self.block;
        let mut out = Vec::new();
        for s in &b.sites {
            // Inside `requires` nothing but the input ranges is given yet.
            let assumed = match s.place {
                Place::Requires(_) => self.inputs_allowed(),
                _ => b.assumed,
            };
            let what = match s.place {
                Place::Equations => format!("`{}` {}", s.within, s.kind.describe()),
                _ => format!("the clause {}", s.kind.describe()),
            };
            out.push(self.promise(
                Spot::Text(s.place, s.span.clone()),
                &what,
                &[assumed, s.path],
                s.goal,
            ));
        }
        if self.sampled {
            let numbers = self.ordinary_results();
            let what = "every step can be taken: no result is infinite or undefined";
            out.push(self.promise(Spot::Nowhere, what, &[b.assumed], numbers));
        }
        for (o, port) in b.outputs.iter().zip(&b.output_ports) {
            if let (Some(goal), Some((lo, hi))) = (o.in_range, port.range) {
                let what = format!("`{}` stays within {lo} and {hi}", o.name);
                out.push(self.promise(Spot::Nowhere, &what, &[b.ok], goal));
            }
        }
        for c in &b.ensures {
            out.push(self.promise(Spot::Whole(c.place), &c.text, &[b.ok], c.id));
        }
        for f in feeds {
            let o = &b.outputs[f.port];
            let raw = self.dag.as_number(o.raw);
            let safe = self.dag.num(b.output_ports[f.port].safe);
            let goal = self.dag.in_range(raw, f.range);
            let safe = self.dag.in_range(safe, f.range);
            let goal = self.dag.and(goal, safe);
            out.push(self.promise(Spot::Nowhere, &feed_text(&o.name, f), &[b.ok], goal));
        }
        out
    }

    fn inputs_allowed(&mut self) -> Id {
        let mut all = self.dag.truth(true);
        for (k, p) in self.block.inputs.iter().enumerate() {
            if let Some(range) = p.range {
                let x = self.dag.add(Node::Input(k as u32));
                let inside = self.dag.in_range(x, range);
                all = self.dag.and(all, inside);
            }
        }
        all
    }

    fn ordinary_results(&mut self) -> Id {
        let results: Vec<Id> = self
            .block
            .outputs
            .iter()
            .map(|o| o.raw)
            .chain(self.block.states.iter().map(|s| s.raw))
            .filter(|&id| !self.dag.is_condition(id))
            .collect();
        let mut all = self.dag.truth(true);
        for id in results {
            let finite = self.dag.finite(id);
            all = self.dag.and(all, finite);
        }
        all
    }

    /// What would break a promise.
    fn breaking(&mut self, p: &Promise) -> Vec<Id> {
        let mut facts = p.given.clone();
        facts.extend(&self.known);
        facts.push(self.dag.not(p.goal));
        facts
    }

    fn settle(&mut self, p: &Promise) -> Verdict {
        let facts = self.breaking(p);
        match self.ask(&facts) {
            Answer::None { by, exact_only } if exact_only || !self.known_exactly => {
                Verdict::ProvedExact { by }
            }
            Answer::None { by, .. } => Verdict::Proved { by },
            Answer::Open(why) => Verdict::Unknown(why),
            Answer::Point(point) => {
                let question = self.question(&facts);
                if !question.reads_state() {
                    return Verdict::Fails(self.example(&point, 0, &question.leaves()));
                }
                let leaves = question.leaves();
                match self.sampled.then(|| self.unroll(&facts)).flatten() {
                    Some(example) => Verdict::Fails(example),
                    None => Verdict::MayFail(self.example(&point, 0, &leaves)),
                }
            }
        }
    }

    /// Nothing here follows a continuous state over time, so what hangs on
    /// one is left to the checks that run.
    fn soften(&self, p: &Promise, v: Verdict) -> Verdict {
        if self.sampled || !matches!(v, Verdict::MayFail(_) | Verdict::Unknown(_)) {
            return v;
        }
        let feeds = p.what.contains("relies on");
        Verdict::Checked(if feeds {
            "checked as it arrives: nothing bounds a continuous state".to_owned()
        } else {
            "checked while simulating: nothing bounds a continuous state".to_owned()
        })
    }

    fn question<'q>(&'q self, facts: &'q [Id]) -> Question<'q> {
        Question {
            dag: &self.dag,
            space: &self.space,
            facts,
        }
    }

    fn ask(&self, facts: &[Id]) -> Answer {
        ask(&self.question(facts), self.solver)
    }

    /// Names and values of the chosen leaves of a point.
    fn example(&self, point: &[f64], after_steps: usize, leaves: &[usize]) -> Example {
        let b = self.block;
        let names = b
            .inputs
            .iter()
            .map(|p| &p.name)
            .chain(b.states.iter().map(|s| &s.name))
            .chain(b.params.iter().map(|p| &p.name));
        let fixed = b.inputs.len() + b.states.len();
        let tunable = |at: usize| at < fixed || b.params[at - fixed].range.is_some();
        Example {
            after_steps,
            values: names
                .zip(point)
                .enumerate()
                .filter(|(at, _)| leaves.contains(at) && tunable(*at))
                .map(|(_, (n, v))| (n.clone(), *v))
                .collect(),
        }
    }

    /// Follows runs from the start with drawn inputs, and gives the first
    /// step that breaks each promise.
    fn follow_runs(&mut self, promises: &[Promise]) -> Vec<Option<Example>> {
        let mut found: Vec<Option<Example>> = promises.iter().map(|_| None).collect();
        if !self.sampled || promises.is_empty() {
            return found;
        }
        let b = self.block;
        let (n, m) = (b.inputs.len(), b.states.len());
        let broken: Vec<Id> = promises
            .iter()
            .map(|p| {
                let mut all = self.dag.not(p.goal);
                for &g in &p.given {
                    all = self.dag.and(all, g);
                }
                all
            })
            .collect();
        let leaves: Vec<Vec<usize>> = broken
            .iter()
            .map(|&id| self.question(&[id]).leaves())
            .collect();
        let mut roots = broken;
        roots.extend(b.states.iter().map(|s| s.next));
        let step = open_program(&self.dag, n, m, &roots);
        let starts: Vec<Id> = b.states.iter().map(|s| s.init).collect();
        let start = open_program(&self.dag, n, m, &starts);
        let helpers = Helpers::new();
        let notable = sample::notable(self.dag.nodes());
        let mut draw = Draw::new(2);
        for _ in 0..RUNS {
            let mut point = sample::point(&self.space, &mut draw, &notable);
            let first = run(&start, &point, &helpers);
            point[n..n + m].copy_from_slice(&first);
            let steady = draw.unit() < 0.5;
            for taken in 0..MAX_TRACE {
                let results = run(&step, &point, &helpers);
                let (broken, next) = results.split_at(promises.len());
                for (i, _) in broken.iter().enumerate().filter(|(_, v)| **v != 0.0) {
                    if found[i].is_none() {
                        found[i] = Some(self.example(&point, taken, &leaves[i]));
                    }
                }
                if !steady {
                    let fresh = sample::point(&self.space, &mut draw, &notable);
                    point[..n].copy_from_slice(&fresh[..n]);
                }
                point[n..n + m].copy_from_slice(next);
            }
        }
        found
    }

    /// Writes the first steps of a run out as one formula, so that the
    /// state is what the steps make it.
    fn unroll(&mut self, facts: &[Id]) -> Option<Example> {
        let b = self.block;
        let n = b.inputs.len();
        let m = b.states.len();
        let mut states: Vec<Id> = b.states.iter().map(|s| s.init).collect();
        let guarded: Vec<Id> = b.states.iter().map(|s| s.next).collect();
        let mut space = self.space.clone();
        space.region.states.clear();
        space.booleans.drain(n..n + m);
        for taken in 0..=MAX_UNROLL {
            let at = |k: u32| (k as usize + taken * n) as u32;
            let inputs: Vec<Id> = (0..n as u32)
                .map(|k| self.dag.add(Node::Input(at(k))))
                .collect();
            let swap = |node: Node| match node {
                Node::Input(k) => Some(inputs[k as usize]),
                Node::State(k) => Some(states[k as usize]),
                _ => None,
            };
            let now = self.dag.substitute(facts, swap);
            let question = Question {
                dag: &self.dag,
                space: &space,
                facts: &now,
            };
            if let Answer::Point(point) = ask(&question, self.solver) {
                return Some(self.last_step(&point, taken, &states, facts));
            }
            states = self.dag.substitute(&guarded, swap);
            let (ranges, flags) = (&self.space.region.inputs, &self.space.booleans[..n]);
            space.region.inputs.extend(ranges.iter().copied());
            let end = space.region.inputs.len() - n;
            space.booleans.splice(end..end, flags.iter().copied());
        }
        None
    }

    /// The point of the step after `taken` others, out of the values
    /// chosen for all of them.
    fn last_step(&self, point: &[f64], taken: usize, states: &[Id], facts: &[Id]) -> Example {
        let b = self.block;
        let n = b.inputs.len();
        let all_inputs = n * (taken + 1);
        let values = run(
            &open_program(&self.dag, all_inputs, 0, states),
            point,
            &Helpers::new(),
        );
        let mut last = point[taken * n..all_inputs].to_vec();
        last.extend(values);
        last.extend(&point[all_inputs..]);
        self.example(&last, taken, &self.question(facts).leaves())
    }
}

/// Puts a question to each method in turn.
fn ask(q: &Question<'_>, solver: Option<Solver<'_>>) -> Answer {
    match first_answer(q, solver) {
        Answer::Point(point) => Answer::Point(tidy(q, point)),
        other => other,
    }
}

/// The same answer in rounder numbers where they answer too.
fn tidy(q: &Question<'_>, mut point: Point) -> Point {
    let replay = q.replay();
    for at in q.leaves() {
        let (found, r) = (point[at], q.space.range(at));
        let digits = (1..8).filter_map(|n| format!("{found:.n$e}").parse::<f64>().ok());
        for rounder in [0.0, 1.0, -1.0].into_iter().chain(digits) {
            point[at] = rounder;
            if r.contains(rounder) && replay.holds(&point) {
                break;
            }
            point[at] = found;
        }
    }
    point
}

fn first_answer(q: &Question<'_>, solver: Option<Solver<'_>>) -> Answer {
    if let Some(point) = sample::search(q) {
        return Answer::Point(point);
    }
    if boxes::refute(q) {
        return Answer::None {
            by: "interval bounds".to_owned(),
            exact_only: false,
        };
    }
    match solver {
        Some(solver) => ask_solver(q, solver),
        None => Answer::Open("the bounds do not settle it, and no solver was used".to_owned()),
    }
}

#[cfg(target_arch = "wasm32")]
fn ask_solver(_: &Question<'_>, solver: Solver<'_>) -> Answer {
    match *solver {}
}

#[cfg(not(target_arch = "wasm32"))]
fn ask_solver(q: &Question<'_>, solver: Solver<'_>) -> Answer {
    use crate::reply::Reply;
    use crate::smt::{Arithmetic, script};
    let none = |exact_only| Answer::None {
        by: solver.name().to_owned(),
        exact_only,
    };
    let Some(running) = script(q, Arithmetic::Running) else {
        return none(false);
    };
    let why = match solver.solve(&running) {
        Reply::Unsat => return none(false),
        Reply::Sat(values) => match replayed(q, &running.asked, &values) {
            Some(point) => return Answer::Point(point),
            None => "only rounding could break it, and no values that do were found".to_owned(),
        },
        Reply::Unknown(why) => why,
    };
    let Some(exact) = script(q, Arithmetic::Exact) else {
        return none(true);
    };
    match solver.solve(&exact) {
        Reply::Unsat => none(true),
        Reply::Sat(values) => match replayed(q, &exact.asked, &values) {
            Some(point) => Answer::Point(point),
            None => Answer::Open(why),
        },
        Reply::Unknown(_) => Answer::Open(why),
    }
}

/// The solver's point, or one beside it, that breaks the promise when it is
/// really computed.
#[cfg(not(target_arch = "wasm32"))]
fn replayed(q: &Question<'_>, asked: &[usize], values: &[Option<f64>]) -> Option<Point> {
    let mut point: Point = (0..q.space.len())
        .map(|at| {
            let r = q.space.range(at);
            0.0f64.clamp(r.lo, r.hi)
        })
        .collect();
    for (&at, value) in asked.iter().zip(values) {
        let r = q.space.range(at);
        if let Some(v) = value {
            point[at] = v.clamp(r.lo, r.hi);
        }
    }
    let replay = q.replay();
    if replay.holds(&point) {
        return Some(point);
    }
    let mut draw = Draw::new(3);
    (0..400).find_map(|i| {
        let reach = 10f64.powi(-15 + i / 40);
        let mut near = point.clone();
        for &at in asked {
            let r = q.space.range(at);
            if !q.space.booleans[at] {
                let shift = (2.0 * draw.unit() - 1.0) * reach;
                near[at] = (near[at] + shift * near[at].abs().max(1.0)).clamp(r.lo, r.hi);
            }
        }
        replay.holds(&near).then_some(near)
    })
}
