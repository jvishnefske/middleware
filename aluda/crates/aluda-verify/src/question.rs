//! One question put to every method: is there a point of a box where all
//! of some conditions hold? A promise is proved by asking for a point that
//! breaks it and finding that there is none.

use aluda_math::dag::{Dag, Id, Node};
use aluda_math::interval::Region;
use aluda_math::lower::{open_program, run};
use wire_core::real::{Helpers, Program};

/// A value for every input, state and parameter, in that order.
pub type Point = Vec<f64>;

/// The box of a question, with which leaves are conditions (1 or 0).
#[derive(Debug, Clone, PartialEq)]
pub struct Space {
    pub region: Region,
    /// In the order of a [`Point`].
    pub booleans: Vec<bool>,
}

impl Space {
    /// How many values a point has.
    #[must_use]
    pub fn len(&self) -> usize {
        self.region.inputs.len() + self.region.states.len() + self.region.params.len()
    }

    /// Whether there is nothing to choose.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The position in a point of a leaf node.
    #[must_use]
    pub fn position(&self, node: Node) -> Option<usize> {
        let (inputs, states) = (self.region.inputs.len(), self.region.states.len());
        match node {
            Node::Input(k) => Some(k as usize),
            Node::State(k) => Some(inputs + k as usize),
            Node::Param(k) => Some(inputs + states + k as usize),
            _ => None,
        }
    }

    /// The range at a position of a point.
    #[must_use]
    pub fn range(&self, at: usize) -> aluda_math::interval::Range {
        let r = &self.region;
        r.inputs
            .iter()
            .chain(&r.states)
            .chain(&r.params)
            .nth(at)
            .copied()
            .unwrap_or(aluda_math::interval::Range::point(0.0))
    }
}

/// The question.
#[derive(Debug, Clone, Copy)]
pub struct Question<'a> {
    pub dag: &'a Dag,
    pub space: &'a Space,
    /// Conditions that must all hold at the point.
    pub facts: &'a [Id],
}

impl Question<'_> {
    /// The nodes the facts are computed from.
    #[must_use]
    pub fn cone(&self) -> Vec<bool> {
        self.dag.cone(self.facts)
    }

    /// The positions of the leaves the facts depend on.
    #[must_use]
    pub fn leaves(&self) -> Vec<usize> {
        let mut at: Vec<usize> = self
            .dag
            .nodes()
            .iter()
            .zip(self.cone())
            .filter(|(_, needed)| *needed)
            .filter_map(|(n, _)| self.space.position(*n))
            .collect();
        at.sort_unstable();
        at
    }

    /// Whether the facts depend on a state.
    #[must_use]
    pub fn reads_state(&self) -> bool {
        self.dag
            .nodes()
            .iter()
            .zip(self.cone())
            .any(|(n, needed)| needed && matches!(n, Node::State(_)))
    }

    /// The facts as the arithmetic that runs.
    #[must_use]
    pub fn replay(&self) -> Replay {
        let r = &self.space.region;
        Replay {
            program: open_program(self.dag, r.inputs.len(), r.states.len(), self.facts),
            helpers: Helpers::new(),
        }
    }
}

/// Decides the facts at a point with the arithmetic that runs.
pub struct Replay {
    program: Program,
    helpers: Helpers,
}

impl Replay {
    /// Whether every fact holds at the point.
    #[must_use]
    pub fn holds(&self, point: &[f64]) -> bool {
        run(&self.program, point, &self.helpers)
            .iter()
            .all(|&v| v != 0.0)
    }
}
