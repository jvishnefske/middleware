//! `aluda` — model-based development CLI.
//!
//! Subcommands: `check` (parse a model and report diagnostics), `reqs`
//! (validate a requirements-traceability document, see `aluda-reqs`), `sim`
//! (run one robot reference scenario), `batch` (run all reference
//! scenarios with a determinism self-check; `--sil` runs them through
//! the `aluda-sil` harness with the real payload.wasm in the loop),
//! `sweep` (run every cell of a named `[[sweeps]]` batch from a model
//! file — PDR 2b), `build` (generate and build the three reference wasm
//! payload images with `aluda-codegen-wasm`), `template` (build only the
//! template image, the one compiled artifact the browser app patches),
//! `deploy` (send a signed
//! payload to a board on a USB serial cable with `--port`, or to a *remote*
//! `mw-posix-node` through a mutual-TLS mesh router with `--node`, run a
//! reference scenario against it and write an evidence record — the
//! `deploy` feature, on by default). The mesh form takes one node or a
//! **fleet**: repeat `--node`, or pass a comma-separated list, and confirm
//! the member count with `--confirm-nodes N`; each member gets the same
//! signed image through the same verb sequence and leaves its own evidence
//! record, with a roll-up naming every member (`aluda_hil::fleet`).
//!
//! Rung C4 (processor in the loop) is **not** a subcommand here: the
//! interpreter under `wasm-host` is a property of the build, so it is its
//! own binary in its own workspace, `crates/aluda-pil` (`aluda-pil
//! --help`).
//!
//! `deploy` is behind a cargo feature because it is the one subcommand
//! that pulls the Zenoh stack (tokio, rustls, quinn) into this binary
//! through `aluda-hil`. It is **on by default** so that the documented
//! `aluda deploy` works out of the box and so the repository's gates —
//! tests, clippy `-D warnings`, rustfmt — cover it without a special
//! invocation; `--no-default-features` gives the small deterministic tool
//! that `docs/middleware-pin.md`'s build-dependency policy describes, and
//! CI checks that configuration still compiles.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "aluda", version, about = "aluda model-based development")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Parse a model file and print diagnostics.
    Check {
        /// Path to the model file (TOML).
        model: std::path::PathBuf,
    },
    /// Validate a requirements document (elements, relations,
    /// requirements and trace links, as JSON) and print its findings.
    ///
    /// Exit status 0 when there are no errors, 1 when there are (or, with
    /// --strict, when there are warnings), 2 when the document cannot be
    /// read or loaded. The path must resolve inside the current directory.
    Reqs {
        /// Path to the document, in or below the current directory.
        path: std::path::PathBuf,
        /// Fail on warnings too, not just errors. A model under design
        /// normally has warnings, so this is off by default.
        #[arg(long)]
        strict: bool,
    },
    /// Run one robot reference scenario and print its report.
    Sim {
        /// Scenario name (see `aluda batch` for the full list).
        #[arg(long)]
        scenario: String,
    },
    /// Run every reference scenario and print a metric table.
    Batch {
        /// Run through the SIL harness: the built payload.wasm images in
        /// the loop (rung C3 bit-checked per tick), with a fuel column.
        #[arg(long)]
        sil: bool,
    },
    /// Run every cell of a named [[sweeps]] batch and print a cell table
    /// plus a min/mean/max summary (PDR 2b).
    ///
    /// Unconverged cells do NOT fail the exit code: sweeps explore the
    /// envelope, including cells expected to miss the goal. The exit code
    /// is nonzero only for model errors, an unknown sweep name, --seed on
    /// a grid sweep, or a determinism self-check failure.
    Sweep {
        /// Path to the model file (TOML) declaring the [[sweeps]].
        model: std::path::PathBuf,
        /// Sweep name (a [[sweeps]] entry of the model).
        #[arg(long)]
        name: String,
        /// Override the model's LCG seed (monte_carlo sweeps only;
        /// refused for grid sweeps, whose cells are fixed by their axes).
        #[arg(long)]
        seed: Option<u32>,
    },
    /// Build the three reference wasm payload images (default, wmax4,
    /// kw1), each with payload.wasm, binding.bin and manifest.json.
    Build {
        /// Output directory (one subdirectory per parameter set).
        #[arg(short, long, default_value = "target/aluda-payloads")]
        output: std::path::PathBuf,
    },
    /// Build only the template image, the one compiled artifact every
    /// deployable image is patched from.
    ///
    /// This is what the browser app ships: with the template beside the
    /// page, `aluda-app`'s Deploy pane produces an image for any
    /// parameter set with no compiler, by rewriting the template's
    /// 56-byte parameter block (`aluda_payload_image::patch`). The
    /// native build driver patches the same template with the same
    /// function, which is why the two paths agree byte for byte.
    Template {
        /// Where to write `payload-template.wasm`.
        #[arg(short, long, default_value = "target/aluda-payloads")]
        output: std::path::PathBuf,
    },
    /// Deploy a signed payload to a node, run a reference scenario against
    /// it and write an evidence record. Two forms:
    ///
    ///   aluda deploy --port <TTY>
    ///       a board on a USB serial cable. Five steps, each reported as it
    ///       completes: reach the board, pin the key, bind + upload +
    ///       start, run the scenario over the cable, judge. In
    ///       ../middleware, `just discover usb` names the port.
    ///
    ///   aluda deploy --node <ID> --creds <DIR> [--router <LOCATOR>]
    ///       a remote node through a mutual-TLS mesh router (rung C6), or a
    ///       fleet: repeat --node (or a comma-separated list) and confirm
    ///       the count with --confirm-nodes N. No
    ///       address is built in: --router defaults to $MW_ZENOH_ROUTER.
    ///       The node must already have pinned the key — claiming is out of
    ///       band by design (docs/fleet-rung.md §4), which is what the
    ///       --port form does over the cable.
    ///
    /// aluda never signs; mwctl does, with the signer named once for it:
    ///
    ///   export MW_SIGNER=pkcs11:<LABEL>     (or a key file path; or
    ///                                        signer = "..." in ~/.config/mwctl/config.toml)
    ///   mwctl signer                        the signer in effect and its public key
    ///
    /// With no --key and no --pkcs11 a deploy runs `mwctl signer` first and
    /// stops, before reaching the node, if there is none. --key <KEYFILE>
    /// or --pkcs11 <LABEL> overrides it for one deploy.
    #[cfg(feature = "deploy")]
    #[command(verbatim_doc_comment)]
    Deploy {
        /// A board's serial port (`/dev/ttyUSB1`): deploy over the cable.
        /// Not with --node, --confirm-nodes, --router or --creds.
        #[arg(long, conflicts_with_all = ["node", "confirm_nodes", "router", "creds"])]
        port: Option<std::path::PathBuf>,
        /// A node id: 16 lowercase hex digits, as `mwctl info` reports it
        /// and as its certificate CN names it. Never defaulted.
        ///
        /// Repeat it, or pass a comma-separated list, to deploy to a
        /// fleet; a fleet then needs --confirm-nodes. The selection is an
        /// explicit list because nothing this tool can call enumerates the
        /// enrolled nodes (docs/fleet-rung.md §12.1).
        #[arg(long)]
        node: Vec<String>,
        /// Confirm a fleet deploy by naming how many nodes it has.
        ///
        /// Required for more than one node, and the count rather than a
        /// bare --yes so that editing the node list invalidates a stale
        /// confirmation. Passing it for a single node also takes the fleet
        /// path, which writes the per-member roll-up.
        #[arg(long)]
        confirm_nodes: Option<usize>,
        /// The mesh router, a `tls/host:port` locator. Defaults to
        /// $MW_ZENOH_ROUTER.
        #[arg(long)]
        router: Option<String>,
        /// The mesh identity directory: `ca`, `cert` (leaf then issuing
        /// CA) and `key`, PEM.
        #[arg(long)]
        creds: Option<std::path::PathBuf>,
        /// Sign with this payload signing key file (`mwctl key new`) instead
        /// of mwctl's default signer. NOT the mesh identity key. With
        /// --port, created if it does not exist and the board is unclaimed.
        #[arg(long, value_name = "KEYFILE")]
        key: Option<std::path::PathBuf>,
        /// Sign with this key in a PKCS#11 token instead of mwctl's default
        /// signer. Not with --key.
        #[arg(long, value_name = "LABEL", conflicts_with = "key")]
        pkcs11: Option<String>,
        /// Reference scenario to run against the node.
        #[arg(long, default_value = "tc1_nominal")]
        scenario: String,
        /// A prebuilt `aluda build -o` root; omitted, the images are
        /// built.
        #[arg(long)]
        images: Option<std::path::PathBuf>,
        /// Where to write the evidence record, beyond the standard
        /// `target/aluda-hil/evidence-<rung>-<tc>.json`.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
}

/// What `aluda deploy` says when its arguments name neither form, or half
/// of one: both forms, and where each value comes from.
#[cfg(feature = "deploy")]
const DEPLOY_FORMS: &str = "\
aluda deploy takes one of two forms:

  a board on a USB serial cable (reach, pin the key, upload, run, judge):
      aluda deploy --port <TTY> [--key <KEYFILE> | --pkcs11 <LABEL>]
    <TTY>      the board's serial port; at the repository root, `just discover usb` names it

  a remote node through the mesh router (rung C6):
      aluda deploy --node <ID> --creds <DIR> [--key <KEYFILE> | --pkcs11 <LABEL>] \
[--router tls/<host>:<port>]
    <ID>       the node's 16 hex digits, as `mwctl info` prints them; repeat --node
               (or list them, comma-separated) for a fleet, with --confirm-nodes <N>
    <DIR>      the mesh identity directory (ca, cert, key) from `mwctl enroll`
    --router   defaults to $MW_ZENOH_ROUTER

  the payload signer is mwctl's, named once:
      export MW_SIGNER=pkcs11:<LABEL>   (or a key file; or signer = \"...\" in ~/.config/mwctl/config.toml)
      mwctl signer                      shows the signer in effect and its public key
    --key <KEYFILE>   sign with this key file instead; with --port, made if it does not exist
    --pkcs11 <LABEL>  sign with this token key instead";

/// Which node `aluda deploy` was pointed at.
#[cfg(feature = "deploy")]
#[derive(Debug)]
enum DeployTarget {
    Board(aluda_hil::SerialDeploy),
    Remote(RemoteTarget),
}

/// The mesh form: one deploy template and the node selection it goes to.
/// The selection is validated and confirmed by [`cmd_deploy_selection`].
#[cfg(feature = "deploy")]
#[derive(Debug)]
struct RemoteTarget {
    /// Everything but the node id, which the selection fills in.
    template: aluda_hil::RemoteDeploy,
    /// `--node`, as given (repeated and/or comma-separated).
    nodes: Vec<String>,
    /// `--confirm-nodes`.
    confirm_nodes: Option<usize>,
}

/// The parsed `deploy` arguments, before they are checked against the two
/// forms.
#[cfg(feature = "deploy")]
struct DeployArgs {
    port: Option<std::path::PathBuf>,
    node: Vec<String>,
    confirm_nodes: Option<usize>,
    router: Option<String>,
    creds: Option<std::path::PathBuf>,
    key: Option<std::path::PathBuf>,
    pkcs11: Option<String>,
    scenario: String,
    images: Option<std::path::PathBuf>,
    out: Option<std::path::PathBuf>,
}

/// Resolves the arguments into one of the two forms, or says what is
/// missing and shows both ([`DEPLOY_FORMS`]). `env_router` is
/// `$MW_ZENOH_ROUTER`, passed in so this stays a pure function.
#[cfg(feature = "deploy")]
fn deploy_target(a: DeployArgs, env_router: Option<String>) -> Result<DeployTarget, String> {
    let missing = |what: &str| format!("error: {what}\n\n{DEPLOY_FORMS}");
    // Neither flag is the common case: mwctl's own default signer.
    let signer = match (a.key, a.pkcs11) {
        (Some(key), None) => aluda_hil::ctl::Signer::KeyFile(key),
        (None, Some(label)) => aluda_hil::ctl::Signer::Pkcs11(label),
        (None, None) => aluda_hil::ctl::Signer::MwctlDefault,
        // clap refuses this first; kept so the function is total.
        (Some(_), Some(_)) => {
            return Err(missing(
                "--key and --pkcs11 name two signers; pass one, or neither for mwctl's",
            ));
        }
    };
    if let Some(port) = a.port {
        return Ok(DeployTarget::Board(aluda_hil::SerialDeploy {
            port,
            signer,
            scenario: a.scenario,
            images: a.images,
            evidence_out: a.out,
        }));
    }
    match (a.node.is_empty(), a.creds) {
        (false, Some(creds)) => match a.router.or(env_router) {
            // One template, whatever the member count: the fleet path
            // changes the node id and the evidence tag and nothing else
            // (`aluda_hil::fleet`).
            Some(router) => Ok(DeployTarget::Remote(RemoteTarget {
                template: aluda_hil::RemoteDeploy {
                    node_id: String::new(),
                    router,
                    creds,
                    signer,
                    scenario: a.scenario,
                    images: a.images,
                    evidence_out: a.out,
                    evidence_tag: None,
                },
                nodes: a.node,
                confirm_nodes: a.confirm_nodes,
            })),
            None => Err(
                "error: no router: pass --router tls/<host>:<port> or set MW_ZENOH_ROUTER"
                    .to_owned(),
            ),
        },
        (true, None) => Err(missing("neither --port <TTY> nor --node <ID>")),
        (false, None) => Err(missing("--node needs --creds <DIR>")),
        (true, Some(_)) => Err(missing("--creds needs --node <ID>")),
    }
}

fn main() -> ExitCode {
    match Cli::parse().cmd {
        Cmd::Check { model } => cmd_check(&model),
        Cmd::Reqs { path, strict } => cmd_reqs(&path, strict),
        Cmd::Sim { scenario } => cmd_sim(&scenario),
        Cmd::Batch { sil: false } => cmd_batch(),
        Cmd::Batch { sil: true } => cmd_batch_sil(),
        Cmd::Sweep { model, name, seed } => cmd_sweep(&model, &name, seed),
        Cmd::Build { output } => cmd_build(&output),
        Cmd::Template { output } => cmd_template(&output),
        #[cfg(feature = "deploy")]
        Cmd::Deploy {
            port,
            node,
            confirm_nodes,
            router,
            creds,
            key,
            pkcs11,
            scenario,
            images,
            out,
        } => {
            let args = DeployArgs {
                port,
                node,
                confirm_nodes,
                router,
                creds,
                key,
                pkcs11,
                scenario,
                images,
                out,
            };
            match deploy_target(args, router_from(None)) {
                Ok(DeployTarget::Board(opts)) => cmd_deploy_board(&opts),
                Ok(DeployTarget::Remote(r)) => {
                    cmd_deploy_selection(&r.nodes, r.confirm_nodes, r.template)
                }
                Err(msg) => {
                    eprintln!("{msg}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn cmd_reqs(path: &std::path::Path, strict: bool) -> ExitCode {
    let root = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("error: cannot read the current directory: {err}");
            return ExitCode::from(2);
        }
    };
    let report = aluda_reqs::run(path, &root, strict);
    print!("{}", report.stdout);
    eprint!("{}", report.stderr);
    ExitCode::from(report.code)
}

fn cmd_check(path: &std::path::Path) -> ExitCode {
    let src = match std::fs::read_to_string(path) {
        Ok(src) => src,
        Err(err) => {
            eprintln!("error: cannot read {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
    };
    // `parse_with_diags`, not `parse`: the convenience wrapper drops
    // warning-only diagnostics, and `check` must surface every diagnostic
    // (PDR 2a -- "ok" must mean no findings, not merely no errors).
    let (_model, diags) = aluda_model::parse_with_diags(&src);
    if diags.is_empty() {
        println!("{}: ok", path.display());
        ExitCode::SUCCESS
    } else {
        let mut errors = 0usize;
        let mut warnings = 0usize;
        for diag in &diags {
            let severity = match diag.severity {
                aluda_model::Severity::Error => {
                    errors += 1;
                    "error"
                }
                aluda_model::Severity::Warning => {
                    warnings += 1;
                    "warning"
                }
            };
            match &diag.span {
                Some(span) => println!(
                    "{severity}[{}] bytes {}..{}: {}",
                    diag.code, span.start, span.end, diag.msg
                ),
                None => println!("{severity}[{}]: {}", diag.code, diag.msg),
            }
        }
        println!(
            "{}: {errors} error(s), {warnings} warning(s)",
            path.display()
        );
        if errors > 0 {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        }
    }
}

fn print_report(report: &aluda_sim::RunReport) {
    let within = report
        .time_to_within_2cm_s
        .map_or_else(|| "never".to_owned(), |t| format!("{t:.3}"));
    println!("scenario             : {}", report.scenario);
    println!("final_error_m        : {:.6}", report.final_error_m);
    println!("time_to_within_2cm_s : {within}");
    println!("path_length_m        : {:.6}", report.path_length_m);
    println!("n_lim                : {}", report.n_lim);
    println!("wheel_limit_time_s   : {:.6}", report.wheel_limit_time_s);
    println!("final_heading_rad    : {:.6}", report.final_heading_rad);
    println!("min_distance_m       : {:.6}", report.min_distance_m);
    println!("digest               : {:#018x}", report.digest);
}

fn cmd_sim(name: &str) -> ExitCode {
    let scenarios = aluda_sim::robot::reference_scenarios();
    let Some(scenario) = scenarios.iter().find(|s| s.name == name) else {
        eprintln!("error: no reference scenario named {name:?}; available:");
        for s in &scenarios {
            eprintln!("  {}", s.name);
        }
        return ExitCode::FAILURE;
    };
    let (report, _recorder) = aluda_sim::robot::run_scenario(scenario);
    print_report(&report);
    ExitCode::SUCCESS
}

fn cmd_batch() -> ExitCode {
    let scenarios = aluda_sim::robot::reference_scenarios();
    if scenarios.is_empty() {
        eprintln!("error: no reference scenarios registered");
        return ExitCode::FAILURE;
    }
    println!(
        "{:<24} {:>14} {:>10} {:>12} {:>6} {:>8} {:>12} {:>12} {:>18} {:>5}",
        "scenario",
        "final_err_m",
        "t_2cm_s",
        "path_m",
        "n_lim",
        "wlim_s",
        "heading",
        "min_dist",
        "digest",
        "det"
    );
    let mut nondeterministic = 0usize;
    for scenario in &scenarios {
        let (report, _) = aluda_sim::robot::run_scenario(scenario);
        // Cheap determinism self-check: a second run must reproduce the digest.
        let (rerun, _) = aluda_sim::robot::run_scenario(scenario);
        let deterministic = rerun.digest == report.digest;
        if !deterministic {
            nondeterministic += 1;
        }
        let within = report
            .time_to_within_2cm_s
            .map_or_else(|| "never".to_owned(), |t| format!("{t:.3}"));
        println!(
            "{:<24} {:>14.6} {:>10} {:>12.6} {:>6} {:>8.2} {:>12.6} {:>12.6} {:#018x} {:>5}",
            report.scenario,
            report.final_error_m,
            within,
            report.path_length_m,
            report.n_lim,
            report.wheel_limit_time_s,
            report.final_heading_rad,
            report.min_distance_m,
            report.digest,
            if deterministic { "ok" } else { "FAIL" }
        );
    }
    if nondeterministic > 0 {
        eprintln!("error: {nondeterministic} scenario(s) produced differing digests on re-run");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// `aluda batch --sil`: the same table as `batch`, but every scenario
/// runs through `aluda_sil::run_scenario_sil` with the matching payload
/// image in the loop, plus a fuel column (`max_call`, RL-019) and the
/// same determinism re-run check. Images come from `ALUDA_SIL_WASM` or
/// are built into `target/aluda-payloads`.
fn cmd_batch_sil() -> ExitCode {
    let root = match aluda_sil::ensure_images(std::path::Path::new("target/aluda-payloads")) {
        Ok(root) => root,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let scenarios = aluda_sim::robot::reference_scenarios();
    println!(
        "{:<24} {:>14} {:>10} {:>12} {:>6} {:>8} {:>12} {:>12} {:>18} {:>9} {:>5}",
        "scenario",
        "final_err_m",
        "t_2cm_s",
        "path_m",
        "n_lim",
        "wlim_s",
        "heading",
        "min_dist",
        "digest",
        "fuel_max",
        "det"
    );
    let mut nondeterministic = 0usize;
    for scenario in &scenarios {
        let run = |label: &str| -> Option<aluda_sil::SilRun> {
            let dir = match aluda_sil::image_dir_for(&root, scenario) {
                Ok(dir) => dir,
                Err(err) => {
                    eprintln!("error: {}: {err}", scenario.name);
                    return None;
                }
            };
            match aluda_sil::run_scenario_sil(scenario, &dir) {
                Ok(run) => Some(run),
                Err(err) => {
                    eprintln!("error: {} ({label}): {err}", scenario.name);
                    None
                }
            }
        };
        let Some(run1) = run("first run") else {
            return ExitCode::FAILURE;
        };
        // Determinism self-check: a second SIL run must reproduce the digest.
        let Some(rerun) = run("re-run") else {
            return ExitCode::FAILURE;
        };
        let deterministic = rerun.report.digest == run1.report.digest;
        if !deterministic {
            nondeterministic += 1;
        }
        let report = &run1.report;
        let within = report
            .time_to_within_2cm_s
            .map_or_else(|| "never".to_owned(), |t| format!("{t:.3}"));
        println!(
            "{:<24} {:>14.6} {:>10} {:>12.6} {:>6} {:>8.2} {:>12.6} {:>12.6} {:#018x} {:>9} {:>5}",
            report.scenario,
            report.final_error_m,
            within,
            report.path_length_m,
            report.n_lim,
            report.wheel_limit_time_s,
            report.final_heading_rad,
            report.min_distance_m,
            report.digest,
            run1.fuel.max_call,
            if deterministic { "ok" } else { "FAIL" }
        );
    }
    if nondeterministic > 0 {
        eprintln!("error: {nondeterministic} scenario(s) produced differing digests on re-run");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Adapt a parsed model scenario into the simulator's scenario shape.
///
/// The layering is deliberate (see `aluda_sim::sweep`): `aluda-sim` takes
/// plain data and never depends on `aluda-model`, so each surface adapts.
fn sim_scenario(s: &aluda_model::Scenario) -> aluda_sim::Scenario {
    aluda_sim::Scenario {
        name: s.name.clone(),
        t_end_s: s.t_end_s,
        goal: s.goal,
        overrides: s
            .overrides
            .iter()
            .map(|o| (o.path.clone(), o.value))
            .collect(),
    }
}

/// Adapt a parsed `[[sweeps]]` entry into the simulator's plain-data
/// [`aluda_sim::sweep::SweepConfig`], applying the optional `--seed`
/// override (monte_carlo only — a grid's cells are fixed by its axes, so
/// a seed there would silently do nothing; refuse it instead).
///
/// The form mismatches rejected here (`values` axis on a monte_carlo
/// sweep and vice versa, missing `runs`/`seed`) are already parse errors
/// upstream, so on a successfully parsed model they are unreachable; they
/// are still reported rather than panicking (workspace denies panics).
fn sweep_config(
    sweep: &aluda_model::Sweep,
    seed_override: Option<u32>,
) -> Result<aluda_sim::sweep::SweepConfig, String> {
    use aluda_sim::sweep::{GridAxis, McAxis, SweepConfig};
    match sweep.mode {
        aluda_model::SweepMode::Grid => {
            if seed_override.is_some() {
                return Err(format!(
                    "--seed only applies to monte_carlo sweeps; `{}` is a grid sweep \
                     (its cells are fixed by the axes)",
                    sweep.name
                ));
            }
            let mut axes = Vec::with_capacity(sweep.axes.len());
            for axis in &sweep.axes {
                match &axis.spec {
                    aluda_model::AxisSpec::Values(values) => axes.push(GridAxis {
                        param: axis.param.clone(),
                        values: values.clone(),
                    }),
                    aluda_model::AxisSpec::Range { .. } => {
                        return Err(format!(
                            "grid sweep `{}` has a range axis `{}`",
                            sweep.name, axis.param
                        ));
                    }
                }
            }
            Ok(SweepConfig::Grid(axes))
        }
        aluda_model::SweepMode::MonteCarlo => {
            let mut axes = Vec::with_capacity(sweep.axes.len());
            for axis in &sweep.axes {
                match axis.spec {
                    aluda_model::AxisSpec::Range { min, max } => axes.push(McAxis {
                        param: axis.param.clone(),
                        min,
                        max,
                    }),
                    aluda_model::AxisSpec::Values(_) => {
                        return Err(format!(
                            "monte_carlo sweep `{}` has a values axis `{}`",
                            sweep.name, axis.param
                        ));
                    }
                }
            }
            let (Some(runs), Some(seed)) = (sweep.runs, sweep.seed) else {
                return Err(format!(
                    "monte_carlo sweep `{}` is missing runs/seed",
                    sweep.name
                ));
            };
            Ok(SweepConfig::MonteCarlo {
                axes,
                runs: runs as usize,
                seed: seed_override.unwrap_or(seed),
            })
        }
    }
}

/// `aluda sweep <model> --name <sweep> [--seed N]`: run every cell of the
/// named sweep and print a cell table plus a summary block.
///
/// Determinism self-check: re-running *every* cell (like `batch` does for
/// its four scenarios) would double the batch cost, which matters once
/// Monte-Carlo sweeps grow to hundreds of cells. Instead the first cell
/// and the worst cell (by `final_error_m`) are re-run and their digests
/// compared — the first cell pins the batch's entry conditions, the worst
/// cell is the one a user will act on, so it must be reproducible.
///
/// Unconverged cells do not affect the exit code (sweeps explore the
/// envelope); see the subcommand help.
fn cmd_sweep(path: &std::path::Path, name: &str, seed: Option<u32>) -> ExitCode {
    let src = match std::fs::read_to_string(path) {
        Ok(src) => src,
        Err(err) => {
            eprintln!("error: cannot read {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let model = match aluda_model::parse(&src) {
        Ok(model) => model,
        Err(diags) => {
            for diag in &diags {
                eprintln!("{:?}[{}]: {}", diag.severity, diag.code, diag.msg);
            }
            eprintln!(
                "error: {} has model errors; run `aluda check` for spans",
                path.display()
            );
            return ExitCode::FAILURE;
        }
    };
    let Some(sweep) = model.sweeps.iter().find(|s| s.name == name) else {
        eprintln!(
            "error: no sweep named {name:?} in {}; available:",
            path.display()
        );
        if model.sweeps.is_empty() {
            eprintln!("  (none — the model declares no [[sweeps]])");
        }
        for s in &model.sweeps {
            eprintln!("  {}", s.name);
        }
        return ExitCode::FAILURE;
    };
    let Some(base) = model.scenarios.iter().find(|s| s.name == sweep.scenario) else {
        // Unreachable on a parsed model (`sweep-unknown-scenario` is an error).
        eprintln!(
            "error: sweep `{name}` references unknown scenario `{}`",
            sweep.scenario
        );
        return ExitCode::FAILURE;
    };
    let config = match sweep_config(sweep, seed) {
        Ok(config) => config,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
    };

    let base = sim_scenario(base);
    let cells = aluda_sim::sweep::run_sweep(&sweep.name, &base, &config);
    let Some(summary) = aluda_sim::sweep::summarize(&cells) else {
        eprintln!("error: sweep `{name}` produced no cells");
        return ExitCode::FAILURE;
    };

    // Header: mode and, for monte_carlo, the effective seed — recorded
    // with the run so any cell can be reproduced later.
    match &config {
        aluda_sim::sweep::SweepConfig::Grid(_) => {
            println!(
                "sweep {name} (grid, {} cells, scenario {})",
                cells.len(),
                sweep.scenario
            );
        }
        aluda_sim::sweep::SweepConfig::MonteCarlo { seed, runs, .. } => {
            println!(
                "sweep {name} (monte_carlo, {runs} runs, seed {seed}, scenario {})",
                sweep.scenario
            );
        }
    }

    // Cell table. Axis columns are the sweep's axes in declaration order;
    // a cell's axis values are the LAST axes.len() overrides of the cell
    // (base scenario overrides come first).
    let axis_widths: Vec<usize> = sweep.axes.iter().map(|a| a.param.len().max(9)).collect();
    print!("{:<6}", "cell");
    for (axis, w) in sweep.axes.iter().zip(&axis_widths) {
        print!(" {:>w$}", axis.param, w = w);
    }
    println!(
        " {:>14} {:>10} {:>6} {:>18} {:>9}",
        "final_err_m", "t_2cm_s", "n_lim", "digest", "converged"
    );
    let n_axes = sweep.axes.len();
    for cell in &cells {
        print!("{:<6}", format!("#{}", cell.index));
        let axis_values = &cell.overrides[cell.overrides.len() - n_axes..];
        for ((_, v), w) in axis_values.iter().zip(&axis_widths) {
            print!(" {:>w$.6}", v, w = w);
        }
        let within = cell
            .report
            .time_to_within_2cm_s
            .map_or_else(|| "never".to_owned(), |t| format!("{t:.3}"));
        println!(
            " {:>14.6} {:>10} {:>6} {:#018x} {:>9}",
            cell.report.final_error_m,
            within,
            cell.report.n_lim,
            cell.report.digest,
            if cell.report.converged() { "yes" } else { "no" }
        );
    }

    // Summary block: per-metric min/mean/max, convergence count, worst
    // cell with its parameter values.
    println!("summary");
    let stat = |label: &str, s: aluda_sim::sweep::MetricStats| {
        println!(
            "  {label:<20} min {:>12.6}  mean {:>12.6}  max {:>12.6}",
            s.min, s.mean, s.max
        );
    };
    stat("final_error_m", summary.final_error_m);
    stat("path_length_m", summary.path_length_m);
    stat("wheel_limit_time_s", summary.wheel_limit_time_s);
    stat("final_heading_rad", summary.final_heading_rad);
    stat("min_distance_m", summary.min_distance_m);
    println!(
        "  {:<20} {}/{}",
        "converged",
        summary.n_converged,
        cells.len()
    );
    if let Some(worst) = cells.iter().find(|c| c.index == summary.worst_cell) {
        let params = worst.overrides[worst.overrides.len() - n_axes..]
            .iter()
            .map(|(p, v)| format!("{p}={v:.6}"))
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "  {:<20} #{} ({params}) final_error_m={:.6}",
            "worst cell", worst.index, worst.report.final_error_m
        );
    }

    // Determinism self-check: re-run the first and the worst cell only
    // (re-running every cell doubles the batch cost; see the fn docs).
    let scenarios = aluda_sim::sweep::cell_scenarios(&sweep.name, &base, &config);
    let mut recheck: Vec<usize> = vec![0, summary.worst_cell];
    recheck.dedup();
    let mut failures = 0usize;
    for &i in &recheck {
        let Some(s) = scenarios.get(i) else { continue };
        let Some(cell) = cells.get(i) else { continue };
        let (rerun, _) = aluda_sim::robot::run_scenario(s);
        if rerun.digest != cell.report.digest {
            eprintln!(
                "error: cell #{i} digest changed on re-run: {:#018x} != {:#018x}",
                rerun.digest, cell.report.digest
            );
            failures += 1;
        }
    }
    if failures > 0 {
        return ExitCode::FAILURE;
    }
    let rechecked = recheck
        .iter()
        .map(|i| format!("#{i}"))
        .collect::<Vec<_>>()
        .join(" and ");
    let noun = if recheck.len() == 1 { "cell" } else { "cells" };
    println!("  {:<20} ok (re-ran {noun} {rechecked})", "determinism");
    ExitCode::SUCCESS
}

/// `aluda deploy`. Returns FAILURE with the diagnosed cause on stderr.
///
/// Note on lints: `crates/aluda-cli/Cargo.toml` carries a bare
/// `[lints.rust] unsafe_code = "forbid"`, which **overrides** rather than
/// extends the workspace lint table, so clippy's `unwrap_used`,
/// `expect_used` and `panic` denials are not in force in this crate. This
/// function therefore does not rely on them: every fallible step is an
/// explicit match.
/// `--router`, else `$MW_ZENOH_ROUTER`, else `None`.
///
/// No address is built into this repository: a deployment site is named by
/// the environment or the flag, never by the source.
#[cfg(feature = "deploy")]
fn router_from(flag: Option<String>) -> Option<String> {
    flag.or_else(|| {
        std::env::var("MW_ZENOH_ROUTER")
            .ok()
            .filter(|v| !v.is_empty())
    })
}

/// Routes `aluda deploy` to the single-node or the fleet path.
///
/// `--confirm-nodes` is what chooses: present, the fleet path runs (and
/// writes the per-member roll-up) whatever the count; absent, a single
/// node takes the published single-node path and more than one is
/// refused, because a fleet deploy is not something to get by repeating a
/// flag.
#[cfg(feature = "deploy")]
fn cmd_deploy_selection(
    nodes: &[String],
    confirm_nodes: Option<usize>,
    template: aluda_hil::RemoteDeploy,
) -> ExitCode {
    let selection = match aluda_hil::Selection::parse(nodes) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    match (confirm_nodes, selection.len()) {
        (None, 1) => cmd_deploy(&aluda_hil::RemoteDeploy {
            node_id: selection.ids()[0].clone(),
            ..template
        }),
        (None, n) => {
            eprintln!(
                "error: {n} nodes selected but no --confirm-nodes {n}: a fleet deploy is \
                 confirmed by naming its member count, so that editing the node list \
                 invalidates a stale confirmation"
            );
            ExitCode::FAILURE
        }
        (Some(confirmed), _) => cmd_deploy_fleet(&selection, confirmed, template),
    }
}

/// `aluda deploy --node … --node … --confirm-nodes N`: one deploy of one
/// image to a selection of nodes, with each member's evidence back.
#[cfg(feature = "deploy")]
fn cmd_deploy_fleet(
    selection: &aluda_hil::Selection,
    confirmed: usize,
    template: aluda_hil::RemoteDeploy,
) -> ExitCode {
    let router = template.router.clone();
    let mut fleet = aluda_hil::RemoteFleet { template };
    let report = match aluda_hil::deploy_fleet(
        selection,
        aluda_hil::Confirmation::of(confirmed),
        &mut fleet,
    ) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    println!(
        "rung {} fleet deploy — {} to {} node(s) through {}",
        report.rung,
        report.scenario,
        selection.len(),
        router
    );
    println!(
        "{:<18} {:<18} {:>4} {:<66} verdict",
        "node (asked)", "node (reported)", "ABI", "digest confirmed by the node"
    );
    for m in &report.members {
        match &m.result {
            Ok(e) => println!(
                "{:<18} {:<18} {:>4} {:<66} {}",
                m.node_id,
                e.node_id_reported,
                e.abi_version,
                e.payload_sha256_confirmed
                    .clone()
                    .unwrap_or_else(|| "not served (MW_GATEWAY_SYS_ALLOW)".into()),
                if e.verdict_pass { "pass" } else { "FAIL" },
            ),
            Err(why) => println!(
                "{:<18} {:<18} {:>4} {:<66} NOT DEPLOYED",
                m.node_id,
                "-",
                "-",
                why.lines().next().unwrap_or(why)
            ),
        }
    }
    for m in report.failures() {
        if let Err(why) = &m.result {
            eprintln!("\n--- {} ---\n{why}", m.node_id);
        }
    }

    let path = aluda_hil::workspace_root().join("target/aluda-hil").join(
        aluda_hil::fleet::report_file_name(report.rung, &report.scenario),
    );
    match aluda_hil::evidence::write(&path, &report.to_json()) {
        Ok(()) => println!("\nfleet evidence: {}", path.display()),
        Err(err) => eprintln!("warning: fleet evidence not written: {err}"),
    }

    if report.pass() {
        println!("overall: PASS ({} of {})", selection.len(), selection.len());
        ExitCode::SUCCESS
    } else {
        println!(
            "overall: FAIL ({} of {} passed)",
            selection.len() - report.failures().len(),
            selection.len()
        );
        ExitCode::FAILURE
    }
}

#[cfg(feature = "deploy")]
fn cmd_deploy(opts: &aluda_hil::RemoteDeploy) -> ExitCode {
    match aluda_hil::deploy_remote(opts) {
        Ok(outcome) => {
            let whereabouts = format!("node {} through {}", opts.node_id, opts.router);
            print_outcome(&outcome, &whereabouts)
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

/// `aluda deploy --port`: a board on a serial cable, each step reported as
/// it completes (`aluda_hil::board`).
#[cfg(feature = "deploy")]
fn cmd_deploy_board(opts: &aluda_hil::SerialDeploy) -> ExitCode {
    let mut say = |line: &str| println!("{line}");
    match aluda_hil::deploy_serial(opts, &mut say) {
        Ok(outcome) => {
            let whereabouts = format!("the board on {}", opts.port.display());
            print_outcome(&outcome, &whereabouts)
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

/// The verdict table, the HIL-04 line and the evidence path of one deploy.
#[cfg(feature = "deploy")]
fn print_outcome(outcome: &aluda_hil::HilOutcome, whereabouts: &str) -> ExitCode {
    println!(
        "rung {} verdict — {} on {whereabouts} (image set {}, sha256 {})",
        outcome.rung, outcome.scenario, outcome.image.set, outcome.image.sha256
    );
    println!(
        "{:<22} {:>14} {:>14} {:>12} {:>10}  verdict",
        "metric", "golden", "measured", "delta", "tolerance"
    );
    let fmt_opt = |v: Option<f64>| v.map_or_else(|| "-".to_string(), |x| format!("{x:.6}"));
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
    let s = &outcome.run.stats;
    println!(
        "HIL-04: latency mean {:.3} ms p95 {:.3} ms max {:.3} ms; lateness max {:.3} ms; \
         period mean {:.3} ms; stale {}; wheels {}; malformed {}",
        s.latency.mean_ms,
        s.latency.p95_ms,
        s.latency.max_ms,
        s.lateness.max_ms,
        s.period.mean_ms,
        s.stale_ticks,
        s.wheels_received,
        s.malformed_wheels
    );
    println!("evidence: {}", outcome.evidence_paths[1].display());
    if outcome.verdict.pass {
        println!("overall: PASS");
        ExitCode::SUCCESS
    } else {
        println!("overall: FAIL");
        ExitCode::FAILURE
    }
}

/// `aluda template -o DIR`: compile the one template image.
///
/// Prints the path, size and SHA-256, and the offset of the parameter
/// block within it, so a page that fetches the image can be checked
/// against what was built.
fn cmd_template(output: &std::path::Path) -> ExitCode {
    match aluda_codegen_wasm::build_template(output) {
        Ok(t) => {
            println!(
                "template sha256={} size={} param_block=[{}..{}) -> {}",
                t.sha256,
                t.bytes.len(),
                t.param_offset,
                t.param_offset + aluda_payload_image::PARAM_BLOCK_LEN,
                t.wasm.display()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_build(output: &std::path::Path) -> ExitCode {
    match aluda_codegen_wasm::build_all(output) {
        Ok(sets) => {
            for set in &sets {
                println!(
                    "{:<8} sha256={} size={} bytes -> {}",
                    set.name,
                    set.wasm_sha256,
                    set.wasm_size,
                    set.wasm.display()
                );
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(all(test, feature = "deploy"))]
mod deploy_args {
    use super::*;
    use aluda_hil::ctl::Signer;

    fn target(argv: &[&str], env_router: Option<&str>) -> Result<DeployTarget, String> {
        let mut all = vec!["aluda", "deploy"];
        all.extend_from_slice(argv);
        let cli = Cli::try_parse_from(all).map_err(|e| e.to_string())?;
        match cli.cmd {
            Cmd::Deploy {
                port,
                node,
                confirm_nodes,
                router,
                creds,
                key,
                pkcs11,
                scenario,
                images,
                out,
            } => deploy_target(
                DeployArgs {
                    port,
                    node,
                    confirm_nodes,
                    router,
                    creds,
                    key,
                    pkcs11,
                    scenario,
                    images,
                    out,
                },
                env_router.map(str::to_owned),
            ),
            _ => Err("not deploy".to_owned()),
        }
    }

    /// AL-BRD-01. `--port` is the whole of the board form, and the mesh
    /// form is unchanged beside it.
    #[test]
    fn deploy_port_selects_the_board_form() {
        match target(&["--port", "/dev/ttyUSB1", "--key", "k"], None) {
            Ok(DeployTarget::Board(b)) => {
                assert_eq!(b.port, std::path::PathBuf::from("/dev/ttyUSB1"));
                assert_eq!(b.signer, Signer::KeyFile("k".into()));
                assert_eq!(b.scenario, "tc1_nominal");
            }
            other => panic!("not the board form: {other:?}"),
        }
        // A router in the environment does not turn a --port deploy into a
        // mesh one.
        assert!(matches!(
            target(&["--port", "/dev/ttyUSB1"], Some("tls/r.example.com:7447")),
            Ok(DeployTarget::Board(_))
        ));
        match target(
            &["--node", "0a1b2c3d4e5f6071", "--creds", "c"],
            Some("tls/r.example.com:7447"),
        ) {
            Ok(DeployTarget::Remote(r)) => {
                assert_eq!(r.nodes, ["0a1b2c3d4e5f6071"]);
                assert_eq!(r.confirm_nodes, None);
                assert_eq!(r.template.router, "tls/r.example.com:7447");
            }
            other => panic!("not the mesh form: {other:?}"),
        }
        // The two forms do not mix.
        for mesh_only in [
            ["--node", "0a1b2c3d4e5f6071"],
            ["--confirm-nodes", "2"],
            ["--creds", "c"],
            ["--router", "tls/r.example.com:7447"],
        ] {
            let mut argv = vec!["--port", "/dev/ttyUSB1", "--key", "k"];
            argv.extend_from_slice(&mesh_only);
            let err = target(&argv, None).expect_err("--port with a mesh option");
            assert!(err.contains("cannot be used with"), "{err}");
        }
    }

    /// AL-BRD-02. Arguments that name neither form, or half of one, get
    /// both forms and where each value comes from — not a bare usage line.
    #[test]
    fn deploy_without_a_target_names_both_forms() {
        for (argv, what) in [
            (vec![], "neither --port <TTY> nor --node <ID>"),
            (vec!["--key", "k"], "neither --port <TTY> nor --node <ID>"),
            (vec!["--node", "0a1b2c3d4e5f6071"], "--creds"),
            (vec!["--pkcs11", "ops", "--creds", "c"], "--node"),
        ] {
            let err = target(&argv, None).expect_err("an incomplete deploy");
            assert!(err.contains(what), "{argv:?}: {err}");
            for form in [
                "aluda deploy --port <TTY> [--key <KEYFILE> | --pkcs11 <LABEL>]",
                "aluda deploy --node <ID> --creds <DIR> [--key <KEYFILE> | --pkcs11 <LABEL>]",
                "just discover usb",
                "MW_SIGNER=pkcs11:<LABEL>",
                "mwctl signer",
            ] {
                assert!(err.contains(form), "{argv:?} does not show {form:?}: {err}");
            }
        }
        // The mesh form with no router still says exactly that.
        let err =
            target(&["--node", "0a1b2c3d4e5f6071", "--creds", "c"], None).expect_err("no router");
        assert!(err.contains("MW_ZENOH_ROUTER"), "{err}");
    }

    /// AL-SGN-01. The signer is named once, to mwctl: with neither flag a
    /// deploy of either form asks for mwctl's default signer, `--key` and
    /// `--pkcs11` each override it for one deploy, and naming both is a
    /// usage error.
    #[test]
    fn deploy_signer_is_named_once() {
        let board = |argv: &[&str]| match target(argv, None) {
            Ok(DeployTarget::Board(b)) => b.signer,
            other => panic!("{argv:?}: not the board form: {other:?}"),
        };
        let remote = |argv: &[&str]| match target(argv, Some("tls/r.example.com:7447")) {
            Ok(DeployTarget::Remote(r)) => r.template.signer,
            other => panic!("{argv:?}: not the mesh form: {other:?}"),
        };
        let port = ["--port", "/dev/ttyUSB1"];
        let mesh = ["--node", "0a1b2c3d4e5f6071", "--creds", "c"];

        assert_eq!(board(&port), Signer::MwctlDefault);
        assert_eq!(remote(&mesh), Signer::MwctlDefault);
        for (extra, want) in [
            (["--key", "k"], Signer::KeyFile("k".into())),
            (
                ["--pkcs11", "ops-signer"],
                Signer::Pkcs11("ops-signer".to_owned()),
            ),
        ] {
            assert_eq!(board(&[&port[..], &extra[..]].concat()), want);
            assert_eq!(remote(&[&mesh[..], &extra[..]].concat()), want);
        }

        for base in [&port[..], &mesh[..]] {
            let argv = [base, &["--key", "k", "--pkcs11", "ops-signer"][..]].concat();
            let err = target(&argv, Some("tls/r.example.com:7447")).expect_err("two signers");
            assert!(err.contains("cannot be used with"), "{err}");
            assert!(err.contains("--pkcs11"), "{err}");
        }
    }
}
