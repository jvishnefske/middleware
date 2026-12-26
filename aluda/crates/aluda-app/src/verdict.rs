//! Scenario verdicts (PDR finding 2a).
//!
//! The PDR review found that the app reported "no issues" while
//! `tc3_weak_motors` visibly failed to converge: the Issues pane covers
//! parse/lower diagnostics only, so scenario *outcomes* need their own
//! explicit verdicts. The expectations live here in the app — not in
//! `aluda-sim`, whose reference scenarios stay untouched — as a small
//! table mapping scenario name to an [`Expectation`].
//!
//! Per use-case §4.3 / RL-012, TC-3 (weak motors) is **specified** to fail
//! to converge: the correct verdict for a non-converging TC-3 run is
//! "expected fail (pass)", not an error. TC-1/TC-2/TC-4 must converge.

use aluda_sim::RunReport;
use aluda_sim::robot::{CONTROL_PERIOD_STEPS, PLANT_DT_S};

/// What the spec expects of a scenario run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expectation {
    /// The run must converge: `t_2cm` present and `final_error < 0.02 m`.
    Converges,
    /// The run must NOT converge (`t_2cm` absent) — the spec-mandated
    /// failure demonstration (§4.3 / RL-012).
    ExpectedFailure,
}

/// Expectation table for the reference scenarios. Unknown scenario names
/// default to [`Expectation::Converges`] — the conservative choice: a
/// non-converging run of an unlisted scenario surfaces as FAIL rather
/// than being silently excused.
pub fn expectation_for(scenario: &str) -> Expectation {
    match scenario {
        "tc3_weak_motors" => Expectation::ExpectedFailure,
        _ => Expectation::Converges,
    }
}

/// The verdict of one completed run, judged against its [`Expectation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Expected convergence and got it.
    Pass,
    /// Expected failure and the run indeed did not converge: a pass,
    /// styled as notable (amber) rather than green.
    ExpectedFail,
    /// The run contradicted its expectation.
    Fail {
        /// `true` when an [`Expectation::ExpectedFailure`] scenario
        /// converged anyway ("unexpectedly converged").
        unexpectedly_converged: bool,
    },
}

impl Verdict {
    /// Whether this verdict is a FAIL (either direction).
    pub fn is_fail(self) -> bool {
        matches!(self, Verdict::Fail { .. })
    }

    /// The row/status text for this verdict.
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Pass => "pass",
            Verdict::ExpectedFail => "expected fail (pass)",
            Verdict::Fail {
                unexpectedly_converged: false,
            } => "fail",
            Verdict::Fail {
                unexpectedly_converged: true,
            } => "fail (unexpectedly converged)",
        }
    }
}

/// Judge a completed run against the expectation for its scenario.
///
/// * [`Expectation::Converges`]: PASS iff `t_2cm` is present **and**
///   `final_error_m < 0.02`; otherwise FAIL.
/// * [`Expectation::ExpectedFailure`]: PASS (as "expected fail") iff the
///   run did NOT converge (`t_2cm` absent); a converging run is a FAIL
///   ("unexpectedly converged") — the spec's failure case vanished.
pub fn verdict(report: &RunReport) -> Verdict {
    // The convergence predicate itself is shared (PDR 2b): sweeps, the CLI
    // and these verdicts all judge through `RunReport::converged`.
    let converged = report.converged();
    match expectation_for(&report.scenario) {
        Expectation::Converges => {
            if converged {
                Verdict::Pass
            } else {
                Verdict::Fail {
                    unexpectedly_converged: false,
                }
            }
        }
        Expectation::ExpectedFailure => {
            if report.time_to_within_2cm_s.is_none() {
                Verdict::ExpectedFail
            } else {
                Verdict::Fail {
                    unexpectedly_converged: true,
                }
            }
        }
    }
}

/// Whether the wheel commands were saturated for the *entire* run: `n_lim`
/// equals the number of controller samples (`t_end / Ts`, e.g. 1500 for
/// the 15 s reference scenarios). Such a run never left the actuator
/// limit, which deserves an explicit note in the Scenarios row.
pub fn saturated_all_run(report: &RunReport, t_end_s: f64) -> bool {
    let ts = PLANT_DT_S * CONTROL_PERIOD_STEPS as f64;
    let n_ctrl = (t_end_s / ts + 0.5).floor() as u32;
    n_ctrl > 0 && report.n_lim >= n_ctrl
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn report(name: &str, final_error_m: f64, t_2cm: Option<f64>, n_lim: u32) -> RunReport {
        RunReport {
            scenario: name.to_owned(),
            final_error_m,
            time_to_within_2cm_s: t_2cm,
            path_length_m: 0.0,
            n_lim,
            wheel_limit_time_s: 0.0,
            final_heading_rad: 0.0,
            min_distance_m: 0.0,
            digest: 0,
        }
    }

    #[test]
    fn converging_scenarios_pass() {
        let r = report("tc1_nominal", 0.001, Some(5.0), 10);
        assert_eq!(verdict(&r), Verdict::Pass);
        assert_eq!(verdict(&r).label(), "pass");
    }

    #[test]
    fn non_converging_converge_scenario_fails() {
        let r = report("tc1_nominal", 0.5, None, 10);
        let v = verdict(&r);
        assert!(v.is_fail());
        assert_eq!(v.label(), "fail");
    }

    #[test]
    fn tc3_not_converging_is_expected_fail() {
        let r = report("tc3_weak_motors", 0.4, None, 1500);
        let v = verdict(&r);
        assert_eq!(v, Verdict::ExpectedFail);
        assert!(!v.is_fail());
        assert_eq!(v.label(), "expected fail (pass)");
    }

    #[test]
    fn tc3_converging_is_an_unexpected_convergence_fail() {
        let r = report("tc3_weak_motors", 0.001, Some(9.0), 0);
        let v = verdict(&r);
        assert!(v.is_fail());
        assert_eq!(v.label(), "fail (unexpectedly converged)");
    }

    #[test]
    fn full_saturation_is_flagged() {
        assert!(saturated_all_run(
            &report("tc3_weak_motors", 0.4, None, 1500),
            15.0
        ));
        assert!(!saturated_all_run(
            &report("tc1_nominal", 0.0, Some(5.0), 1499),
            15.0
        ));
    }
}
