//! `aluda-hil-plant`: run one scenario end to end on a fresh HIL rig and
//! print the verdict table (nonzero exit on a failed verdict).
//!
//! ```text
//! aluda-hil-plant --scenario tc1_nominal [--images <dir>] [--keep]
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

use aluda_hil::plant::Summary;

const USAGE: &str = "usage: aluda-hil-plant --scenario <tc1_nominal|tc2_goal_behind|tc3_weak_motors|tc4_low_turn_gain> [--images <dir>] [--keep]";

struct Args {
    scenario: String,
    images: Option<PathBuf>,
    keep: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut scenario = None;
    let mut images = None;
    let mut keep = false;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--scenario" => scenario = Some(it.next().ok_or("--scenario needs a name")?),
            "--images" => images = Some(PathBuf::from(it.next().ok_or("--images needs a dir")?)),
            "--keep" => keep = true,
            "--help" | "-h" => return Err(String::new()),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(Args {
        scenario: scenario.ok_or("--scenario is required")?,
        images,
        keep,
    })
}

fn fmt_opt(v: Option<f64>) -> String {
    v.map_or_else(|| "-".to_string(), |x| format!("{x:.6}"))
}

fn print_summary(label: &str, s: &Summary) {
    println!(
        "  {label:<14} min {:7.3} ms  mean {:7.3} ms  p95 {:7.3} ms  max {:7.3} ms  (n={})",
        s.min_ms, s.mean_ms, s.p95_ms, s.max_ms, s.n
    );
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("{msg}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };

    let outcome = match aluda_hil::run_hil(&args.scenario, args.images.as_deref(), args.keep) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("aluda-hil-plant: {e}");
            return ExitCode::FAILURE;
        }
    };

    println!(
        "HIL rung {} verdict — {} (image set {}, sha256 {})",
        outcome.rung, outcome.scenario, outcome.image.set, outcome.image.sha256
    );
    println!(
        "{:<22} {:>14} {:>14} {:>12} {:>10}  verdict",
        "metric", "golden", "measured", "delta", "tolerance"
    );
    for r in &outcome.verdict.rows {
        println!(
            "{:<22} {:>14} {:>14} {:>12} {:>10}  {}",
            r.name,
            fmt_opt(r.golden),
            fmt_opt(r.measured),
            r.delta
                .map_or_else(|| "-".to_string(), |d| format!("{d:+.6}")),
            r.tolerance
                .map_or_else(|| "info".to_string(), |t| format!("{t}")),
            if r.pass { "pass" } else { "FAIL" },
        );
    }
    let stats = &outcome.run.stats;
    println!("HIL-04 timing:");
    print_summary("latency", &stats.latency);
    print_summary("tick lateness", &stats.lateness);
    print_summary("tick period", &stats.period);
    println!(
        "  stale ticks {}  wheels received {}  malformed {}",
        stats.stale_ticks, stats.wheels_received, stats.malformed_wheels
    );
    println!("evidence: {}", outcome.evidence_paths[1].display());
    if args.keep {
        println!("run dir kept: {}", outcome.run_dir.display());
    }

    if outcome.verdict.pass {
        println!("overall: PASS");
        ExitCode::SUCCESS
    } else {
        println!("overall: FAIL");
        ExitCode::FAILURE
    }
}
