//! The commands that work on a model file: `check`, `sim`, `verify` and
//! the sweeps of a model written in equations.

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use aluda_ir::Checked;
use aluda_ir::system::System;
use aluda_model::{Diag, Model, Severity};
use aluda_sim::system::SystemRun;
use aluda_sim::{adapt, robot, system};
use aluda_verify::solver::{Program, SOLVER_VARIABLE, Solve};
use aluda_verify::{Example, Finding, Verdict};

/// A model file that parsed, with everything known about it.
pub struct Loaded {
    pub model: Model,
    pub checked: Checked,
}

/// Reads and checks a model, printing every problem as an error when it
/// cannot be used.
pub fn load(path: &Path) -> Result<Loaded, ExitCode> {
    let text = read(path)?;
    let (model, mut diags) = aluda_model::parse_with_diags(&text);
    let checked = model.as_ref().map(aluda_ir::check).unwrap_or_default();
    diags.extend(checked.diags.iter().cloned());
    let broken = diags.iter().any(|d| d.severity == Severity::Error);
    match model {
        Some(model) if !broken => Ok(Loaded { model, checked }),
        _ => {
            for d in &diags {
                eprintln!("{}", describe(&text, d));
            }
            eprintln!("error: {} has model errors", path.display());
            Err(ExitCode::FAILURE)
        }
    }
}

fn read(path: &Path) -> Result<String, ExitCode> {
    std::fs::read_to_string(path).map_err(|err| {
        eprintln!("error: cannot read {}: {err}", path.display());
        ExitCode::FAILURE
    })
}

/// One problem on one line: severity, code, place, message.
fn describe(text: &str, d: &Diag) -> String {
    let severity = match d.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
    };
    let at = d.span.as_ref().map_or_else(String::new, |span| {
        let (line, column) = line_column(text, span.start);
        format!(" line {line}, column {column}")
    });
    format!("{severity}[{}]{at}: {}", d.code, d.msg)
}

/// Line and column of a byte, counted from 1.
fn line_column(text: &str, byte: usize) -> (usize, usize) {
    let before = text.get(..byte).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let start = before.rfind('\n').map_or(0, |i| i + 1);
    (line, before[start..].chars().count() + 1)
}

/// `aluda check MODEL`.
pub fn check(path: &Path) -> ExitCode {
    let text = match read(path) {
        Ok(text) => text,
        Err(code) => return code,
    };
    // `parse_with_diags`, not `parse`: the convenience wrapper drops
    // warning-only diagnostics, and `check` must surface every diagnostic
    // (PDR 2a -- "ok" must mean no findings, not merely no errors).
    let (model, mut diags) = aluda_model::parse_with_diags(&text);
    if let Some(model) = &model {
        diags.extend(aluda_ir::check(model).diags);
    }
    if diags.is_empty() {
        println!("{}: ok", path.display());
        return ExitCode::SUCCESS;
    }
    for d in &diags {
        println!("{}", describe(&text, d));
    }
    let errors = diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    println!(
        "{}: {errors} error(s), {} warning(s)",
        path.display(),
        diags.len() - errors
    );
    if errors > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// `aluda sim MODEL [--scenario NAME]`: one scenario, or all of them.
pub fn sim(path: &Path, scenario: Option<&str>) -> ExitCode {
    let loaded = match load(path) {
        Ok(loaded) => loaded,
        Err(code) => return code,
    };
    let model = &loaded.model;
    let chosen: Vec<&aluda_model::Scenario> = model
        .scenarios
        .iter()
        .filter(|s| scenario.is_none_or(|name| s.name == name))
        .collect();
    if chosen.is_empty() {
        match scenario {
            Some(name) => eprintln!("error: no scenario {name:?} in {}; it has:", path.display()),
            None => eprintln!("error: {} has no scenarios to run", path.display()),
        }
        for s in &model.scenarios {
            eprintln!("  {}", s.name);
        }
        return ExitCode::FAILURE;
    }
    if let Some(system) = &loaded.checked.system {
        let mut passed = true;
        for case in chosen.iter().filter_map(|s| system.case(&s.name)) {
            let run = system::run(system, case);
            passed &= run.passed();
            print_run(system, &run);
        }
        return if passed {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if !adapt::is_robot(model) {
        eprintln!(
            "error: {} has no `equations`, so there is no behavior to simulate",
            path.display()
        );
        return ExitCode::FAILURE;
    }
    for s in chosen {
        let (report, _) = robot::run_scenario(&adapt::scenario(model, s));
        crate::print_report(&report);
    }
    ExitCode::SUCCESS
}

fn print_run(system: &System, run: &SystemRun) {
    println!("scenario {} to {:.3} s", run.scenario, run.t_end_s);
    for u in &system.units {
        for p in &u.outputs {
            let name = format!("{}.{}", u.name, p.name);
            let value = run.last(&name).unwrap_or(f64::NAN);
            let unit = p.unit.as_deref().unwrap_or("");
            println!("  {name:<28} {value:>14.6} {unit}");
        }
    }
    for e in &run.expect {
        println!("  {} {}", if e.holds { "meets " } else { "MISSES" }, e.text);
    }
    for b in &run.breaches {
        println!(
            "  BROKEN {}: {} (first at {:.3} s, {} steps)",
            b.unit, b.what, b.first_s, b.steps
        );
    }
    if let Some(why) = &run.stopped {
        println!("  STOPPED {why}");
    }
    println!(
        "  digest {:#018x}  {}",
        run.recorder.digest(),
        if run.passed() { "pass" } else { "FAIL" }
    );
}

/// `aluda verify MODEL`.
pub fn verify(path: &Path, use_solver: bool, seconds: u32) -> ExitCode {
    let loaded = match load(path) {
        Ok(loaded) => loaded,
        Err(code) => return code,
    };
    let Some(system) = &loaded.checked.system else {
        eprintln!("error: {} has no `equations` to verify", path.display());
        return ExitCode::FAILURE;
    };
    let solver = use_solver
        .then(|| Program::find(Duration::from_secs(seconds.into())))
        .flatten();
    match &solver {
        Some(s) => println!("using {}", s.name()),
        None if use_solver => println!(
            "no SMT solver found (z3 or cvc5 on the search path, or {SOLVER_VARIABLE}): \
             interval bounds only"
        ),
        None => {}
    }
    let solver = solver.as_ref().map(|s| s as &dyn Solve);
    let report = aluda_verify::verify(system, &loaded.model, solver, print_finding);
    let open = report.open().len();
    println!(
        "{}: {} of {} settled",
        path.display(),
        report.findings.len() - open,
        report.findings.len()
    );
    if report.passed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn print_finding(f: &Finding) {
    let (word, detail) = match &f.verdict {
        Verdict::Proved { by } => ("proved ", format!("({by})")),
        Verdict::ProvedExact { by } => ("proved*", format!("({by}; rounding not covered)")),
        Verdict::Fails(e) => ("BROKEN ", format!("by {}", describe_example(e))),
        Verdict::MayFail(e) => (
            "open   ",
            format!(
                "could break from {}; no run to that state was found, so an invariant may rule it out",
                describe_example(e)
            ),
        ),
        Verdict::Checked(how) => ("watched", format!("({how})")),
        Verdict::Unknown(why) => ("open   ", why.clone()),
    };
    println!("{word} {}: {} {detail}", f.component, f.what);
}

/// A number as people write it: very large and very small ones by powers.
fn short(v: f64) -> String {
    let size = v.abs();
    if size != 0.0 && !(1e-4..1e7).contains(&size) {
        format!("{v:e}")
    } else {
        format!("{v}")
    }
}

fn describe_example(e: &Example) -> String {
    let values: Vec<String> = e
        .values
        .iter()
        .map(|(n, v)| format!("{n} = {}", short(*v)))
        .collect();
    let when = match e.after_steps {
        0 => String::new(),
        1 => ", after 1 step".to_owned(),
        n => format!(", after {n} steps"),
    };
    if values.is_empty() {
        format!("every input{when}")
    } else {
        format!("{}{when}", values.join(", "))
    }
}

/// The sweep of a model written in equations. Cells that fail do not fail
/// the command: a sweep explores what the model can take.
pub fn sweep(
    loaded: &Loaded,
    system: &System,
    sweep: &aluda_model::Sweep,
    config: &aluda_sim::sweep::SweepConfig,
) -> ExitCode {
    let Some(base) = system.case(&sweep.scenario) else {
        eprintln!(
            "error: {} has no scenario `{}`",
            loaded.model.name, sweep.scenario
        );
        return ExitCode::FAILURE;
    };
    let cells = system::sweep_cases(system, &sweep.name, base, config);
    println!(
        "sweep {} ({} cells, scenario {})",
        sweep.name,
        cells.len(),
        sweep.scenario
    );
    let mut passed = 0;
    for (case, values) in &cells {
        let run = system::run(system, case);
        passed += usize::from(run.passed());
        let params: Vec<String> = values.iter().map(|(p, v)| format!("{p}={v:.6}")).collect();
        println!(
            "{:<24} {} {:#018x}  {}",
            run.scenario,
            params.join(" "),
            run.recorder.digest(),
            if run.passed() { "pass" } else { "FAIL" }
        );
    }
    println!("{passed} of {} cells pass", cells.len());
    ExitCode::SUCCESS
}
