//! Processor-in-the-loop acceptance tests, **rung C4**: the real
//! `payload.wasm` images in the loop against the `aluda-sim` plant,
//! lock-step, on the `wasm-micro` interpreter — and held against each
//! reference target's physical model.
//!
//! These are deliberately the *same* assertions rung C3 makes
//! (`crates/aluda-sil/tests/sil.rs`), against the same goldens, computed
//! the same way. That is what makes C4 a rung and not a second test
//! suite: if the numbers come out equal, the difference between a posix
//! node and a chip without CAS atomics is no longer the arithmetic.
//!
//! The images are **not** built here. `aluda-pil` never drives `cargo`
//! (see `aluda_pil::images_root` for why), so a run needs the reference
//! images present: `cargo run -p aluda -- build -o target/aluda-payloads`
//! in the parent workspace, which is also what the C3 tests leave behind,
//! or `ALUDA_SIL_WASM` pointing at an `aluda build -o` root. Without one
//! these tests fail with a message saying exactly that — they do not skip,
//! because a rung that is quietly absent from the gate is a rung nobody
//! runs.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use aluda_pil::{PilSession, images_root, run_scenario_pil, run_scenario_pil_for};
use aluda_rung::physical::{RowStatus, load, shipped};
use aluda_rung::{FUEL_BUDGET, RungRun, image_dir_for};
use aluda_sim::Scenario;
use aluda_sim::robot::{reference_scenarios, run_scenario};

const GOLDEN: &str = include_str!("../../../golden/robot.toml");
const TOL: f64 = 1e-9;

/// The images root, resolved once and shared by all tests.
fn images() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        images_root().unwrap_or_else(|e| {
            panic!(
                "rung C4 needs the reference payload images: {e}\n\
                 build them with `cargo run -p aluda -- build -o target/aluda-payloads` in the \
                 parent workspace, or point ALUDA_SIL_WASM at an `aluda build -o` root"
            )
        })
    })
}

fn scenario(name: &str) -> Scenario {
    reference_scenarios()
        .into_iter()
        .find(|s| s.name == name)
        .unwrap()
}

/// One C4 run of the named scenario (per-tick bit-identity asserted
/// inside `run_scenario_pil`).
fn pil_run(name: &str) -> RungRun {
    let s = scenario(name);
    let dir = image_dir_for(images(), &s).unwrap();
    run_scenario_pil(&s, &dir).unwrap()
}

/// Exactly the comparison rung C3's `assert_matches_golden` makes, over a
/// C4 report.
fn assert_matches_golden(name: &str) -> RungRun {
    let run = pil_run(name);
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

/// AL-PIL-01. The guard that makes every other test in this file mean
/// what it says: this build runs on `wasm-micro`.
///
/// Unconditional, with no `#[cfg]` and no skip. `wasm-host` picks its
/// interpreter with `#[cfg]` and **wasmi wins when both features are
/// on**, so an `aluda-pil` resolved beside `aluda-sil` would receive a
/// wasmi `wasm-host`, run rung C3 a second time, report it as C4, and
/// pass. Nothing else here would notice. This is why the crate is its own
/// cargo workspace, and this is the assertion that keeps it one.
#[test]
fn pil_runs_on_the_micro_interpreter() {
    assert_eq!(
        PilSession::backend(),
        aluda_pil::BACKEND,
        "rung C4 is defined over wasm-micro; a wasmi build here would re-run rung C3 and \
         report it as C4. Check that crates/aluda-pil is still excluded from the root \
         workspace and that its wasm-host dependency still has default-features = false."
    );
}

/// AL-PIL-02. Rung C4 for TC-1: the per-tick `w_r`/`w_l` bit-identity
/// assertions complete against the host reference, and the resulting
/// traces are bit-identical to the pure simulator's — equal digests,
/// equal reports.
///
/// This is the premise the "additional node targets up the same ladder"
/// backlog item rested on, now measured: the payload computes the same
/// bits under the interpreter a chip without CAS atomics must use.
#[test]
fn pil_tc1_payload_equals_reference() {
    let s = scenario("tc1_nominal");
    let pil = pil_run("tc1_nominal");
    let (pure_report, pure_rec) = run_scenario(&s);
    assert_eq!(pil.recorder.digest(), pure_rec.digest(), "trace digests");
    assert_eq!(pil.report, pure_report, "metric reports");
}

#[test]
fn pil_tc1_matches_golden() {
    assert_matches_golden("tc1_nominal");
}

#[test]
fn pil_tc2_matches_golden() {
    assert_matches_golden("tc2_goal_behind");
}

#[test]
fn pil_tc4_matches_golden() {
    assert_matches_golden("tc4_low_turn_gain");
}

/// AL-PIL-03. TC-3 (weak motors) must FAIL identically at rung C4: the
/// §4.3 failure signature reproduces exactly. A harness that only
/// reproduces successes is not a harness.
#[test]
fn pil_tc3_fails_identically() {
    let run = assert_matches_golden("tc3_weak_motors");
    assert!(run.report.time_to_within_2cm_s.is_none(), "never converges");
    assert_eq!(run.report.n_lim, 1500, "clamped at every sample");
    assert!(run.report.min_distance_m >= 0.02);
}

/// AL-PIL-04. RL-019 at rung C4, measured in this interpreter's own
/// units.
///
/// Fuel is a per-interpreter count — `wasm-micro` meters the module's
/// instructions as written, wasmi meters its translated bytecode — so a
/// figure is only meaningful beside the name of the interpreter that
/// produced it, and C4 measures its own rather than inheriting C3's. Run
/// with `--nocapture` for the numbers.
#[test]
fn pil_fuel_within_budget() {
    let run = pil_run("tc1_nominal");
    let fuel = run.fuel;
    println!(
        "rung C4 (micro) tc1_nominal fuel: calls={} max_call={} total={} (budget {FUEL_BUDGET})",
        fuel.calls, fuel.max_call, fuel.total
    );
    assert!(
        fuel.calls >= 1501,
        "expected >= 1501 calls (1 goal + 1500 poses), got {}",
        fuel.calls
    );
    assert!(fuel.max_call <= FUEL_BUDGET);
}

/// AL-PIL-10. A C4 run parameterised by the RP2040's physical model: the
/// image is loaded under the one 64 KiB page that chip's firmware
/// enforces, and then held against its heap arena and store slot.
///
/// This is the question the ladder has never been able to ask — does the
/// payload fit, and compute the right bits, on a chip that has no wasmi
/// build at all — and the numbers come from middleware's own firmware
/// profile rather than from this repository.
#[test]
fn pil_tc1_fits_the_rp2040_physical_model() {
    let s = scenario("tc1_nominal");
    let dir = image_dir_for(images(), &s).unwrap();
    let target = load("rp2040").unwrap();
    let run = run_scenario_pil_for(&s, &dir, &target).unwrap();

    for row in &run.verdict.rows {
        println!(
            "rp2040 {:<20} {:>12} / {:<12} {:?}",
            row.name, row.measured, row.limit, row.status
        );
    }
    assert!(
        run.pass(),
        "the payload must fit an RP2040 running wasm-micro: {:#?}",
        run.verdict.rows
    );
    // Bit-identity still held, under the target's limits.
    let (pure_report, _) = run_scenario(&s);
    assert_eq!(run.run.report, pure_report);

    // The rows that are really checked, not merely not contradicted.
    let row = |name: &str| {
        run.verdict
            .rows
            .iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("no {name} row"))
    };
    assert_eq!(row("interpreter").status, RowStatus::Pass);
    assert_eq!(row("image_bytes").status, RowStatus::Pass);
    assert_eq!(row("payload_heap_bytes").status, RowStatus::Pass);
    assert_eq!(row("linear_memory_bytes").status, RowStatus::Pass);
    assert_eq!(row("fuel_per_call").status, RowStatus::Pass);
    // And the one that is not: no board measurement exists.
    assert_eq!(run.verdict.unknowns().len(), 1);
    assert_eq!(run.verdict.unknowns()[0].name, "worst_call_us");
}

/// AL-PIL-11. A C4 run cannot be claimed for a target whose firmware
/// links wasmi, and the verdict says so in the `interpreter` row rather
/// than quietly passing on the memory rows.
///
/// The RP2350 is the case that matters: same vendor, same pin map, but it
/// *has* CAS atomics, so its firmware links wasmi and this measurement is
/// not about it.
#[test]
fn a_c4_run_is_not_a_verdict_on_a_wasmi_target() {
    let s = scenario("tc1_nominal");
    let dir = image_dir_for(images(), &s).unwrap();
    let target = load("rp2350").unwrap();
    let run = run_scenario_pil_for(&s, &dir, &target).unwrap();
    assert!(
        !run.pass(),
        "a micro measurement must not pass a wasmi target's model"
    );
    let row = run
        .verdict
        .rows
        .iter()
        .find(|r| r.name == "interpreter")
        .unwrap();
    assert_eq!(row.status, RowStatus::Fail);
    assert_eq!(row.measured, "micro");
    assert_eq!(row.limit, "wasmi");
}

/// AL-PIL-12. Every shipped physical model whose interpreter is `micro`
/// gets a C4 verdict, and each one's unknown rows are reported rather
/// than assumed away. The loop is over the files, so a new board added to
/// `models/targets` is judged without this test being edited.
#[test]
fn every_micro_target_gets_a_verdict_with_its_unknowns_named() {
    let s = scenario("tc1_nominal");
    let dir = image_dir_for(images(), &s).unwrap();
    let mut judged = 0;
    for name in shipped().unwrap() {
        let target = load(&name).unwrap();
        if target.interpreter != aluda_rung::physical::Interpreter::Micro {
            continue;
        }
        let run = run_scenario_pil_for(&s, &dir, &target).unwrap();
        judged += 1;
        println!("--- {name} ({})", target.provenance.source());
        for row in &run.verdict.rows {
            println!(
                "    {:<20} {:>12} / {:<12} {:?}",
                row.name, row.measured, row.limit, row.status
            );
        }
        assert!(run.pass(), "{name}: {:#?}", run.verdict.rows);
        let unknowns = run.verdict.unknowns();
        assert_eq!(
            unknowns.len(),
            1,
            "{name}: expected exactly the timing unknown"
        );
        match &unknowns[0].status {
            RowStatus::Unknown(why) => assert!(
                why.contains(&name) && why.contains("on the board"),
                "{name}: an unknown must name the target and what would resolve it: {why}"
            ),
            other => panic!("{name}: {other:?}"),
        }
    }
    assert!(judged >= 2, "expected the RP2040 and the ESP32-C3");
}
