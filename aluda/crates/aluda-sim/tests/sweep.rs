//! Sweep / Monte-Carlo batch-run tests (PDR 2b).
//!
//! Pins the grid cell ordering (first axis slowest), full-batch determinism
//! (identical digests per cell across runs), seed reproducibility of
//! Monte-Carlo draws, the `[min, max)` draw range, the worst-cell pick of
//! the summary, and the exact HIL-08 LCG constants so the precedent
//! generator can never silently change.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_sim::sweep::{
    GridAxis, Lcg, McAxis, SweepCell, SweepConfig, expand_grid, run_sweep, summarize,
};
use aluda_sim::{RunReport, Scenario};

/// TC-1-like base scenario (default goal), shortened so the batch tests
/// stay quick: cell ordering / determinism do not depend on `t_end`.
fn base(t_end_s: f64) -> Scenario {
    Scenario {
        name: "tc1_nominal".to_string(),
        t_end_s,
        goal: None,
        overrides: vec![],
    }
}

/// The models/robot.toml `kv_kw_grid` axes: kv x kw, 3 x 2 = 6 cells.
fn grid_axes() -> Vec<GridAxis> {
    vec![
        GridAxis {
            param: "controller.kv".to_string(),
            values: vec![0.6, 0.8, 1.0],
        },
        GridAxis {
            param: "controller.kw".to_string(),
            values: vec![2.0, 3.0],
        },
    ]
}

#[test]
fn sweep_grid_covers_cartesian_product() {
    // Pin the expansion itself: first axis slowest, and the degenerate
    // zero-axes product is one empty cell.
    let grid = expand_grid(&grid_axes());
    assert_eq!(grid.len(), 6);
    assert_eq!(
        grid[0],
        vec![
            ("controller.kv".to_string(), 0.6),
            ("controller.kw".to_string(), 2.0),
        ]
    );
    assert_eq!(expand_grid(&[]), vec![Vec::<(String, f64)>::new()]);

    let cells = run_sweep("kv_kw_grid", &base(3.0), &SweepConfig::Grid(grid_axes()));
    assert_eq!(cells.len(), 6);

    // Pinned ordering: first axis (kv) slowest, second axis (kw) fastest.
    let expected = [
        (0.6, 2.0),
        (0.6, 3.0),
        (0.8, 2.0),
        (0.8, 3.0),
        (1.0, 2.0),
        (1.0, 3.0),
    ];
    for (i, (cell, &(kv, kw))) in cells.iter().zip(expected.iter()).enumerate() {
        assert_eq!(cell.index, i);
        assert_eq!(cell.report.scenario, format!("kv_kw_grid#{i}"));
        assert_eq!(
            cell.overrides,
            vec![
                ("controller.kv".to_string(), kv),
                ("controller.kw".to_string(), kw),
            ],
            "cell {i} overrides"
        );
    }
}

#[test]
fn sweep_grid_keeps_base_overrides_first_so_cells_win() {
    // A base override of the swept param must be appended BEFORE the cell's
    // axis override, so the cell value wins when applied in order.
    let mut b = base(2.0);
    b.overrides = vec![("controller.kv".to_string(), 0.1)];
    let axes = vec![GridAxis {
        param: "controller.kv".to_string(),
        values: vec![0.9],
    }];
    let cells = run_sweep("s", &b, &SweepConfig::Grid(axes));
    assert_eq!(
        cells[0].overrides,
        vec![
            ("controller.kv".to_string(), 0.1),
            ("controller.kv".to_string(), 0.9),
        ]
    );
    // And the run really used kv = 0.9: identical to a plain 0.9 run.
    let plain = Scenario {
        name: "s#0".to_string(),
        t_end_s: 2.0,
        goal: None,
        overrides: vec![("controller.kv".to_string(), 0.9)],
    };
    let (plain_report, _) = aluda_sim::robot::run_scenario(&plain);
    assert_eq!(cells[0].report.digest, plain_report.digest);
}

#[test]
fn sweep_grid_is_deterministic() {
    let config = SweepConfig::Grid(grid_axes());
    let a = run_sweep("kv_kw_grid", &base(3.0), &config);
    let b = run_sweep("kv_kw_grid", &base(3.0), &config);
    assert_eq!(a.len(), b.len());
    for (ca, cb) in a.iter().zip(b.iter()) {
        assert_eq!(ca.overrides, cb.overrides);
        assert_eq!(ca.report.digest, cb.report.digest, "cell {}", ca.index);
    }
}

/// The models/robot.toml `kv_monte_carlo` sweep config.
fn mc_config(seed: u32) -> SweepConfig {
    SweepConfig::MonteCarlo {
        axes: vec![McAxis {
            param: "controller.kv".to_string(),
            min: 0.5,
            max: 1.0,
        }],
        runs: 8,
        seed,
    }
}

#[test]
fn monte_carlo_is_seed_reproducible() {
    let a = run_sweep("kv_monte_carlo", &base(8.0), &mc_config(42));
    let b = run_sweep("kv_monte_carlo", &base(8.0), &mc_config(42));
    assert_eq!(a, b, "same seed must reproduce draws, reports and digests");

    let c = run_sweep("kv_monte_carlo", &base(8.0), &mc_config(43));
    assert_eq!(c.len(), a.len());
    assert_ne!(
        a.iter()
            .map(|cell| cell.overrides.clone())
            .collect::<Vec<_>>(),
        c.iter()
            .map(|cell| cell.overrides.clone())
            .collect::<Vec<_>>(),
        "a different seed must draw different overrides"
    );
    assert!(
        a.iter()
            .zip(c.iter())
            .any(|(ca, cc)| ca.report.digest != cc.report.digest),
        "a different seed must change at least one cell digest"
    );
}

#[test]
fn monte_carlo_draws_in_declared_range() {
    let cells = run_sweep("kv_monte_carlo", &base(8.0), &mc_config(42));
    assert_eq!(cells.len(), 8);
    for cell in &cells {
        assert_eq!(cell.overrides.len(), 1);
        let (path, v) = &cell.overrides[0];
        assert_eq!(path, "controller.kv");
        assert!(
            (0.5..1.0).contains(v),
            "draw {v} of cell {} outside [0.5, 1.0)",
            cell.index
        );
    }
    // The draws come from one continuous stream: cell 0 is the seed's
    // first mapped output.
    let mut lcg = Lcg::new(42);
    let expected: Vec<f64> = (0..8).map(|_| lcg.next_in(0.5, 1.0)).collect();
    let drawn: Vec<f64> = cells.iter().map(|c| c.overrides[0].1).collect();
    assert_eq!(drawn, expected);
}

/// Synthetic cell with a chosen final error / convergence outcome.
fn cell(index: usize, final_error_m: f64, t_2cm: Option<f64>) -> SweepCell {
    SweepCell {
        index,
        overrides: vec![],
        report: RunReport {
            scenario: format!("s#{index}"),
            final_error_m,
            time_to_within_2cm_s: t_2cm,
            path_length_m: 1.0,
            n_lim: 0,
            wheel_limit_time_s: 0.0,
            final_heading_rad: 0.5,
            min_distance_m: final_error_m,
            digest: 0,
        },
    }
}

#[test]
fn sweep_summary_picks_true_worst_case() {
    let cells = vec![
        cell(0, 0.010, Some(1.0)), // converged
        cell(1, 0.900, None),      // the worst cell
        cell(2, 0.300, None),
        cell(3, 0.005, Some(2.0)), // converged
    ];
    let s = summarize(&cells).expect("non-empty batch");
    assert_eq!(s.worst_cell, 1);
    assert_eq!(s.n_converged, 2);
    assert_eq!(s.n_not_converged, 2);
    assert_eq!(s.final_error_m.min, 0.005);
    assert_eq!(s.final_error_m.max, 0.900);
    assert!((s.final_error_m.mean - (0.010 + 0.900 + 0.300 + 0.005) / 4.0).abs() < 1e-15);
    // t_2cm present but final error >= 2 cm is NOT converged.
    assert_eq!(
        summarize(&[cell(0, 0.05, Some(1.0))]).unwrap().n_converged,
        0
    );
    assert!(summarize(&[]).is_none());
}

#[test]
fn lcg_matches_reference_sequence() {
    // x' = (1664525 * x + 1013904223) mod 2^32 — the HIL-08 precedent
    // (middleware web/src/mwctl/sil.ts). First five outputs of seed 1,
    // pinned so the constants can never silently change.
    let mut lcg = Lcg::new(1);
    let outputs: Vec<u32> = (0..5).map(|_| lcg.next_u32()).collect();
    assert_eq!(
        outputs,
        vec![
            1_015_568_748,
            1_586_005_467,
            2_165_703_038,
            3_027_450_565,
            217_083_232,
        ]
    );
    // The [min, max) mapping is exactly min + (max - min) * x / 2^32.
    let mut lcg = Lcg::new(1);
    let v = lcg.next_in(2.0, 4.0);
    assert_eq!(v, 2.0 + 2.0 * (1_015_568_748.0 / 4_294_967_296.0));
}
