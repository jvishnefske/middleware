//! Validation of the open model: every scenario run, every payload
//! compared with its simulation, every promise proved or broken.
//!
//! A [`Check`] belongs to one revision of the model. Any edit makes it
//! old, and an old check says nothing about the model as it is
//! ([`Standing::Outdated`]), so it cannot open the way to a deploy.

use aluda_verify::{Finding, Verdict};

use crate::state::{AppState, ModelRun};

/// What a check found out so far.
#[derive(Debug, Clone, Default)]
pub struct Check {
    /// The revision of the model it is about; 0 when nothing was checked.
    pub revision: u64,
    /// Scenario runs, in the order of the model.
    pub runs: Vec<ModelRun>,
    /// The findings about each component, by position, once they are in.
    pub proofs: Vec<Option<Vec<Finding>>>,
    /// How many scenarios there are to run.
    pub cases: usize,
    /// The solver that was asked.
    pub solver: Option<String>,
}

impl Check {
    /// A check of `cases` scenarios and `units` components, all still to
    /// do.
    #[must_use]
    pub fn of(revision: u64, cases: usize, units: usize) -> Self {
        Self {
            revision,
            runs: Vec::new(),
            proofs: vec![None; units],
            cases,
            solver: None,
        }
    }

    /// Scenarios and components still to be looked at.
    #[must_use]
    pub fn waiting(&self) -> usize {
        let proofs = self.proofs.iter().filter(|p| p.is_none()).count();
        proofs + self.cases.saturating_sub(self.runs.len())
    }

    pub fn findings(&self) -> impl Iterator<Item = &Finding> {
        self.proofs.iter().flatten().flatten()
    }

    /// What stands against deploying, in words.
    #[must_use]
    pub fn against(&self) -> Vec<String> {
        let runs = self.runs.iter().filter(|r| !r.run.passed());
        let mut out: Vec<String> = runs
            .map(|r| format!("scenario `{}` does not meet its checks", r.run.scenario))
            .collect();
        for r in &self.runs {
            for (name, same) in &r.payloads {
                if let Err(why) = same {
                    out.push(format!("the payload of `{name}`: {why}"));
                }
            }
        }
        let broken = self
            .findings()
            .filter(|f| matches!(f.verdict, Verdict::Fails(_)));
        out.extend(broken.map(|f| format!("`{}`: {} can be broken", f.component, f.what)));
        out.sort();
        out.dedup();
        out
    }

    /// How many promises no proof settled.
    #[must_use]
    pub fn open(&self) -> usize {
        let fails = |f: &Finding| matches!(f.verdict, Verdict::Fails(_));
        self.findings()
            .filter(|f| !f.verdict.is_settled() && !fails(f))
            .count()
    }
}

/// How the open model stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// It has errors, or nothing in it says what it does.
    NoBehavior,
    /// It was not checked.
    Unchecked,
    /// It was changed after the last check.
    Outdated,
    /// The check is running, with this many parts to go.
    Checking(usize),
    /// Something does not hold.
    Fails(Vec<String>),
    /// Everything that was checked holds; `open` promises are not
    /// settled.
    Holds { open: usize },
}

impl Standing {
    #[must_use]
    pub fn of(state: &AppState) -> Self {
        let check = &state.check;
        if state.system.is_none() {
            return Self::NoBehavior;
        }
        if check.revision == 0 {
            return Self::Unchecked;
        }
        if check.revision != state.revision {
            return Self::Outdated;
        }
        let against = check.against();
        match check.waiting() {
            _ if !against.is_empty() => Self::Fails(against),
            0 => Self::Holds { open: check.open() },
            n => Self::Checking(n),
        }
    }

    /// Whether a component of the model may go to a node.
    #[must_use]
    pub const fn may_deploy(&self) -> bool {
        matches!(self, Self::Holds { .. })
    }
}
