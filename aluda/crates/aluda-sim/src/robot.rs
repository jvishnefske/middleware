//! Differential-drive robot reference model (acceptance spine, TC-1..TC-4).
//!
//! Implements the normative reference method of
//! `robot-simulation-use-case.md` v0.3 §2.5: RK4 plant at `dt_p = 1 ms`,
//! zero-order-hold controller at `Ts = 10 ms` (controller samples at
//! `t_k = k * Ts` for `k = 0..1499`, each reading the plant state at `t_k`),
//! time span 0..15 s giving 15,001 plant states, all transcendentals via
//! `libm` kernels.
//!
//! Plant (§2.3, continuous, integrated by RK4):
//!
//! ```text
//! v_a     = r * (w_r + w_l) / 2
//! omega_a = r * (w_r - w_l) / track
//! xdot = v_a * cos(theta);  ydot = v_a * sin(theta);  thetadot = omega_a
//! ```
//!
//! Controller (§2.3, discrete go-to-goal; goal is a scenario INPUT, RL-011):
//!
//! ```text
//! dx = xg - x;  dy = yg - y
//! rho   = sqrt(dx*dx + dy*dy)
//! beta  = atan2(dy, dx);  delta = beta - theta
//! alpha = atan2(sin(delta), cos(delta))            // normative (RL-015)
//! v     = min(max(kv * rho, 0), vmax)
//! omega = kw * tanh(rho / rho_gate) * alpha
//! ```
//!
//! Wheel commands (§2.3, after the controller):
//!
//! ```text
//! w_r_raw = (v + omega * track/2) / r
//! w_l_raw = (v - omega * track/2) / r
//! w_r = clamp(w_r_raw, -wmax, wmax);  w_l = clamp(w_l_raw, -wmax, wmax)
//! ```
//!
//! Each wheel clamps **independently** (no ratio-preserving rescale); the
//! plant uses the clamped values.
//!
//! # Metrics (§4.1, normative)
//!
//! Computed from the full-rate traces (15,001 plant states, 1,500
//! controller samples):
//!
//! * `final_error_m` — distance to the goal at `t = 15 s`.
//! * `time_to_within_2cm_s` — none if the distance at `t = 15 s` is
//!   `>= 0.02 m`; else, with `j` the LAST plant state with `d_j >= 0.02`,
//!   `t_j + (d_j - 0.02) / (d_j - d_{j+1}) * dt_p`; `0` if no state has
//!   `d >= 0.02`.
//! * `path_length_m` — polyline sum over consecutive plant states.
//! * `n_lim` — number of controller samples with `|w_r_raw| >= wmax` or
//!   `|w_l_raw| >= wmax` (pre-clamp); `wheel_limit_time_s = n_lim * Ts`.
//! * `final_heading_rad` — `theta` at `t = 15 s`, not wrapped.
//! * `min_distance_m` — smallest distance to the goal over all plant states.

use crate::{DiscreteBlock, Dynamics, Params, Recorder, Rk4, RunReport, Scenario};
use aluda_robot_core::{CtrlParams, controller_step};
use core::f64::consts::PI;

/// Wheel radius `r` in metres (default; param path `plant.r`).
pub const WHEEL_RADIUS_M: f64 = 0.05;
/// Track width `track` in metres (default; param path `plant.track`).
pub const TRACK_M: f64 = 0.30;
/// Plant integration step `dt_p` (seconds). Exactly `1e-3`.
pub const PLANT_DT_S: f64 = 1e-3;
/// Controller period in plant steps (zero-order hold every 10 ms).
pub const CONTROL_PERIOD_STEPS: usize = 10;
/// Convergence threshold for `time_to_within_2cm_s` (metres).
pub const WITHIN_THRESHOLD_M: f64 = 0.02;
/// Default goal position `(xg, yg)` when a scenario provides none (§2.4).
pub const DEFAULT_GOAL: (f64, f64) = (2.0, 1.5);

/// Differential-drive kinematic plant. States `[x, y, theta]`, inputs
/// `[w_r, w_l]` (already-clamped wheel angular speeds, rad/s).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiffDrivePlant {
    /// Wheel radius in metres (`plant.r`).
    pub r: f64,
    /// Track width in metres (`plant.track`).
    pub track: f64,
}

impl Default for DiffDrivePlant {
    fn default() -> Self {
        Self {
            r: WHEEL_RADIUS_M,
            track: TRACK_M,
        }
    }
}

impl DiffDrivePlant {
    /// The plant with a run's parameters.
    #[must_use]
    pub fn new(p: &Params) -> Self {
        let d = Self::default();
        Self {
            r: p.get("plant.r").unwrap_or(d.r),
            track: p.get("plant.track").unwrap_or(d.track),
        }
    }
}

/// Where the robot starts: `[x, y, theta]` from `plant.x0`, `plant.y0` and
/// `plant.theta0`, by default at the origin heading along +y (§2.4).
#[must_use]
pub fn start_pose(p: &Params) -> [f64; 3] {
    [
        p.get("plant.x0").unwrap_or(0.0),
        p.get("plant.y0").unwrap_or(0.0),
        p.get("plant.theta0").unwrap_or(PI / 2.0),
    ]
}

impl Dynamics for DiffDrivePlant {
    fn n_states(&self) -> usize {
        3
    }

    fn deriv(&self, _t: f64, x: &[f64], u: &[f64], dx: &mut [f64]) {
        let theta = x[2];
        let (w_r, w_l) = (u[0], u[1]);
        let v_a = self.r * (w_r + w_l) / 2.0;
        let omega_a = self.r * (w_r - w_l) / self.track;
        dx[0] = v_a * libm::cos(theta);
        dx[1] = v_a * libm::sin(theta);
        dx[2] = omega_a;
    }
}

/// Discrete go-to-goal controller plus wheel commands (module docs, §2.3).
///
/// Inputs: `[x, y, theta, xg, yg]` — the pose plus the goal, which is a
/// scenario input, not a parameter (RL-011). Outputs:
/// `[v, omega, w_r, w_l, saturated]` where `v`/`omega` are the commanded
/// values after their own limits, `w_r`/`w_l` are the independently clamped
/// wheel commands, and `saturated` is `1.0` when either pre-clamp wheel
/// command had `|w_raw| >= wmax`, else `0.0`.
///
/// Parameter paths (with their defaults, used when a path is absent):
/// `plant.r` (0.05), `plant.track` (0.30), `controller.kv` (0.8),
/// `controller.kw` (3.0), `controller.vmax` (0.5), `controller.wmax`
/// (12.0), `controller.rho_gate` (0.05).
#[derive(Debug, Default, Clone, Copy)]
pub struct GoToGoalController;

impl DiscreteBlock for GoToGoalController {
    fn step(&mut self, _t: f64, inputs: &[f64], outputs: &mut [f64], p: &Params) {
        // Thin adapter over the shared `no_std` controller core: resolve the
        // parameter paths (same defaults as before), then evaluate the
        // normative §2.3 arithmetic in `aluda-robot-core` verbatim.
        let cp = CtrlParams {
            r: p.get("plant.r").unwrap_or(WHEEL_RADIUS_M),
            track: p.get("plant.track").unwrap_or(TRACK_M),
            kv: p.get("controller.kv").unwrap_or(0.8),
            kw: p.get("controller.kw").unwrap_or(3.0),
            vmax: p.get("controller.vmax").unwrap_or(0.5),
            wmax: p.get("controller.wmax").unwrap_or(12.0),
            rho_gate: p.get("controller.rho_gate").unwrap_or(0.05),
        };

        let pose = [inputs[0], inputs[1], inputs[2]];
        let goal = [inputs[3], inputs[4]];
        let out = controller_step(pose, goal, &cp);

        outputs[0] = out.v;
        outputs[1] = out.omega;
        outputs[2] = out.w_r;
        outputs[3] = out.w_l;
        outputs[4] = if out.saturated { 1.0 } else { 0.0 };
    }
}

/// Base (default) parameter set for the reference robot (§2.4).
pub fn default_params() -> Params {
    let mut p = Params::default();
    p.set("plant.r", 0.05);
    p.set("plant.track", 0.30);
    p.set("controller.kv", 0.8);
    p.set("controller.kw", 3.0);
    p.set("controller.vmax", 0.5);
    p.set("controller.wmax", 12.0);
    p.set("controller.rho_gate", 0.05);
    p
}

/// The four acceptance scenarios TC-1..TC-4 (§4.2, all `t_end = 15 s`).
///
/// The goal is a scenario **input** (RL-011); `wmax` / `kw` are per-run
/// parameter overrides.
pub fn reference_scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "tc1_nominal".to_string(),
            t_end_s: 15.0,
            goal: None,
            overrides: vec![],
        },
        Scenario {
            name: "tc2_goal_behind".to_string(),
            t_end_s: 15.0,
            goal: Some((-1.5, -1.0)),
            overrides: vec![],
        },
        Scenario {
            name: "tc3_weak_motors".to_string(),
            t_end_s: 15.0,
            goal: None,
            overrides: vec![("controller.wmax".to_string(), 4.0)],
        },
        Scenario {
            name: "tc4_low_turn_gain".to_string(),
            t_end_s: 15.0,
            goal: None,
            overrides: vec![("controller.kw".to_string(), 1.0)],
        },
    ]
}

/// Run one scenario with the reference [`GoToGoalController`] and return
/// its metric report plus the full-rate traces.
///
/// Thin wrapper over [`run_scenario_with`]; see there for the engine.
pub fn run_scenario(s: &Scenario) -> (RunReport, Recorder) {
    run_scenario_with(s, &mut GoToGoalController)
}

/// Run one scenario with a caller-supplied controller block and return its
/// metric report plus the full-rate traces.
///
/// This is the scenario engine shared by the pure simulation
/// ([`run_scenario`], which passes [`GoToGoalController`]) and the SIL
/// harness (`aluda-sil`, which passes a block that drives the real
/// `payload.wasm`): one loop, so the two paths stay identical by
/// construction. `controller` must follow the [`GoToGoalController`]
/// output contract: `[v, omega, w_r, w_l, saturated]`.
///
/// Engine: the plant integrates with [`Rk4`] at `dt_p = 1 ms`; the
/// controller runs zero-order-hold every 10 ms at `t_k = k * Ts` for
/// `k = 0..1499`, reading the plant state at `t_k` (at `k = 0`, the initial
/// state). The loop uses an integer step counter (`t = i as f64 * dt`).
/// Scenario overrides are applied to a clone of the base parameters; the
/// base set is never mutated. The goal input defaults to [`DEFAULT_GOAL`].
///
/// Recorded signals (full plant rate, in this exact order): `x`, `y`,
/// `theta`, `v`, `omega`, `w_r`, `w_l`. `v`/`omega` are the controller's
/// commanded values after their own limits, held; `w_r`/`w_l` are the
/// post-clamp wheel commands, held.
pub fn run_scenario_with(
    s: &Scenario,
    controller: &mut dyn DiscreteBlock,
) -> (RunReport, Recorder) {
    let base = default_params();
    let mut p = base.clone();
    for (path, value) in &s.overrides {
        p.set(path, *value);
    }

    let (xg, yg) = s.goal.unwrap_or(DEFAULT_GOAL);

    let plant = DiffDrivePlant::new(&p);
    let rk4 = Rk4;
    let dt = PLANT_DT_S;
    let n_steps = libm::floor(s.t_end_s / dt + 0.5) as usize;

    let mut x = start_pose(&p);
    // Held controller outputs: [v, omega, w_r, w_l, saturated].
    let mut held = [0.0_f64; 5];
    let mut rec = Recorder::new();
    let mut n_lim: u32 = 0;
    // Distance to the goal at every plant state (for t2cm / min-distance).
    let mut dist = Vec::with_capacity(n_steps + 1);

    let record =
        |rec: &mut Recorder, dist: &mut Vec<f64>, t: f64, x: &[f64; 3], held: &[f64; 5]| {
            rec.push("x", t, x[0]);
            rec.push("y", t, x[1]);
            rec.push("theta", t, x[2]);
            rec.push("v", t, held[0]);
            rec.push("omega", t, held[1]);
            rec.push("w_r", t, held[2]);
            rec.push("w_l", t, held[3]);
            let dx = xg - x[0];
            let dy = yg - x[1];
            dist.push(libm::sqrt(dx * dx + dy * dy));
        };

    for i in 0..n_steps {
        let t = i as f64 * dt;
        if i % CONTROL_PERIOD_STEPS == 0 {
            let inputs = [x[0], x[1], x[2], xg, yg];
            controller.step(t, &inputs, &mut held, &p);
            if held[4] > 0.5 {
                n_lim += 1;
            }
        }
        record(&mut rec, &mut dist, t, &x, &held);
        rk4.step(&plant, t, dt, &mut x, &held[2..4]);
    }
    let t_end = n_steps as f64 * dt;
    record(&mut rec, &mut dist, t_end, &x, &held);

    let final_error_m = *dist.last().unwrap_or(&0.0);
    let final_heading_rad = x[2];
    let path_length_m = path_length(rec.trace("x").unwrap_or(&[]), rec.trace("y").unwrap_or(&[]));
    let time_to_within_2cm_s = time_to_within(&dist, WITHIN_THRESHOLD_M, dt);
    let min_distance_m = dist.iter().copied().fold(f64::INFINITY, f64::min);
    let wheel_limit_time_s = f64::from(n_lim) * (PLANT_DT_S * CONTROL_PERIOD_STEPS as f64);

    let digest = rec.digest();
    let report = RunReport {
        scenario: s.name.clone(),
        final_error_m,
        time_to_within_2cm_s,
        path_length_m,
        n_lim,
        wheel_limit_time_s,
        final_heading_rad,
        min_distance_m,
        digest,
    };
    (report, rec)
}

/// Polyline path length over consecutive plant-rate samples.
///
/// Public so the HIL harness (`aluda-hil`) computes its pose-based
/// metrics with the exact arithmetic of the reference simulation.
#[must_use]
pub fn path_length(xs: &[(f64, f64)], ys: &[(f64, f64)]) -> f64 {
    let mut total = 0.0_f64;
    for (pair_x, pair_y) in xs.windows(2).zip(ys.windows(2)) {
        let dx = pair_x[1].1 - pair_x[0].1;
        let dy = pair_y[1].1 - pair_y[0].1;
        total += libm::sqrt(dx * dx + dy * dy);
    }
    total
}

/// `t2cm` exactly per §4.1: none if the final distance is `>= thresh`;
/// `0` if no state has `d >= thresh`; else, with `j` the LAST state with
/// `d_j >= thresh`, `t_j + (d_j - thresh) / (d_j - d_{j+1}) * dt_p`.
///
/// Public so the HIL harness (`aluda-hil`) computes its pose-based
/// metrics with the exact arithmetic of the reference simulation.
#[must_use]
pub fn time_to_within(dist: &[f64], thresh: f64, dt_p: f64) -> Option<f64> {
    let &last = dist.last()?;
    if last >= thresh {
        return None;
    }
    let Some(j) = dist.iter().rposition(|&d| d >= thresh) else {
        // No state ever reached the threshold: t2cm = 0 (§4.1).
        return Some(0.0);
    };
    // `j` cannot be the final state (that returned None above), so j+1 exists.
    let d_j = dist[j];
    let d_next = dist[j + 1];
    Some(j as f64 * dt_p + (d_j - thresh) / (d_j - d_next) * dt_p)
}
