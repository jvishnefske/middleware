//! The §7.5 rung-C5 verdict: measured HIL metrics against the normative
//! goldens in `golden/robot.toml`, within the HIL tolerance row.
//!
//! Tolerance row (use-case v0.3 §7.5, "HIL (signal or electrical)"):
//! final error ≤ 5 mm, t₂cm ± 0.15 s, path length ± 0.010 m,
//! N_lim ± 5 (wheel-limit time ± 0.05 s), final heading ± 0.03 rad.
//! `min_distance_m` has no TC-1/2/4 tolerance column (it is the TC-3
//! verdict input) and is reported informatively, not judged.

use std::path::Path;

use crate::HilError;
use crate::plant::HilMetrics;

/// The §7.5 C5 HIL tolerance row.
#[derive(Debug, Clone, Copy)]
pub struct Tolerances {
    /// `|Δ final_error_m|` bound (≤ 5 mm).
    pub final_error_m: f64,
    /// `|Δ t2cm|` bound (± 0.15 s).
    pub time_to_within_2cm_s: f64,
    /// `|Δ path_length_m|` bound (± 0.010 m).
    pub path_length_m: f64,
    /// `|Δ n_lim|` bound (± 5 samples).
    pub n_lim: u32,
    /// `|Δ wheel_limit_time_s|` bound (± 0.05 s, implied by N_lim ± 5).
    pub wheel_limit_time_s: f64,
    /// `|Δ final_heading_rad|` bound (± 0.03 rad).
    pub final_heading_rad: f64,
}

/// The normative §7.5 values.
pub const C5_HIL: Tolerances = Tolerances {
    final_error_m: 0.005,
    time_to_within_2cm_s: 0.15,
    path_length_m: 0.010,
    n_lim: 5,
    wheel_limit_time_s: 0.05,
    final_heading_rad: 0.03,
};

/// The rung-C6 profile: C5 with the **timing** tolerances widened and the
/// **trajectory** ones untouched.
///
/// The split is not a convenience. A TLS handshake, a router hop and a
/// network change *when* the robot arrives, not *where*: the controller
/// still computes the same wheel commands from the same poses, and the
/// plant still integrates them with the same RK4 at the same 1 ms step.
/// What moves is which controller interval a given command lands in when a
/// reply is late, which shifts the convergence *time* and the count of
/// saturated intervals. So `final_error_m`, `path_length_m` and
/// `final_heading_rad` keep their §7.5 values — a C6 run that misses the
/// goal by more than 5 mm has a real disagreement, not a network problem —
/// and only the three timing rows widen. `c6_tolerances_widen_timing_only`
/// asserts exactly that.
///
/// # What was measured, and what the widening is for
///
/// Measured on the rig of `crates/aluda-hil/tests/mesh.rs` — a real
/// `zenohd` 1.10.1 container with mutual TLS, a real `mw-posix-node` peer,
/// both on loopback on one host, both debug builds — TC-1, 1500 ticks at
/// Ts = 10 ms. Four runs: three with the machine otherwise quiet, and a
/// fourth with it busy.
///
/// | | C5 (PTY) | C6, quiet (three runs) | C6, busy |
/// | --- | --- | --- | --- |
/// | pose→wheels latency, mean | 0.448 ms | 0.905 / 1.013 / 1.154 ms | 1.997 ms |
/// | latency p95 | 0.685 ms | 1.173 / 1.347 / 1.727 ms | 3.194 ms |
/// | latency max | 0.849 ms | 2.759 / 2.690 / 2.949 ms | **10.119 ms** |
/// | tick lateness, max | 0.235 ms | 0.174 / 0.161 / 0.175 ms | 2.581 ms |
/// | tick period, mean | 10.000 ms | 10.000 ms | 10.000 ms |
/// | stale ticks (command held) | 0 | 0 / 0 / 0 | **1** |
/// | wheels received | 1500 | 1500 / 1500 / 1500 | 1500 |
/// | largest judged Δ vs the golden | 0.0 | 0.0 | 5.6e-9 m |
///
/// The quiet runs say the mesh is fast: a TLS handshake, a router hop and
/// a loopback network cost about 0.5 ms of mean latency and about 2 ms of
/// tail, the round trip stays an order of magnitude inside Ts, no tick
/// goes stale, and TC-1 comes out bit-identical to the golden at C6 just
/// as it does at C5. On the quiet rig **no widening is needed at all**,
/// and saying so is the point: the measurement is the evidence.
///
/// The busy run is why the profile is wider anyway. With the machine
/// loaded, one round trip took 10.12 ms — just past Ts — exactly one tick
/// went stale, and the judged metrics moved off the golden by 6
/// nanometres. That is the mechanism the widening budgets for, observed
/// rather than imagined: a tick goes stale when the pose→wheels round trip
/// exceeds Ts, and each stale tick holds the previous command for one
/// 10 ms interval, which shifts a threshold crossing by one interval and
/// can add one to the saturated-interval count.
///
/// So the widening is expressed in intervals — **10 intervals, 0.10 s** —
/// and the same number drives all three rows:
///
/// * `time_to_within_2cm_s` 0.15 s + 0.10 s = **0.25 s**;
/// * `n_lim` 5 + 10 = **15**;
/// * `wheel_limit_time_s` = `n_lim` × Ts = **0.15 s**, kept consistent
///   with `n_lim` exactly as §7.5 keeps 0.05 s consistent with 5.
///
/// Ten intervals is ten times the worst staleness observed, and 0.67% of
/// TC-1's 1500 ticks. Nothing is hidden by it: `stale_ticks` is in the
/// HIL-04 statistics and in the evidence record of every run, so a C6 run
/// that spends this budget says so, and
/// `fleet_c6_tc1_within_c6_tolerance` fails if the staleness it measures
/// ever exceeds what the widening allows for — at which point the profile
/// is re-measured rather than relaxed.
///
/// These are the numbers `docs/fleet-rung.md` §4 records. A C6 run that
/// passes on trajectory while blowing its latency budget is reported as
/// such rather than averaged away.
pub const C6_MESH: Tolerances = Tolerances {
    // Trajectory: identical to C5, by design.
    final_error_m: C5_HIL.final_error_m,
    path_length_m: C5_HIL.path_length_m,
    final_heading_rad: C5_HIL.final_heading_rad,
    // Timing: C5 plus ten controller intervals (0.10 s at Ts = 10 ms).
    time_to_within_2cm_s: 0.25,
    n_lim: 15,
    wheel_limit_time_s: 0.15,
};

/// One scenario's golden metrics from `golden/robot.toml`.
#[derive(Debug, Clone)]
pub struct Golden {
    /// `final_error_m`.
    pub final_error_m: f64,
    /// `time_to_within_2cm_s`; absent when the run never converged.
    pub time_to_within_2cm_s: Option<f64>,
    /// `path_length_m`.
    pub path_length_m: f64,
    /// `n_lim`.
    pub n_lim: u32,
    /// `wheel_limit_time_s`.
    pub wheel_limit_time_s: f64,
    /// `final_heading_rad`.
    pub final_heading_rad: f64,
    /// `min_distance_m`.
    pub min_distance_m: f64,
}

/// Loads scenario `name` from the golden file (`golden/robot.toml`).
///
/// # Errors
///
/// [`HilError::Golden`] on a missing file, section or field.
pub fn load_golden(path: &Path, name: &str) -> Result<Golden, HilError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| HilError::Golden(format!("{}: {e}", path.display())))?;
    let value: toml::Value = text
        .parse()
        .map_err(|e| HilError::Golden(format!("{}: {e}", path.display())))?;
    let table = value
        .get(name)
        .and_then(toml::Value::as_table)
        .ok_or_else(|| HilError::Golden(format!("no [{name}] in {}", path.display())))?;
    let num = |field: &str| -> Result<f64, HilError> {
        table
            .get(field)
            .and_then(toml::Value::as_float)
            .or_else(|| {
                table
                    .get(field)
                    .and_then(toml::Value::as_integer)
                    .map(|i| i as f64)
            })
            .ok_or_else(|| HilError::Golden(format!("[{name}] has no float {field}")))
    };
    let n_lim = table
        .get("n_lim")
        .and_then(toml::Value::as_integer)
        .and_then(|i| u32::try_from(i).ok())
        .ok_or_else(|| HilError::Golden(format!("[{name}] has no integer n_lim")))?;
    Ok(Golden {
        final_error_m: num("final_error_m")?,
        time_to_within_2cm_s: table
            .get("time_to_within_2cm_s")
            .and_then(toml::Value::as_float),
        path_length_m: num("path_length_m")?,
        n_lim,
        wheel_limit_time_s: num("wheel_limit_time_s")?,
        final_heading_rad: num("final_heading_rad")?,
        min_distance_m: num("min_distance_m")?,
    })
}

/// One metric's comparison.
#[derive(Debug, Clone)]
pub struct MetricVerdict {
    /// Metric name (the golden file's key).
    pub name: &'static str,
    /// The golden value (`None`: golden t2cm absent).
    pub golden: Option<f64>,
    /// The measured value (`None`: measured t2cm absent).
    pub measured: Option<f64>,
    /// `measured - golden` when both exist.
    pub delta: Option<f64>,
    /// The tolerance applied (`None`: informative row, not judged).
    pub tolerance: Option<f64>,
    /// Whether this row passes.
    pub pass: bool,
}

/// The per-metric rows and the overall verdict.
#[derive(Debug, Clone)]
pub struct Verdict {
    /// One row per metric.
    pub rows: Vec<MetricVerdict>,
    /// All judged rows passed.
    pub pass: bool,
}

fn row(
    name: &'static str,
    golden: Option<f64>,
    measured: Option<f64>,
    tolerance: Option<f64>,
) -> MetricVerdict {
    let delta = match (measured, golden) {
        (Some(m), Some(g)) => Some(m - g),
        _ => None,
    };
    let pass = match tolerance {
        // Informative row: always passes.
        None => true,
        Some(tol) => match delta {
            Some(d) => d.abs() <= tol,
            // Judged row where one side is absent: pass only when BOTH
            // are absent (e.g. TC-3 never converges in golden and HIL).
            None => measured.is_none() && golden.is_none(),
        },
    };
    MetricVerdict {
        name,
        golden,
        measured,
        delta,
        tolerance,
        pass,
    }
}

/// Judges `m` against `g` within `tol`.
#[must_use]
pub fn judge(m: &HilMetrics, g: &Golden, tol: &Tolerances) -> Verdict {
    let rows = vec![
        row(
            "final_error_m",
            Some(g.final_error_m),
            Some(m.final_error_m),
            Some(tol.final_error_m),
        ),
        row(
            "time_to_within_2cm_s",
            g.time_to_within_2cm_s,
            m.time_to_within_2cm_s,
            Some(tol.time_to_within_2cm_s),
        ),
        row(
            "path_length_m",
            Some(g.path_length_m),
            Some(m.path_length_m),
            Some(tol.path_length_m),
        ),
        row(
            "n_lim",
            Some(f64::from(g.n_lim)),
            Some(f64::from(m.n_lim)),
            Some(f64::from(tol.n_lim)),
        ),
        row(
            "wheel_limit_time_s",
            Some(g.wheel_limit_time_s),
            Some(m.wheel_limit_time_s),
            Some(tol.wheel_limit_time_s),
        ),
        row(
            "final_heading_rad",
            Some(g.final_heading_rad),
            Some(m.final_heading_rad),
            Some(tol.final_heading_rad),
        ),
        // Informative: judged only by the TC-3 §4.3 verdict, which is
        // out of this rung's tolerance row.
        row(
            "min_distance_m",
            Some(g.min_distance_m),
            Some(m.min_distance_m),
            None,
        ),
    ];
    let pass = rows.iter().all(|r| r.pass);
    Verdict { rows, pass }
}
