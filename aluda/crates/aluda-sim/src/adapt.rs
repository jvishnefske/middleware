//! Reads a parsed model into what the simulators take.
//!
//! The reference robot's behaviour is the kernel in [`crate::robot`], not
//! its model file, so a run has to be told the file's numbers:
//! [`scenario`] puts every parameter of the model in front of the
//! scenario's own overrides. Editing a gain in the file changes the run,
//! exactly as it changes the payload built from the file.

use aluda_model::{AxisSpec, Model, Sweep, SweepMode};

use crate::robot::default_params;
use crate::sweep::{GridAxis, McAxis, SweepConfig};
use crate::{Params, Scenario};

/// Whether the built-in robot kernel is this model's behaviour: it has no
/// equations of its own and declares every parameter the kernel reads.
#[must_use]
pub fn is_robot(model: &Model) -> bool {
    !model.has_equations()
        && default_params().0.keys().all(|path| {
            path.split_once('.').is_some_and(|(c, p)| {
                model
                    .components
                    .iter()
                    .any(|k| k.name == c && k.params.iter().any(|q| q.name == p))
            })
        })
}

/// A scenario of `model` with the model's own parameter values.
#[must_use]
pub fn scenario(model: &Model, s: &aluda_model::Scenario) -> Scenario {
    let mut params = Params::default();
    for c in &model.components {
        for p in &c.params {
            params.set(&format!("{}.{}", c.name, p.name), p.value);
        }
    }
    for o in &s.overrides {
        params.set(&o.path, o.value);
    }
    Scenario {
        name: s.name.clone(),
        t_end_s: s.t_end_s,
        goal: s.goal,
        overrides: params.0.into_iter().collect(),
    }
}

/// A `[[sweeps]]` entry as plain data, with an optional seed in place of
/// the model's.
///
/// # Errors
///
/// A seed for a grid sweep, whose cells its axes fix, or an axis of the
/// wrong form for the mode. The parser refuses the second, so it does not
/// happen for a model it accepted.
pub fn sweep(sweep: &Sweep, seed: Option<u32>) -> Result<SweepConfig, String> {
    match sweep.mode {
        SweepMode::Grid => {
            if seed.is_some() {
                return Err(format!(
                    "--seed only applies to monte_carlo sweeps; `{}` is a grid sweep \
                     (its cells are fixed by the axes)",
                    sweep.name
                ));
            }
            let axis = |a: &aluda_model::SweepAxis| match &a.spec {
                AxisSpec::Values(values) => Ok(GridAxis {
                    param: a.param.clone(),
                    values: values.clone(),
                }),
                AxisSpec::Range { .. } => Err(format!(
                    "grid sweep `{}` has a range axis `{}`",
                    sweep.name, a.param
                )),
            };
            let axes: Result<Vec<_>, _> = sweep.axes.iter().map(axis).collect();
            Ok(SweepConfig::Grid(axes?))
        }
        SweepMode::MonteCarlo => {
            let axis = |a: &aluda_model::SweepAxis| match a.spec {
                AxisSpec::Range { min, max } => Ok(McAxis {
                    param: a.param.clone(),
                    min,
                    max,
                }),
                AxisSpec::Values(_) => Err(format!(
                    "monte_carlo sweep `{}` has a values axis `{}`",
                    sweep.name, a.param
                )),
            };
            let axes: Result<Vec<_>, _> = sweep.axes.iter().map(axis).collect();
            let (Some(runs), Some(own)) = (sweep.runs, sweep.seed) else {
                return Err(format!(
                    "monte_carlo sweep `{}` is missing runs/seed",
                    sweep.name
                ));
            };
            Ok(SweepConfig::MonteCarlo {
                axes: axes?,
                runs: runs as usize,
                seed: seed.unwrap_or(own),
            })
        }
    }
}
