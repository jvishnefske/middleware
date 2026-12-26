//! Parameter sweeps and Monte-Carlo batch runs (PDR finding 2b).
//!
//! A sweep is a batch of scenario runs over an override table: a **grid**
//! sweep runs one cell per entry of the cartesian product of its axes
//! ([`expand_grid`]), a **Monte-Carlo** sweep runs `runs` cells whose axis
//! values are drawn from `[min, max)` ranges by a seeded [`Lcg`] — so the
//! whole batch is reproducible from the recorded seed, never from the wall
//! clock. Each cell is an ordinary [`run_scenario`](robot::run_scenario)
//! run whose overrides are the base scenario's overrides plus the cell's
//! axis overrides (appended last, so the cell wins; AL-SIM-06 transient
//! override semantics apply per run).
//!
//! # Layering
//!
//! This module deliberately takes **plain-data** inputs (an
//! [`SweepConfig`] of param paths, values and ranges plus a base
//! [`Scenario`]) rather than `aluda-model` types: `aluda-sim` has no
//! `aluda-model` dependency as a lib, and the simulation kernel should not
//! grow one just to read a config shape. Callers (CLI, app) adapt
//! `aluda_model::Sweep` into a [`SweepConfig`].

use crate::robot;
use crate::{RunReport, Scenario};

/// One grid axis: a dotted param path with the explicit values to visit.
#[derive(Debug, Clone, PartialEq)]
pub struct GridAxis {
    /// Dotted parameter path this axis overrides, e.g. `"controller.kv"`.
    pub param: String,
    /// Values to visit, in declaration order.
    pub values: Vec<f64>,
}

/// One Monte-Carlo axis: a dotted param path with its draw range.
#[derive(Debug, Clone, PartialEq)]
pub struct McAxis {
    /// Dotted parameter path this axis overrides, e.g. `"controller.kv"`.
    pub param: String,
    /// Inclusive lower bound of the half-open draw range `[min, max)`.
    pub min: f64,
    /// Exclusive upper bound of the half-open draw range `[min, max)`.
    pub max: f64,
}

/// How a sweep enumerates its cells (the plain-data mirror of
/// `aluda_model::SweepMode` plus its mode-bound axes).
#[derive(Debug, Clone, PartialEq)]
pub enum SweepConfig {
    /// Cartesian product over the axes' explicit values; one run per cell.
    /// Cell order is pinned by [`expand_grid`].
    Grid(Vec<GridAxis>),
    /// `runs` cells; cell `i` draws every axis (in declaration order) from
    /// its `[min, max)` range using one continuous [`Lcg`] stream seeded
    /// with `seed` — draw `i * axes.len() + j` belongs to run `i`, axis `j`.
    MonteCarlo {
        axes: Vec<McAxis>,
        runs: usize,
        seed: u32,
    },
}

/// One completed sweep cell.
#[derive(Debug, Clone, PartialEq)]
pub struct SweepCell {
    /// Cell index within the sweep (grid: expansion order per
    /// [`expand_grid`]; Monte-Carlo: draw order), also the `#<index>`
    /// suffix of the cell's scenario name.
    pub index: usize,
    /// The full override list the cell ran with: the base scenario's
    /// overrides first, then this cell's axis overrides appended **last**
    /// so they win.
    pub overrides: Vec<(String, f64)>,
    /// The metric report of the cell's run.
    pub report: RunReport,
}

/// Cartesian product of the grid axes' values, as per-cell override lists.
///
/// Ordering (pinned by test): the **first axis is slowest**, the last axis
/// fastest — i.e. nested loops with the first axis outermost, so for axes
/// `kv = [a, b]`, `kw = [x, y]` the cells are `(a,x), (a,y), (b,x), (b,y)`.
/// Within each cell the overrides appear in axis declaration order. Zero
/// axes yield one empty cell; an axis with no values yields zero cells
/// (the model parser rejects both upstream).
#[must_use]
pub fn expand_grid(axes: &[GridAxis]) -> Vec<Vec<(String, f64)>> {
    let mut cells: Vec<Vec<(String, f64)>> = vec![Vec::new()];
    for axis in axes {
        let mut next = Vec::with_capacity(cells.len() * axis.values.len());
        for cell in &cells {
            for &v in &axis.values {
                let mut c = cell.clone();
                c.push((axis.param.clone(), v));
                next.push(c);
            }
        }
        cells = next;
    }
    cells
}

/// Numerical Recipes 32-bit linear congruential generator:
/// `x' = (1664525 * x + 1013904223) mod 2^32`.
///
/// This is the exact HIL-08 precedent generator from the middleware SIL
/// tooling (`web/src/mwctl/sil.ts`), reused here so Monte-Carlo sweeps are
/// reproducible with the same recorded-seed discipline. The output of each
/// step is the **new state** `x'`; a seed is the raw initial state (the
/// first output of seed `s` is therefore `step(s)`, not `s` itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lcg {
    state: u32,
}

impl Lcg {
    /// LCG with the given initial state (the recorded sweep seed).
    #[must_use]
    pub fn new(seed: u32) -> Self {
        Self { state: seed }
    }

    /// Advance one step and return the new state.
    pub fn next_u32(&mut self) -> u32 {
        self.state = self
            .state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        self.state
    }

    /// Draw a value in the half-open range `[min, max)`, exactly as
    /// `min + (max - min) * (x / 4294967296.0)` with `x` the next raw
    /// output ([`Self::next_u32`]). The divisor is 2^32, so the unit
    /// interval sample is in `[0, 1)` and the result never reaches `max`.
    pub fn next_in(&mut self, min: f64, max: f64) -> f64 {
        min + (max - min) * (f64::from(self.next_u32()) / 4_294_967_296.0)
    }
}

/// The per-cell **axis** override lists of a sweep, in cell order (grid:
/// [`expand_grid`] order; Monte-Carlo: draw order over one continuous
/// [`Lcg`] stream — see [`SweepConfig::MonteCarlo`]).
///
/// These are the cells' own axis overrides only; [`cell_scenarios`]
/// prepends the base scenario's overrides. Exposed so surfaces (the app's
/// results grid, the CLI's cell table) can label each cell with its axis
/// values without re-deriving the draw order themselves.
#[must_use]
pub fn cell_overrides(config: &SweepConfig) -> Vec<Vec<(String, f64)>> {
    match config {
        SweepConfig::Grid(axes) => expand_grid(axes),
        SweepConfig::MonteCarlo { axes, runs, seed } => {
            let mut lcg = Lcg::new(*seed);
            (0..*runs)
                .map(|_| {
                    axes.iter()
                        .map(|a| (a.param.clone(), lcg.next_in(a.min, a.max)))
                        .collect()
                })
                .collect()
        }
    }
}

/// The concrete scenario of every cell of a sweep, in cell order.
///
/// Cell `i` is named `"<name>#<i>"`, inherits `t_end_s` and `goal` from
/// `base`, and its overrides are `base.overrides` plus the cell's axis
/// overrides ([`cell_overrides`]) appended **last** so the cell wins.
/// This is the single place cell scenarios are materialized: the batch
/// runner ([`run_sweep`]), the CLI's determinism re-runs and the app's
/// background runner all consume it, so a cell index always names the
/// same run everywhere.
#[must_use]
pub fn cell_scenarios(name: &str, base: &Scenario, config: &SweepConfig) -> Vec<Scenario> {
    cell_overrides(config)
        .into_iter()
        .enumerate()
        .map(|(index, extra)| {
            let mut overrides = base.overrides.clone();
            overrides.extend(extra);
            Scenario {
                name: format!("{name}#{index}"),
                t_end_s: base.t_end_s,
                goal: base.goal,
                overrides,
            }
        })
        .collect()
}

/// Run every cell of a sweep over the base scenario and collect the cells.
///
/// Each cell runs [`robot::run_scenario`] on its [`cell_scenarios`]
/// scenario. Cell order: [`expand_grid`] order for grids, draw order for
/// Monte-Carlo (see [`SweepConfig::MonteCarlo`]).
#[must_use]
pub fn run_sweep(name: &str, base: &Scenario, config: &SweepConfig) -> Vec<SweepCell> {
    cell_scenarios(name, base, config)
        .into_iter()
        .enumerate()
        .map(|(index, s)| {
            let (report, _rec) = robot::run_scenario(&s);
            SweepCell {
                index,
                overrides: s.overrides,
                report,
            }
        })
        .collect()
}

/// Min / mean / max of one metric over a sweep's cells. The mean is a
/// fixed left-to-right sum over cell order, so it is bit-deterministic.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetricStats {
    pub min: f64,
    pub mean: f64,
    pub max: f64,
}

impl MetricStats {
    fn over(cells: &[SweepCell], metric: impl Fn(&RunReport) -> f64) -> Self {
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        let mut sum = 0.0_f64;
        for c in cells {
            let v = metric(&c.report);
            min = min.min(v);
            max = max.max(v);
            sum += v;
        }
        #[allow(clippy::cast_precision_loss)]
        let mean = sum / cells.len() as f64;
        Self { min, mean, max }
    }
}

/// Aggregate statistics over a sweep's cells (the batch-results footer).
#[derive(Debug, Clone, PartialEq)]
pub struct SweepSummary {
    pub final_error_m: MetricStats,
    pub path_length_m: MetricStats,
    pub wheel_limit_time_s: MetricStats,
    pub final_heading_rad: MetricStats,
    pub min_distance_m: MetricStats,
    /// [`SweepCell::index`] of the worst cell by `final_error_m` (the
    /// largest value; ties go to the earliest cell).
    pub worst_cell: usize,
    /// Cells that converged per [`RunReport::converged`].
    pub n_converged: usize,
    /// Cells that did not.
    pub n_not_converged: usize,
}

/// Summarize a sweep's cells; `None` for an empty batch.
#[must_use]
pub fn summarize(cells: &[SweepCell]) -> Option<SweepSummary> {
    let first = cells.first()?;
    let mut worst = first;
    for c in &cells[1..] {
        if c.report.final_error_m > worst.report.final_error_m {
            worst = c;
        }
    }
    let n_converged = cells.iter().filter(|c| c.report.converged()).count();
    Some(SweepSummary {
        final_error_m: MetricStats::over(cells, |r| r.final_error_m),
        path_length_m: MetricStats::over(cells, |r| r.path_length_m),
        wheel_limit_time_s: MetricStats::over(cells, |r| r.wheel_limit_time_s),
        final_heading_rad: MetricStats::over(cells, |r| r.final_heading_rad),
        min_distance_m: MetricStats::over(cells, |r| r.min_distance_m),
        worst_cell: worst.index,
        n_converged,
        n_not_converged: cells.len() - n_converged,
    })
}
