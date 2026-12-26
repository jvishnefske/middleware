//! Golden-data acceptance tests for the differential-drive reference model
//! (spec TC-1..TC-4), plus determinism and recorder-contract tests.
//!
//! Normative method: robot-simulation-use-case.md v0.3 §2.5; goldens
//! normative per §4.2, compared at conformance rung G (§4.3).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_sim::robot::{reference_scenarios, run_scenario};
use aluda_sim::{RunReport, Scenario};

const GOLDEN: &str = include_str!("../../../golden/robot.toml");
const TOL: f64 = 1e-9;

fn scenario(name: &str) -> Scenario {
    reference_scenarios()
        .into_iter()
        .find(|s| s.name == name)
        .unwrap()
}

fn golden_table(name: &str) -> toml::Table {
    let root: toml::Table = GOLDEN.parse().unwrap();
    root.get(name)
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_else(|| panic!("golden table {name} missing"))
}

fn assert_matches_golden(name: &str) -> RunReport {
    let (report, _rec) = run_scenario(&scenario(name));
    let g = golden_table(name);
    let num = |key: &str| -> f64 {
        g.get(key)
            .and_then(toml::Value::as_float)
            .unwrap_or_else(|| panic!("golden {name}.{key} missing"))
    };
    assert!((report.final_error_m - num("final_error_m")).abs() <= TOL);
    assert!((report.path_length_m - num("path_length_m")).abs() <= TOL);
    let g_n_lim = g
        .get("n_lim")
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| panic!("golden {name}.n_lim missing"));
    assert_eq!(
        i64::from(report.n_lim),
        g_n_lim,
        "n_lim mismatch for {name}"
    );
    assert!((report.wheel_limit_time_s - num("wheel_limit_time_s")).abs() <= TOL);
    assert!((report.final_heading_rad - num("final_heading_rad")).abs() <= TOL);
    assert!((report.min_distance_m - num("min_distance_m")).abs() <= TOL);
    match g
        .get("time_to_within_2cm_s")
        .and_then(toml::Value::as_float)
    {
        Some(gt) => {
            let t = report.time_to_within_2cm_s.unwrap();
            assert!((t - gt).abs() <= TOL);
        }
        None => assert!(report.time_to_within_2cm_s.is_none()),
    }
    let gd = g
        .get("digest")
        .and_then(toml::Value::as_str)
        .map(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).unwrap())
        .unwrap();
    assert_eq!(report.digest, gd, "digest mismatch for {name}");
    report
}

#[test]
fn tc1_matches_golden() {
    assert_matches_golden("tc1_nominal");
}

#[test]
fn tc2_matches_golden() {
    assert_matches_golden("tc2_goal_behind");
}

#[test]
fn tc3_matches_golden() {
    assert_matches_golden("tc3_weak_motors");
}

#[test]
fn tc4_matches_golden() {
    assert_matches_golden("tc4_low_turn_gain");
}

/// Conformance rung G (§4.3): each real-valued metric within 1e-9 relative
/// or 1e-12 absolute (whichever is larger) of the §4.2 normative goldens;
/// `n_lim` exactly equal and "none" exactly matched.
#[test]
fn rung_g_matches_spec_goldens() {
    // §4.2 table, 9 significant digits:
    // (scenario, final_error_m, t2cm (None = "none"), path_length_m,
    //  n_lim, final_heading_rad, min_distance_m)
    #[allow(clippy::type_complexity)]
    let spec: [(&str, f64, Option<f64>, f64, u32, f64, f64); 4] = [
        (
            "tc1_nominal",
            8.58267042e-05,
            Some(8.21335452),
            2.54268374,
            69,
            0.566952842,
            8.58267042e-05,
        ),
        (
            "tc2_goal_behind",
            4.05925877e-05,
            Some(7.28116755),
            1.93245319,
            122,
            3.90414785,
            4.05925877e-05,
        ),
        (
            "tc3_weak_motors",
            0.473450315,
            None,
            2.73007443,
            1500,
            -0.22870748,
            0.473450315,
        ),
        (
            "tc4_low_turn_gain",
            0.00128739826,
            Some(8.32227951),
            2.63849391,
            45,
            0.0705685311,
            0.000685212339,
        ),
    ];

    // The §4.2 table prints 9 significant digits, so a spec value carries a
    // quantization error of up to half an ulp in its 9th significant digit
    // (up to ~5e-9 relative for leading digit 1) on top of the rung-G band
    // of 1e-9 relative / 1e-12 absolute. The comparison therefore allows
    // band + half-ulp(9 digits), and ADDITIONALLY requires that our value
    // rounds to exactly the spec's 9 significant digits — which is the
    // strongest claim the printed table supports.
    let ulp9 = |v: f64| -> f64 {
        let exp = libm::floor(libm::log10(v.abs()));
        libm::pow(10.0, exp - 8.0)
    };
    let rung_g = |name: &str, metric: &str, ours: f64, spec_v: f64| {
        let band = (1e-9 * spec_v.abs()).max(1e-12) + 0.5 * ulp9(spec_v);
        assert!(
            (ours - spec_v).abs() <= band,
            "{name}.{metric}: ours {ours:e} vs spec {spec_v:e} exceeds rung-G band {band:e}"
        );
        assert_eq!(
            format!("{ours:.8e}"),
            format!("{spec_v:.8e}"),
            "{name}.{metric}: ours must round to the spec's 9 significant digits"
        );
    };

    for (name, final_error, t2cm, path, n_lim, heading, min_dist) in spec {
        let (r, _) = run_scenario(&scenario(name));
        rung_g(name, "final_error_m", r.final_error_m, final_error);
        rung_g(name, "path_length_m", r.path_length_m, path);
        rung_g(name, "final_heading_rad", r.final_heading_rad, heading);
        rung_g(name, "min_distance_m", r.min_distance_m, min_dist);
        assert_eq!(r.n_lim, n_lim, "{name}.n_lim must match exactly");
        // wheel_limit_time_s is exactly n_lim * Ts by construction (§4.1).
        assert_eq!(r.wheel_limit_time_s, f64::from(n_lim) * 0.01, "{name}");
        match (r.time_to_within_2cm_s, t2cm) {
            (Some(ours), Some(spec_t)) => rung_g(name, "time_to_within_2cm_s", ours, spec_t),
            (None, None) => {}
            (ours, spec_t) => {
                panic!("{name}.time_to_within_2cm_s: ours {ours:?} vs spec {spec_t:?}")
            }
        }
    }
}

/// TC-3 verdict per §4.3 v0.3: all four criteria must hold.
#[test]
fn tc3_wmax4_fails_to_converge() {
    let (report, _) = run_scenario(&scenario("tc3_weak_motors"));
    // 1. Minimum distance >= 0.02 m over the whole run (robust "never").
    assert!(report.min_distance_m >= 0.02);
    // 2. N_lim >= 1490 (clamp active >= 14.9 s).
    assert!(report.n_lim >= 1490);
    // 3. Final error 0.473 +/- 0.02 m.
    assert!((report.final_error_m - 0.473).abs() <= 0.02);
    // 4. Final heading -0.229 +/- 0.02 rad (intentionally looser band).
    assert!((report.final_heading_rad - (-0.229)).abs() <= 0.02);
    assert!(report.time_to_within_2cm_s.is_none());
}

#[test]
fn determinism_two_runs_bitexact() {
    let s = scenario("tc1_nominal");
    let (r1, rec1) = run_scenario(&s);
    let (r2, rec2) = run_scenario(&s);
    assert_eq!(r1.digest, r2.digest);
    assert_eq!(rec1.digest(), rec2.digest());
    assert_eq!(r1, r2);
}

#[test]
fn override_does_not_persist_across_runs() {
    let fresh_tc1 = run_scenario(&scenario("tc1_nominal")).0;
    let _tc3 = run_scenario(&scenario("tc3_weak_motors")).0;
    let tc1_after = run_scenario(&scenario("tc1_nominal")).0;
    assert_eq!(tc1_after, fresh_tc1);
}

#[test]
fn recorder_preserves_source_signal_names() {
    let (_, rec) = run_scenario(&scenario("tc1_nominal"));
    assert_eq!(
        rec.names(),
        vec!["x", "y", "theta", "v", "omega", "w_r", "w_l"]
    );
}

/// Regenerate golden/robot.toml: prints the TOML to stdout.
/// Run with: cargo test -p aluda-sim golden_regen -- --ignored --nocapture
#[test]
#[ignore]
fn golden_regen() {
    println!("# Normative method: robot-simulation-use-case.md v0.3 \u{a7}2.5 (RK4 plant dt=1ms,");
    println!("# ZOH controller Ts=10ms, libm kernels); goldens normative per \u{a7}4.2, rung G.");
    for s in reference_scenarios() {
        let (r, _) = run_scenario(&s);
        println!();
        println!("[{}]", s.name);
        println!("final_error_m = {:?}", r.final_error_m);
        match r.time_to_within_2cm_s {
            Some(t) => println!("time_to_within_2cm_s = {t:?}"),
            None => println!("# time_to_within_2cm_s: none (never converged)"),
        }
        println!("path_length_m = {:?}", r.path_length_m);
        println!("n_lim = {}", r.n_lim);
        println!("wheel_limit_time_s = {:?}", r.wheel_limit_time_s);
        println!("final_heading_rad = {:?}", r.final_heading_rad);
        println!("min_distance_m = {:?}", r.min_distance_m);
        println!("digest = \"0x{:016x}\"", r.digest);
    }
}
