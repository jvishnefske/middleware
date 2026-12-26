//! Software-in-the-loop acceptance tests: the real `payload.wasm` images
//! in the loop against the `aluda-sim` plant, lock-step, rung C3.
//!
//! Every [`run_scenario_sil`] call already asserts per-tick w_r/w_l
//! bit-identity payload-vs-host (an `Err(Divergence)` names the first
//! differing sample); these tests additionally pin the resulting metrics
//! and digests to `golden/robot.toml` — the same goldens, compared the
//! same way, as the pure-sim `aluda-sim` golden tests — and the RL-019
//! fuel budget.
//!
//! The images are built once per test process with
//! `aluda_codegen_wasm::build_all` (slow on the first run; the generated
//! crates share a target dir so rebuilds are cheap). `ALUDA_SIL_WASM`
//! can point at a prebuilt `aluda build -o` output root instead.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use aluda_sil::{FUEL_BUDGET, SilRun, ensure_images, image_dir_for, run_scenario_sil};
use aluda_sim::Scenario;
use aluda_sim::robot::{reference_scenarios, run_scenario};

const GOLDEN: &str = include_str!("../../../golden/robot.toml");
const TOL: f64 = 1e-9;

/// The images root, resolved/built once and shared by all tests.
fn images_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/aluda-payloads");
        ensure_images(&out).unwrap()
    })
}

fn scenario(name: &str) -> Scenario {
    reference_scenarios()
        .into_iter()
        .find(|s| s.name == name)
        .unwrap()
}

/// One SIL run of the named scenario (per-tick C3 asserted inside).
fn sil_run(name: &str) -> SilRun {
    let s = scenario(name);
    let dir = image_dir_for(images_root(), &s).unwrap();
    run_scenario_sil(&s, &dir).unwrap()
}

/// Same comparison as `aluda-sim`'s golden tests, over a SIL report.
fn assert_matches_golden(name: &str) -> SilRun {
    let run = sil_run(name);
    let report = &run.report;
    let root: toml::Table = GOLDEN.parse().unwrap();
    let g = root
        .get(name)
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_else(|| panic!("golden table {name} missing"));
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
    run
}

/// Full rung C3 for TC-1: the per-tick bit assertions complete (the run
/// returns `Ok`) and the SIL traces are bit-identical to the pure-sim
/// traces — equal digests, equal reports.
#[test]
fn sil_tc1_payload_equals_reference() {
    let s = scenario("tc1_nominal");
    let sil = sil_run("tc1_nominal");
    let (pure_report, pure_rec) = run_scenario(&s);
    assert_eq!(sil.recorder.digest(), pure_rec.digest(), "trace digests");
    assert_eq!(sil.report, pure_report, "metric reports");
}

#[test]
fn sil_tc1_matches_golden() {
    assert_matches_golden("tc1_nominal");
}

#[test]
fn sil_tc2_matches_golden() {
    assert_matches_golden("tc2_goal_behind");
}

#[test]
fn sil_tc4_matches_golden() {
    assert_matches_golden("tc4_low_turn_gain");
}

/// TC-3 (weak motors) must FAIL identically through the SIL rig: the
/// golden failing metrics reproduce exactly — the harness reproduces
/// failures, not just successes.
#[test]
fn sil_tc3_fails_identically() {
    let run = assert_matches_golden("tc3_weak_motors");
    // The §4.3 failure signature, through the payload.
    assert!(run.report.time_to_within_2cm_s.is_none(), "never converges");
    assert_eq!(run.report.n_lim, 1500, "clamped at every sample");
    assert!(run.report.min_distance_m >= 0.02);
}

/// RL-019: a TC-1 run's most expensive single payload call stays within
/// the 1M fuel budget. Prints the numbers (run with `--nocapture`).
#[test]
fn sil_fuel_within_budget() {
    let run = sil_run("tc1_nominal");
    let fuel = run.fuel;
    println!(
        "tc1_nominal fuel: calls={} max_call={} total={} (budget {FUEL_BUDGET})",
        fuel.calls, fuel.max_call, fuel.total
    );
    // 1 goal + 1500 poses, plus any mw_alloc calls the deliveries need.
    assert!(
        fuel.calls >= 1501,
        "expected >= 1501 calls, got {}",
        fuel.calls
    );
    assert!(fuel.max_call <= FUEL_BUDGET);
}
