//! The real-time plant: `aluda-sim`'s differential-drive model integrated
//! on the host, locked to wall-clock time, closing the loop over the
//! serial link (HIL-02, HIL-03).
//!
//! # Loop semantics (and how they relate to SIL)
//!
//! The controller period is `Ts = 10 ms` on a monotonic deadline schedule
//! (`t_k = t0 + k·Ts`; actual wake times are recorded, never used to
//! re-plan the schedule). Each tick:
//!
//! 1. sleep-poll the link until `t_k`, collecting `robot/wheels`
//!    publications as they arrive;
//! 2. apply the LATEST wheels received by `t_k` as the command `u_{k-1}`
//!    for the just-elapsed interval `[t_{k-1}, t_k)` and integrate the
//!    plant over it: 10 × RK4 at 1 ms, recording the full-rate traces
//!    exactly as `run_scenario` does;
//! 3. publish the 24-byte pose `x_k` on `robot/pose`.
//!
//! The payload answers each pose within the tick (measured as HIL-04
//! latency), so the wheels applied to interval `k` are normally the
//! controller's response to `x_k` — the same data flow as the lock-step
//! SIL loop, shifted only by transport latency inside the tick. When no
//! fresh wheels arrived in a window the previous command is held
//! (**zero-order hold**: before the first response that hold is the safe
//! `[0, 0]`, HIL-09), and the tick is counted in
//! [`HilStats::stale_ticks`].
//!
//! # Which §4.1 metrics are computable at HIL
//!
//! The wire carries only `robot/wheels`; `v`/`omega` (the controller's
//! intermediate commands) and the pre-clamp saturation flag are not
//! observable (RL-004: target traces are diagnostic; metrics come from
//! the host-side plant traces). Per §7.5 all tolerated metrics are
//! pose- or wheels-based and ARE computed here:
//!
//! * `final_error_m`, `time_to_within_2cm_s`, `path_length_m`,
//!   `final_heading_rad`, `min_distance_m` — from the full-rate pose
//!   traces, with the exact reference arithmetic
//!   (`aluda_sim::robot::{path_length, time_to_within}`).
//! * `n_lim` / `wheel_limit_time_s` — counted per controller interval as
//!   `|w_r| >= wmax or |w_l| >= wmax` on the applied (post-clamp) wheel
//!   commands. The payload clamps with `min/max`, so a saturated command
//!   equals `±wmax` exactly and the post-clamp test reproduces the
//!   pre-clamp `|w_raw| >= wmax` count, as in SIL.
//!
//! Skipped: the trace `digest` (defined over the 7-signal reference
//! trace set including `v`/`omega`, which the wire does not carry) and
//! the rung-C3 bit-identity check (SIL's job; C5 uses the §7.5
//! tolerances instead).

use std::time::{Duration, Instant};

use aluda_sim::robot::{
    CONTROL_PERIOD_STEPS, DEFAULT_GOAL, DiffDrivePlant, PLANT_DT_S, WITHIN_THRESHOLD_M,
    default_params, path_length, time_to_within,
};
use aluda_sim::{Recorder, Rk4, Scenario};

use crate::HilError;
use crate::binding::Binding;
use crate::link::PlantTransport;

/// Controller period: 10 plant steps of 1 ms (`Ts = 10 ms`, §2.5).
pub const TS: Duration = Duration::from_millis(CONTROL_PERIOD_STEPS as u64);

/// Settle time between the goal publication and `t_0` (lets the payload
/// process the goal; RL-011 — the goal alone must not drive the wheels).
const GOAL_SETTLE: Duration = Duration::from_millis(100);

/// Min/mean/p95/max of a series (milliseconds).
///
/// Re-exported from [`aluda_sim::stats`], where it now lives, rather than
/// defined here: `aluda-app`'s browser monitor reports the same four
/// figures over `performance.now()`, and a p95 taken by a second
/// implementation of the nearest-rank rule would not be comparable with a
/// C5 or C6 p95 (`docs/fleet-rung.md` §4). The app cannot depend on this
/// crate — `std::process`, tokio and rustls, and it builds for
/// `wasm32-unknown-unknown` — so the type moved to the one crate both
/// sides already link, and [`Summary::of`] (private here until M9) is
/// public there for the same reason. Every `aluda_hil::plant::Summary`
/// path still resolves.
pub use aluda_sim::stats::Summary;

/// HIL-04 timing statistics.
#[derive(Debug, Clone, Default)]
pub struct HilStats {
    /// Pose publish → first matching wheels arrival (FIFO-matched: the
    /// i-th `robot/wheels` message answers the i-th pose, the payload's
    /// one-publish-per-pose contract).
    pub latency: Summary,
    /// Wake lateness behind each scheduled deadline.
    pub lateness: Summary,
    /// Interval between consecutive tick wakes (nominal 10 ms).
    pub period: Summary,
    /// Ticks whose interval was integrated with held (not fresh) wheels.
    pub stale_ticks: u32,
    /// `robot/wheels` messages received in total.
    pub wheels_received: u32,
    /// Wheels messages with a wrong payload length.
    pub malformed_wheels: u32,
}

/// Pose-based §4.1 metrics of one HIL run (module docs for the subset).
#[derive(Debug, Clone)]
pub struct HilMetrics {
    /// Distance to the goal at `t_end`.
    pub final_error_m: f64,
    /// §4.1 t2cm; `None` while still `>= 2 cm` at `t_end`.
    pub time_to_within_2cm_s: Option<f64>,
    /// Polyline length of the travelled path.
    pub path_length_m: f64,
    /// Saturated controller intervals (module docs).
    pub n_lim: u32,
    /// `n_lim * Ts`.
    pub wheel_limit_time_s: f64,
    /// Heading at `t_end`, unwrapped.
    pub final_heading_rad: f64,
    /// Smallest distance to the goal over all plant states.
    pub min_distance_m: f64,
}

/// Everything one plant run produced.
#[derive(Debug)]
pub struct PlantRun {
    /// The computed metrics.
    pub metrics: HilMetrics,
    /// HIL-04 statistics.
    pub stats: HilStats,
    /// Full-rate traces (`x`, `y`, `theta`, `w_r`, `w_l`).
    pub recorder: Recorder,
}

/// Runs the wall-clock plant loop for `s` over `link`, publishing on the
/// keys `binding` maps the channels to (module docs).
///
/// One loop serves both rungs: `link` is `&mut dyn` so that the C5 serial
/// link and the C6 mesh link share this schedule, these HIL-04 statistics
/// and this metric computation rather than each getting a copy that could
/// drift. The only per-rung input is `binding`, because the keys differ
/// (`crate::binding`) while the image does not.
///
/// # Errors
///
/// [`HilError::GoalDrove`] when wheels arrive before the first pose, and
/// whatever `link` reports.
pub fn run_plant(
    link: &mut dyn PlantTransport,
    binding: &Binding,
    s: &Scenario,
) -> Result<PlantRun, HilError> {
    let mut p = default_params();
    for (path, value) in &s.overrides {
        p.set(path, *value);
    }
    let wmax = p.get("controller.wmax").unwrap_or(12.0);
    let (xg, yg) = s.goal.unwrap_or(DEFAULT_GOAL);

    let dt = PLANT_DT_S;
    let steps_per_tick = CONTROL_PERIOD_STEPS;
    let n_steps = libm::floor(s.t_end_s / dt + 0.5) as usize;
    let n_ticks = n_steps / steps_per_tick; // 1500 for the 15 s scenarios

    let pose_key = binding.pose();
    link.publish_f64s(binding.goal(), &[xg, yg])?;
    // The goal alone must not drive the wheels (RL-011).
    let early = link.wheels_until(Instant::now() + GOAL_SETTLE)?;
    if !early.is_empty() {
        return Err(HilError::GoalDrove(early.len()));
    }

    let plant = DiffDrivePlant;
    let rk4 = Rk4;
    let mut x = [0.0_f64, 0.0_f64, core::f64::consts::PI / 2.0];
    let mut held = [0.0_f64, 0.0_f64];
    let mut rec = Recorder::new();
    let mut dist: Vec<f64> = Vec::with_capacity(n_steps + 1);
    let mut n_lim: u32 = 0;

    let mut pose_sent: Vec<Instant> = Vec::with_capacity(n_ticks);
    let mut latency_ms: Vec<f64> = Vec::new();
    let mut lateness_ms: Vec<f64> = Vec::with_capacity(n_ticks + 1);
    let mut period_ms: Vec<f64> = Vec::with_capacity(n_ticks);
    let mut received: u32 = 0;
    let mut applied_through: u32 = 0;
    let mut stale_ticks: u32 = 0;
    let mut last_wake: Option<Instant> = None;

    let record = |rec: &mut Recorder, dist: &mut Vec<f64>, t: f64, x: &[f64; 3], u: &[f64; 2]| {
        rec.push("x", t, x[0]);
        rec.push("y", t, x[1]);
        rec.push("theta", t, x[2]);
        rec.push("w_r", t, u[0]);
        rec.push("w_l", t, u[1]);
        let dx = xg - x[0];
        let dy = yg - x[1];
        dist.push(libm::sqrt(dx * dx + dy * dy));
    };

    let t0 = Instant::now() + Duration::from_millis(20);
    // One extra iteration (`k = n_ticks`) closes the final interval.
    for k in 0..=n_ticks {
        let deadline = t0 + TS * u32::try_from(k).unwrap_or(u32::MAX);
        for msg in link.wheels_until(deadline)? {
            let idx = received;
            received = received.saturating_add(1);
            held = msg.wheels; // ZOH: the latest command wins
            if let Some(sent) = pose_sent.get(idx as usize) {
                latency_ms.push(duration_ms(msg.at.saturating_duration_since(*sent)));
            }
        }
        let wake = Instant::now();
        lateness_ms.push(duration_ms(wake.saturating_duration_since(deadline)));
        if let Some(prev) = last_wake {
            period_ms.push(duration_ms(wake.saturating_duration_since(prev)));
        }
        last_wake = Some(wake);

        if k > 0 {
            // Integrate the elapsed interval [t_{k-1}, t_k) with the
            // latest wheels (normally the response to pose k-1).
            if received > applied_through {
                applied_through = received;
            } else {
                stale_ticks = stale_ticks.saturating_add(1);
            }
            if held[0].abs() >= wmax || held[1].abs() >= wmax {
                n_lim = n_lim.saturating_add(1);
            }
            let base = (k - 1) * steps_per_tick;
            for i in 0..steps_per_tick {
                let t = (base + i) as f64 * dt;
                record(&mut rec, &mut dist, t, &x, &held);
                rk4.step(&plant, t, dt, &mut x, &held);
            }
        }
        if k < n_ticks {
            link.publish_f64s(pose_key, &[x[0], x[1], x[2]])?;
            pose_sent.push(Instant::now());
        }
    }
    let t_end = n_steps as f64 * dt;
    record(&mut rec, &mut dist, t_end, &x, &held);

    let final_error_m = dist.last().copied().unwrap_or(0.0);
    let metrics = HilMetrics {
        final_error_m,
        time_to_within_2cm_s: time_to_within(&dist, WITHIN_THRESHOLD_M, dt),
        path_length_m: path_length(rec.trace("x").unwrap_or(&[]), rec.trace("y").unwrap_or(&[])),
        n_lim,
        wheel_limit_time_s: f64::from(n_lim) * (PLANT_DT_S * steps_per_tick as f64),
        final_heading_rad: x[2],
        min_distance_m: dist.iter().copied().fold(f64::INFINITY, f64::min),
    };
    let stats = HilStats {
        latency: Summary::of(&latency_ms),
        lateness: Summary::of(&lateness_ms),
        period: Summary::of(&period_ms),
        stale_ticks,
        wheels_received: received,
        malformed_wheels: link.malformed_wheels(),
    };
    Ok(PlantRun {
        metrics,
        stats,
        recorder: rec,
    })
}

fn duration_ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}
