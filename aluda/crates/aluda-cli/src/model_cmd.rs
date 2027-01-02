//! The commands that work on a model file: `check`, `sim`, `verify`,
//! `build`, `deploy` and the sweeps of a model written in equations.

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use aluda_ir::Checked;
use aluda_ir::system::{Case, System};
use aluda_lower::Image;
use aluda_model::{Diag, Model, Severity};
use aluda_sil::component::run_component;
use aluda_sim::system::SystemRun;
use aluda_sim::{adapt, robot, system};
use aluda_verify::solver::{Program, SOLVER_VARIABLE, Solve};
use aluda_verify::{Example, Finding, Report, Verdict};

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

/// `aluda sim MODEL [--scenario NAME] [--sil]`: one scenario, or all of
/// them, and with `sil` the payload of every component that has one beside
/// its simulation.
pub fn sim(path: &Path, scenario: Option<&str>, sil: bool) -> ExitCode {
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
            if sil {
                let names = deployable(system);
                passed &= names.iter().all(|name| same_as_payload(system, case, name));
            }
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

/// The components a node can run.
fn deployable(system: &System) -> Vec<&str> {
    let sampled = system.units.iter().filter(|u| u.every_ms.is_some());
    sampled.map(|u| u.name.as_str()).collect()
}

/// Runs a component's payload beside a scenario and says how it went.
fn same_as_payload(system: &System, case: &Case, name: &str) -> bool {
    match run_component(system, case, name) {
        Ok(run) => {
            println!(
                "  same   {name}: its payload gave the same bits at all {} samples ({} bytes, at \
                 most {} fuel a call)",
                run.samples,
                run.image.wasm.len(),
                run.max_fuel
            );
            true
        }
        Err(e) => {
            println!("  DIFFER {name}: {e}");
            false
        }
    }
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
    let report = prove(path, &loaded.model, system, use_solver, seconds);
    if report.passed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn prove(path: &Path, model: &Model, system: &System, use_solver: bool, seconds: u32) -> Report {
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
    let report = aluda_verify::verify(system, model, solver, print_finding);
    let open = report.open().len();
    println!(
        "{}: {} of {} settled",
        path.display(),
        report.findings.len() - open,
        report.findings.len()
    );
    report
}

/// `aluda build MODEL`: the images of one component, or of all that a node
/// can run, each in a directory of its name.
pub fn build(path: &Path, component: Option<&str>, output: &Path) -> ExitCode {
    let loaded = match load(path) {
        Ok(loaded) => loaded,
        Err(code) => return code,
    };
    let Some(system) = &loaded.checked.system else {
        eprintln!("error: {} has no `equations` to build", path.display());
        return ExitCode::FAILURE;
    };
    let names = component.map_or_else(|| deployable(system), |name| vec![name]);
    if names.is_empty() {
        eprintln!(
            "error: {} has no component with a `sample_ms`, so nothing in it runs on a node",
            path.display()
        );
        return ExitCode::FAILURE;
    }
    for name in names {
        if let Err(code) = image_of(system, name).and_then(|image| write_image(&image, output)) {
            return code;
        }
    }
    ExitCode::SUCCESS
}

/// The image of a component with the model's own parameter values.
fn image_of(system: &System, name: &str) -> Result<Image, ExitCode> {
    let params = system.unit(name).map(|u| u.param_values());
    aluda_lower::lower(system, name, &params.unwrap_or_default()).map_err(|e| {
        eprintln!("error: {e}");
        let names = deployable(system).join(", ");
        eprintln!("a node can run: {names}");
        ExitCode::FAILURE
    })
}

/// Writes an image, its binding and its manifest, and says where.
fn write_image(image: &Image, output: &Path) -> Result<(), ExitCode> {
    let dir = output.join(&image.component);
    let manifest = image.manifest();
    let files: [(&str, &[u8]); 3] = [
        ("payload.wasm", &image.wasm),
        ("binding.bin", &image.binding),
        ("manifest.json", manifest.as_bytes()),
    ];
    let written = std::fs::create_dir_all(&dir).and_then(|()| {
        files
            .iter()
            .try_for_each(|(name, bytes)| std::fs::write(dir.join(name), bytes))
    });
    written.map_err(|err| {
        eprintln!("error: cannot write {}: {err}", dir.display());
        ExitCode::FAILURE
    })?;
    println!(
        "{:<16} sha256={} size={} bytes -> {}",
        image.component,
        image.sha256_hex(),
        image.wasm.len(),
        dir.join("payload.wasm").display()
    );
    Ok(())
}

/// Everything that has to hold before a component goes to a node: every
/// scenario meets its checks, the payload computes what the simulation
/// did, and no proof found a way to break the model. What the proofs leave
/// open is shown and does not stop the deploy.
#[cfg(feature = "deploy")]
fn fit_to_deploy(path: &Path, loaded: &Loaded, system: &System, name: &str) -> bool {
    let mut fit = true;
    for case in &system.cases {
        let run = system::run(system, case);
        let passed = run.passed() && same_as_payload(system, case, name);
        if !run.passed() {
            print_run(system, &run);
        }
        println!(
            "scenario {} {}",
            case.name,
            if passed { "pass" } else { "FAIL" }
        );
        fit &= passed;
    }
    let report = prove(path, &loaded.model, system, true, 10);
    fit && !report.fails()
}

/// `aluda deploy MODEL --component NAME`: validate, build, and deploy the
/// signed image to one node.
#[cfg(feature = "deploy")]
pub fn deploy(
    path: &Path,
    component: &str,
    target: aluda_hil::component::Target,
    signer: aluda_hil::ctl::Signer,
) -> ExitCode {
    let loaded = match load(path) {
        Ok(loaded) => loaded,
        Err(code) => return code,
    };
    let Some(system) = &loaded.checked.system else {
        eprintln!("error: {} has no `equations` to deploy", path.display());
        return ExitCode::FAILURE;
    };
    let image = match image_of(system, component) {
        Ok(image) => image,
        Err(code) => return code,
    };
    if !fit_to_deploy(path, &loaded, system, component) {
        eprintln!("error: not deployed: the model does not hold what it promises (above)");
        return ExitCode::FAILURE;
    }
    let output = Path::new("target/aluda-payloads").join(&system.name);
    if let Err(code) = write_image(&image, &output) {
        return code;
    }
    let opts = aluda_hil::ComponentDeploy {
        target,
        signer,
        wasm: output.join(component).join("payload.wasm"),
        sha256: image.sha256_hex(),
        keys: image
            .keys()
            .iter()
            .map(|(channel, key)| ((*channel).to_owned(), (*key).to_owned()))
            .collect(),
    };
    match aluda_hil::deploy_component(&opts, &mut |line| println!("{line}")) {
        Ok(d) => {
            println!("{component} runs on node {}", d.info.node_id);
            for (channel, key) in &opts.keys {
                println!("  {channel:<24} {key}");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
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
