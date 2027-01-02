//! Shows that a model keeps its promises, or how it breaks them.
//!
//! [`verify`] takes the [`System`] of a model and asks, for every
//! component, whether any input, state or parameter value allowed by the
//! model can break something:
//!
//! * a division by zero, a square root of a negative number, a logarithm of
//!   zero, an angle too large for the sine ([`aluda_math::block::Site`]);
//! * an output range, an `ensures`, an `invariants`;
//! * a result that is not an ordinary number, so that the step is not taken;
//! * an assumption of the component that an output feeds.
//!
//! Three methods answer, from the cheapest. Trying points ([`sample`])
//! finds most mistakes. Bounds over boxes ([`boxes`]) prove most of what is
//! true, about the floating-point arithmetic that runs. An SMT solver
//! ([`smt`], [`solver`]) settles what needs the relations between values. A
//! solver's counterexample is never believed: it is run through the real
//! arithmetic first.
//!
//! # State
//!
//! What a component remembers is bounded in two ways: a box of reachable
//! states found by following steps from the start ([`boxes::reachable`]),
//! and the `invariants`, proved by induction (true at the start, and kept
//! by every step) before anything else may use them. When a promise fails
//! from a state that no run is known to reach, the report says so
//! ([`Verdict::MayFail`]).
//!
//! # What is not proved
//!
//! The proofs are about one step of one component and about what it can
//! remember. They do not cover the continuous components' motion over time,
//! timing, or the accuracy of `sin`, `exp` and the other approximated
//! functions, for which [`aluda_math::interval::KERNEL_ERROR`] is taken
//! from measurement.
#![forbid(unsafe_code)]

pub mod boxes;
mod component;
pub mod question;
pub mod reply;
pub mod sample;
pub mod smt;
#[cfg(not(target_arch = "wasm32"))]
pub mod solver;

use core::ops::Range;

use aluda_ir::system::{System, Wire};
use aluda_math::block::Place;
use aluda_model::{Component, Model};

pub use component::MAX_TRACE;
use component::Subject;

/// Answers formulas; [`solver::Program`] where programs can be started.
#[cfg(not(target_arch = "wasm32"))]
pub type Solver<'a> = &'a dyn solver::Solve;
/// No solver runs inside a web page.
#[cfg(target_arch = "wasm32")]
pub type Solver<'a> = &'a core::convert::Infallible;

/// What was found out about one promise.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// True for every allowed value, rounding included.
    Proved {
        /// The method that settled it.
        by: String,
    },
    /// True in exact arithmetic; rounding or overflow could not be ruled
    /// out.
    ProvedExact { by: String },
    /// Broken, by values a run can reach.
    Fails(Example),
    /// Broken by one step from a state that may or may not be reachable.
    MayFail(Example),
    /// Not proved, and checked while it runs; says by what and why.
    Checked(String),
    /// Not settled.
    Unknown(String),
}

impl Verdict {
    /// Whether nothing is left to look at.
    #[must_use]
    pub const fn is_settled(&self) -> bool {
        matches!(
            self,
            Self::Proved { .. } | Self::ProvedExact { .. } | Self::Checked(_)
        )
    }
}

/// Values that break a promise, as the running arithmetic computes it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Example {
    /// Steps taken from the start before the one that breaks it.
    pub after_steps: usize,
    /// What was chosen, by name: inputs, states and tunable parameters.
    pub values: Vec<(String, f64)>,
}

/// One promise and what was found out about it.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub component: String,
    /// What was asked, in plain words.
    pub what: String,
    /// Where in the model source.
    pub span: Option<Range<usize>>,
    pub verdict: Verdict,
}

/// Everything found out about a model.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// The solver that was used, if one was there.
    pub solver: Option<String>,
}

impl Report {
    /// Findings that are not settled, broken ones first.
    #[must_use]
    pub fn open(&self) -> Vec<&Finding> {
        let broken = |f: &&Finding| matches!(f.verdict, Verdict::Fails(_));
        let all = || self.findings.iter().filter(|f| !f.verdict.is_settled());
        all()
            .filter(broken)
            .chain(all().filter(|f| !broken(f)))
            .collect()
    }

    /// Whether something is broken by values a run can reach.
    #[must_use]
    pub fn fails(&self) -> bool {
        self.findings
            .iter()
            .any(|f| matches!(f.verdict, Verdict::Fails(_)))
    }

    /// Whether every promise is settled and none is broken.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.findings.iter().all(|f| f.verdict.is_settled())
    }
}

/// Checks every promise of a model. `system` must be the one built from
/// `model`; `each` hears of every finding as it is made.
pub fn verify(
    system: &System,
    model: &Model,
    solver: Option<Solver<'_>>,
    mut each: impl FnMut(&Finding),
) -> Report {
    let mut report = Report {
        findings: Vec::new(),
        solver: solver.map(solver_name),
    };
    for unit in 0..system.units.len() {
        let found = verify_unit(system, model, unit, solver);
        found.iter().for_each(&mut each);
        report.findings.extend(found);
    }
    report
}

/// Checks the promises of one component, by its position: what it says
/// about itself, and what those it feeds rely on.
#[must_use]
pub fn verify_unit(
    system: &System,
    model: &Model,
    unit: usize,
    solver: Option<Solver<'_>>,
) -> Vec<Finding> {
    let source = model.components.get(unit);
    let feeds = feeds(system, unit);
    let Some(unit) = system.units.get(unit) else {
        return Vec::new();
    };
    let found = match &unit.block {
        Some(block) => {
            let mut subject = Subject::new(block, solver);
            subject.check(&feeds)
        }
        None => offered(unit, &feeds),
    };
    let finding = |(place, what, verdict)| Finding {
        component: unit.name.clone(),
        what,
        span: source.and_then(|c| locate(c, &place)),
        verdict,
    };
    found.into_iter().map(finding).collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn solver_name(s: Solver<'_>) -> String {
    s.name().to_owned()
}
#[cfg(target_arch = "wasm32")]
fn solver_name(s: Solver<'_>) -> String {
    match *s {}
}

/// An input elsewhere that an output feeds, and what it is allowed to be.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Feed {
    /// The output's position.
    pub port: usize,
    /// `component.input`.
    pub to: String,
    pub range: (f64, f64),
}

fn feeds(system: &System, from: usize) -> Vec<Feed> {
    let mut out = Vec::new();
    for unit in system.units.iter().filter(|u| u.is_sampled()) {
        for (input, wire) in unit.inputs.iter().zip(&unit.wires) {
            if let (Wire::From { unit: u, port }, Some(range)) = (*wire, input.range)
                && u == from
            {
                out.push(Feed {
                    port,
                    to: format!("{}.{}", unit.name, input.name),
                    range,
                });
            }
        }
    }
    out
}

/// Where a finding is, in the component's own texts.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Spot {
    /// Part of a text.
    Text(Place, Range<usize>),
    /// All of a text.
    Whole(Place),
    Nowhere,
}

pub(crate) type Found = (Spot, String, Verdict);

/// A source has no equations: what it offers is what its ports declare.
fn offered(unit: &aluda_ir::system::Unit, feeds: &[Feed]) -> Vec<Found> {
    feeds
        .iter()
        .map(|f| {
            let port = &unit.outputs[f.port];
            let verdict = match port.range {
                Some((lo, hi)) if f.range.0 <= lo && hi <= f.range.1 => Verdict::Proved {
                    by: "the declared ranges".to_owned(),
                },
                _ => Verdict::Checked(format!(
                    "checked as it arrives: `{}` may be given anything",
                    port.name
                )),
            };
            (Spot::Nowhere, component::feed_text(&port.name, f), verdict)
        })
        .collect()
}

fn locate(c: &Component, spot: &Spot) -> Option<Range<usize>> {
    let text = |place: Place| match place {
        Place::Equations => c.equations.as_ref(),
        Place::Requires(i) => c.requires.get(i),
        Place::Ensures(i) => c.ensures.get(i),
        Place::Invariant(i) => c.invariants.get(i),
    };
    match spot {
        Spot::Text(place, span) => text(*place)?.locate(span),
        Spot::Whole(place) => {
            let t = text(*place)?;
            t.locate(&(0..t.text.len()))
        }
        Spot::Nowhere => None,
    }
}
