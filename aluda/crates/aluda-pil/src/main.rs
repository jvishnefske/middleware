//! `aluda-pil` — run rung C4 against a target's physical model.
//!
//! # Why this is its own binary
//!
//! Not a subcommand of `aluda`. The interpreter under `wasm-host` is
//! chosen at **build** time and wasmi wins when both backends are
//! enabled, so a binary that could run both rungs would run C3 twice. The
//! rung is a property of the binary, and so the binary is the rung. The
//! same reasoning makes `crates/aluda-pil` its own cargo workspace
//! (`docs/fleet-rung.md` §12.5).
//!
//! # Usage
//!
//! ```text
//! aluda-pil                       # every scenario, every target this build speaks for
//! aluda-pil --target rp2040       # one target
//! aluda-pil --scenario tc1_nominal
//! aluda-pil --list                # the shipped physical models
//! ```
//!
//! Exit status is FAILURE when a run diverges, blows the fuel budget, or
//! does not fit the target it was judged against. An **unknown** row — a
//! characteristic nobody has measured — is printed as `unknown` with what
//! would resolve it, and does not make the run a pass or a failure. It is
//! the one thing a PIL run cannot answer without the board.
//!
//! The decisions live in [`aluda_pil::cli`], which is tested; this file
//! is the printing. The reference images are not built here
//! (`aluda_pil::images_root`): run
//! `cargo run -p aluda -- build -o target/aluda-payloads` in the parent
//! workspace first, or set `ALUDA_SIL_WASM`.

use std::process::ExitCode;

use aluda_pil::cli::{Args, Plan, USAGE, list_targets, speaks_for};
use aluda_rung::physical::{PhysicalModel, RowStatus};

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match Args::parse(&argv) {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
    };
    if args.help {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if args.list {
        return match list_targets() {
            Ok(lines) => {
                for line in lines {
                    println!("{line}");
                }
                ExitCode::SUCCESS
            }
            Err(msg) => {
                eprintln!("error: {msg}");
                ExitCode::FAILURE
            }
        };
    }
    run(&args)
}

/// Runs and prints one scenario against one target; returns whether it
/// passed, adding any unknown rows to `unknowns`.
fn run_one(
    s: &aluda_sim::Scenario,
    images: &std::path::Path,
    model: &PhysicalModel,
    unknowns: &mut usize,
) -> bool {
    let dir = match aluda_rung::image_dir_for(images, s) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: {}: {e}", s.name);
            return false;
        }
    };
    match aluda_pil::run_scenario_pil_for(s, &dir, model) {
        Ok(run) => {
            println!(
                "  {:<18} fuel max_call {:>7}  total {:>10}  {}",
                s.name,
                run.run.fuel.max_call,
                run.run.fuel.total,
                if run.pass() { "fits" } else { "DOES NOT FIT" }
            );
            for row in &run.verdict.rows {
                let status = match &row.status {
                    RowStatus::Pass => "pass",
                    RowStatus::Fail => "FAIL",
                    RowStatus::NotApplicable => "n/a",
                    RowStatus::Unknown(_) => "unknown",
                };
                println!(
                    "      {:<20} {:>12} / {:<12} {status}",
                    row.name, row.measured, row.limit
                );
            }
            for row in run.verdict.unknowns() {
                *unknowns += 1;
                if let RowStatus::Unknown(why) = &row.status {
                    println!("      {} is unknown: {why}", row.name);
                }
            }
            run.pass()
        }
        Err(e) => {
            eprintln!("  {:<18} FAILED: {e}", s.name);
            false
        }
    }
}

fn run(args: &Args) -> ExitCode {
    let images = match aluda_pil::images_root() {
        Ok(root) => root,
        Err(e) => {
            eprintln!(
                "error: rung C4 needs the reference payload images: {e}\n\
                 build them with `cargo run -p aluda -- build -o target/aluda-payloads` in the \
                 parent workspace, or point ALUDA_SIL_WASM at an `aluda build -o` root"
            );
            return ExitCode::FAILURE;
        }
    };
    let plan = match Plan::resolve(args, aluda_pil::BACKEND) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
    };

    println!(
        "rung {} — the payload in the loop on the `{}` interpreter, plant simulated",
        aluda_pil::RUNG,
        aluda_pil::BACKEND
    );

    let mut ok = true;
    let mut unknowns = 0usize;
    for model in &plan.targets {
        println!("\n=== {} ({})", model.name, model.provenance.source());
        if !speaks_for(model.interpreter, aluda_pil::BACKEND) {
            println!(
                "    note: this target's firmware links `{}`, not `{}`, so this run is not a \
                 verdict on it — the interpreter row below says so",
                model.interpreter,
                aluda_pil::BACKEND
            );
        }
        if !model.golden_applies() {
            println!(
                "    note: this model overlays the plant, so golden/robot.toml is not its \
                 baseline"
            );
        }
        for s in &plan.scenarios {
            ok &= run_one(s, &images, model, &mut unknowns);
        }
    }

    if unknowns > 0 {
        println!(
            "\n{unknowns} row(s) could not be computed and are reported as unknown, not as a \
             pass: see models/targets/README.md"
        );
    }
    if ok {
        println!("overall: PASS");
        ExitCode::SUCCESS
    } else {
        println!("overall: FAIL");
        ExitCode::FAILURE
    }
}
