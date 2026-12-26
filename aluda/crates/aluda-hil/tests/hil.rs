//! HIL acceptance: TC-1 on a fresh rig, within the §7.5 C5 tolerances.
//!
//! The run takes about 15 s of wall clock (1500 ticks at Ts = 10 ms) plus
//! rig bring-up. On a first run the test also builds the middleware
//! binaries (`cargo build -p mw-posix-node -p mwctl` at the repository root —
//! several minutes cold) and the three payload images
//! (`aluda-codegen-wasm`, unless `ALUDA_SIL_WASM` points at a build).
//!
//! Each rig makes its own scratch run directory with its own PTY pair,
//! so additional scenario tests would not share paths; they would only
//! contend for wall-clock accuracy, so keep HIL tests serialized
//! (`--test-threads=1` or one #[test] running scenarios in sequence) if
//! more are added.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_hil::MiddlewareTools;

#[path = "support/host.rs"]
mod host;

#[test]
fn hil_tc1_within_hil_tolerance() {
    // Build the middleware binaries once if missing (documented cost
    // above); `run_hil` would also do this, but doing it here keeps the
    // failure message attributable to the build, not the rig.
    MiddlewareTools::resolve()
        .expect("middleware checkout")
        .ensure_built()
        .expect("middleware binaries");

    let outcome = aluda_hil::run_hil("tc1_nominal", None, false).expect("HIL run");

    for r in &outcome.verdict.rows {
        eprintln!(
            "{}: golden {:?} measured {:?} delta {:?} tol {:?} pass {}",
            r.name, r.golden, r.measured, r.delta, r.tolerance, r.pass
        );
    }
    let s = &outcome.run.stats;
    eprintln!(
        "HIL-04: latency mean {:.3} ms p95 {:.3} ms max {:.3} ms; lateness max {:.3} ms; \
         period mean {:.3} ms; stale {}; wheels {}",
        s.latency.mean_ms,
        s.latency.p95_ms,
        s.latency.max_ms,
        s.lateness.max_ms,
        s.period.mean_ms,
        s.stale_ticks,
        s.wheels_received
    );
    let load = host::load_note();
    eprintln!("HIL-04: {load}");
    let hint = host::TIMING_HINT;
    assert!(outcome.verdict.pass, "C5 verdict failed; {load}; {hint}");

    // Every pose must have been answered (drops would show here).
    assert_eq!(
        s.wheels_received, 1500,
        "one wheels message per pose; {load}; {hint}"
    );
    assert_eq!(s.malformed_wheels, 0);

    // The evidence record exists (the target copy survives the rig's
    // run-dir cleanup) and carries the HIL-12 required fields.
    let evidence = &outcome.evidence_paths[1];
    let text = std::fs::read_to_string(evidence).expect("evidence file");
    let v: serde_json::Value = text.parse().expect("evidence JSON");
    for field in [
        "test_case",
        "timestamp",
        "image",
        "binding",
        "abi_version",
        "node_id",
        "middleware",
        "tolerances_c5",
        "golden",
        "hil04",
        "verdict",
        "rustc",
    ] {
        assert!(v.get(field).is_some(), "evidence field {field}");
    }
    assert_eq!(v["test_case"], "tc1_nominal");
    assert_eq!(v["verdict"]["overall"], "pass");
    assert_eq!(
        v["image"]["payload_wasm_sha256"].as_str().unwrap().len(),
        64
    );
    assert_eq!(v["binding"]["channels"]["pose"], "robot/pose");
    assert_eq!(v["binding"]["channels"]["goal"], "robot/goal");
    assert_eq!(v["binding"]["channels"]["wheels"], "robot/wheels");
}
