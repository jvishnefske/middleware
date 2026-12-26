//! Integration tests for `aluda sweep` (PDR 2b): runs the real binary
//! against `models/robot.toml` and pins the table/summary surface plus
//! the unknown-name failure mode.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::process::Command;

/// Path to the checked-in reference robot model.
fn robot_model() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models/robot.toml")
}

/// Run the built `aluda` binary with the given args.
fn aluda(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_aluda"))
        .args(args)
        .output()
        .expect("aluda binary must run")
}

#[test]
fn sweep_cli_runs_grid() {
    let model = robot_model();
    let out = aluda(&["sweep", model.to_str().unwrap(), "--name", "kv_kw_grid"]);
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "sweep must exit 0; stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Header records the mode and cell count.
    assert!(
        stdout.contains("sweep kv_kw_grid (grid, 6 cells, scenario tc1_nominal)"),
        "missing sweep header:\n{stdout}"
    );

    // Exactly the 3 x 2 = 6 cell rows, each starting with its `#<index>`.
    let cell_rows = stdout.lines().filter(|l| l.starts_with('#')).count();
    assert_eq!(cell_rows, 6, "expected 6 cell rows:\n{stdout}");
    for i in 0..6 {
        assert!(
            stdout.lines().any(|l| l.starts_with(&format!("#{i} "))),
            "missing cell row #{i}:\n{stdout}"
        );
    }

    // Both axis columns and the summary block are present.
    assert!(
        stdout.contains("controller.kv"),
        "missing kv axis column:\n{stdout}"
    );
    assert!(
        stdout.contains("controller.kw"),
        "missing kw axis column:\n{stdout}"
    );
    assert!(
        stdout.contains("summary"),
        "missing summary block:\n{stdout}"
    );
    assert!(
        stdout.contains("worst cell"),
        "missing worst-cell line:\n{stdout}"
    );
    assert!(
        stdout.contains("converged"),
        "missing converged count:\n{stdout}"
    );
    assert!(
        stdout.contains("determinism") && stdout.contains("ok (re-ran cell"),
        "missing determinism self-check line:\n{stdout}"
    );
}

#[test]
fn sweep_cli_unknown_name_fails() {
    let model = robot_model();
    let out = aluda(&["sweep", model.to_str().unwrap(), "--name", "no_such_sweep"]);
    assert!(
        !out.status.success(),
        "unknown sweep name must exit nonzero"
    );
    let stderr = String::from_utf8(out.stderr).unwrap();
    // The error names the missing sweep and lists the available ones.
    assert!(stderr.contains("no_such_sweep"), "stderr:\n{stderr}");
    assert!(
        stderr.contains("kv_kw_grid"),
        "stderr must list available sweeps:\n{stderr}"
    );
    assert!(
        stderr.contains("kv_monte_carlo"),
        "stderr must list available sweeps:\n{stderr}"
    );
}

/// `--seed` is a monte_carlo knob; on a grid sweep it is refused rather
/// than silently ignored.
#[test]
fn sweep_cli_seed_on_grid_is_refused() {
    let model = robot_model();
    let out = aluda(&[
        "sweep",
        model.to_str().unwrap(),
        "--name",
        "kv_kw_grid",
        "--seed",
        "7",
    ]);
    assert!(
        !out.status.success(),
        "--seed on a grid sweep must exit nonzero"
    );
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("--seed"), "stderr:\n{stderr}");
}
