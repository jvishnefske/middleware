//! Fixed-step, bit-deterministic hybrid simulation kernel.
//!
//! Determinism rules enforced throughout this crate:
//!
//! * `f64` only; every transcendental/math function goes through [`libm`]
//!   (never `f64::sin` and friends), so native and `wasm32-unknown-unknown`
//!   builds are bit-identical.
//! * Fixed accumulation order in the integrator and in all metric sums.
//! * No `HashMap` iteration anywhere in the step path — trace storage uses
//!   [`indexmap::IndexMap`], which iterates in insertion order.
//! * Simulation time is derived from an integer step counter
//!   (`t = i as f64 * dt`), never by repeated float addition.
//! * The library contains no filesystem or clock access.

pub mod adapt;
pub mod robot;
pub mod sm;
pub mod stats;
pub mod sweep;
pub mod system;

use indexmap::IndexMap;

/// Continuous-time dynamics `dx/dt = f(t, x, u)`.
pub trait Dynamics {
    /// Number of continuous states.
    fn n_states(&self) -> usize;
    /// Write the state derivative at time `t` into `dx`.
    fn deriv(&self, t: f64, x: &[f64], u: &[f64], dx: &mut [f64]);
}

/// A discrete-time block stepped at a fixed rate with zero-order-hold outputs.
pub trait DiscreteBlock {
    /// Compute `outputs` from `inputs` at time `t` using parameters `p`.
    fn step(&mut self, t: f64, inputs: &[f64], outputs: &mut [f64], p: &Params);
}

/// Classic fixed-step 4th-order Runge-Kutta integrator.
///
/// The state update uses a fixed accumulation order:
/// `x += (dt/6) * (k1 + 2*k2 + 2*k3 + k4)`, evaluated left to right per
/// component, so results are bit-reproducible across runs and targets.
#[derive(Debug, Default, Clone, Copy)]
pub struct Rk4;

impl Rk4 {
    /// Advance `x` by one step of size `dt` under `dynamics` with held input `u`.
    pub fn step(&self, dynamics: &dyn Dynamics, t: f64, dt: f64, x: &mut [f64], u: &[f64]) {
        let n = x.len();
        let mut k1 = vec![0.0_f64; n];
        let mut k2 = vec![0.0_f64; n];
        let mut k3 = vec![0.0_f64; n];
        let mut k4 = vec![0.0_f64; n];
        let mut xt = vec![0.0_f64; n];

        dynamics.deriv(t, x, u, &mut k1);
        for ((xt_j, &x_j), &k_j) in xt.iter_mut().zip(x.iter()).zip(k1.iter()) {
            *xt_j = x_j + 0.5 * dt * k_j;
        }
        dynamics.deriv(t + 0.5 * dt, &xt, u, &mut k2);
        for ((xt_j, &x_j), &k_j) in xt.iter_mut().zip(x.iter()).zip(k2.iter()) {
            *xt_j = x_j + 0.5 * dt * k_j;
        }
        dynamics.deriv(t + 0.5 * dt, &xt, u, &mut k3);
        for ((xt_j, &x_j), &k_j) in xt.iter_mut().zip(x.iter()).zip(k3.iter()) {
            *xt_j = x_j + dt * k_j;
        }
        dynamics.deriv(t + dt, &xt, u, &mut k4);
        for (x_j, (((&k1_j, &k2_j), &k3_j), &k4_j)) in x
            .iter_mut()
            .zip(k1.iter().zip(k2.iter()).zip(k3.iter()).zip(k4.iter()))
        {
            *x_j += (dt / 6.0) * (k1_j + 2.0 * k2_j + 2.0 * k3_j + k4_j);
        }
    }
}

/// Parameter table mapping dotted parameter paths (e.g. `"controller.kv"`)
/// to values. Backed by an [`IndexMap`] so iteration order is the stable
/// insertion order (never hash order).
#[derive(Debug, Default, Clone)]
pub struct Params(pub IndexMap<String, f64>);

impl Params {
    /// Look up a parameter by its dotted path.
    pub fn get(&self, path: &str) -> Option<f64> {
        self.0.get(path).copied()
    }

    /// Set (insert or overwrite) a parameter value.
    pub fn set(&mut self, path: &str, value: f64) {
        self.0.insert(path.to_string(), value);
    }
}

/// A named simulation run: an end time plus transient parameter overrides.
///
/// Overrides are applied to a clone of the base parameter set for the run
/// only; the base parameters are never mutated.
#[derive(Debug, Clone)]
pub struct Scenario {
    /// Scenario identifier (e.g. `"tc1_nominal"`).
    pub name: String,
    /// Simulation end time in seconds.
    pub t_end_s: f64,
    /// Goal position `(xg, yg)` as a scenario **input** (RL-011);
    /// `None` means the §2.4 default `(2.0, 1.5)`.
    pub goal: Option<(f64, f64)>,
    /// Per-run parameter overrides as `(param_path, value)` pairs.
    pub overrides: Vec<(String, f64)>,
}

/// Full-rate signal recorder. Traces are keyed by their preserved source
/// signal names and stored in insertion order.
#[derive(Debug, Default, Clone)]
pub struct Recorder {
    traces: IndexMap<String, Vec<(f64, f64)>>,
}

impl Recorder {
    /// Create an empty recorder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a `(t, value)` sample to the named trace, creating the trace
    /// (at the current end of the name order) if it does not exist yet.
    pub fn push(&mut self, name: &str, t: f64, value: f64) {
        if let Some(tr) = self.traces.get_mut(name) {
            tr.push((t, value));
        } else {
            self.traces.insert(name.to_string(), vec![(t, value)]);
        }
    }

    /// The recorded samples for `name`, as `(t, value)` pairs.
    pub fn trace(&self, name: &str) -> Option<&[(f64, f64)]> {
        self.traces.get(name).map(Vec::as_slice)
    }

    /// Trace names in stable insertion order.
    pub fn names(&self) -> Vec<&str> {
        self.traces.keys().map(String::as_str).collect()
    }

    /// FNV-1a (64-bit) digest over the raw `f64` bit patterns of all samples
    /// (`t` then `value`, little-endian bytes) of every trace, visiting
    /// traces in stable name (insertion) order. Equal digests mean
    /// bit-identical recorded histories.
    pub fn digest(&self) -> u64 {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut h = FNV_OFFSET;
        let mut eat = |v: f64| {
            for b in v.to_bits().to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(FNV_PRIME);
            }
        };
        for samples in self.traces.values() {
            for &(t, v) in samples {
                eat(t);
                eat(v);
            }
        }
        h
    }
}

/// Summary metrics of one scenario run. See the `robot` module docs for the
/// redline RL-002 reference definitions of each metric.
#[derive(Debug, Clone, PartialEq)]
pub struct RunReport {
    /// Scenario name this report belongs to.
    pub scenario: String,
    /// Distance from the goal at `t_end` (metres).
    pub final_error_m: f64,
    /// Linearly interpolated time of the final crossing below 2 cm (§4.1);
    /// `None` if the distance at `t_end` is still `>= 0.02 m`.
    pub time_to_within_2cm_s: Option<f64>,
    /// Polyline length of the travelled path (metres).
    pub path_length_m: f64,
    /// Number of controller samples where either pre-clamp wheel command
    /// had `|w_raw| >= wmax` (§4.1 N_lim; the normative integer golden).
    pub n_lim: u32,
    /// Wheel-limit time: exactly `n_lim * Ts` (seconds).
    pub wheel_limit_time_s: f64,
    /// Heading at `t_end`, unwrapped as integrated (radians).
    pub final_heading_rad: f64,
    /// Smallest distance to the goal over all plant states (metres).
    pub min_distance_m: f64,
    /// Recorder digest of the full-rate traces (see [`Recorder::digest`]).
    pub digest: u64,
}

impl RunReport {
    /// Shared convergence predicate (PDR 2b): the run converged iff
    /// `time_to_within_2cm_s` is present **and** `final_error_m` is below
    /// the 2 cm threshold ([`robot::WITHIN_THRESHOLD_M`]). This is the one
    /// definition the CLI, the app's verdicts and [`sweep`] summaries all
    /// share.
    #[must_use]
    pub fn converged(&self) -> bool {
        self.time_to_within_2cm_s.is_some() && self.final_error_m < robot::WITHIN_THRESHOLD_M
    }
}
