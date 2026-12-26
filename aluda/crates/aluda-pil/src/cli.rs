//! `aluda-pil`'s argument parsing and run plan, apart from its printing.
//!
//! The binary is a thin shell over this: [`Args::parse`] turns argv into
//! a request, [`Plan::resolve`] turns a request into the physical models
//! and scenarios to run, and `main` prints what comes back. Keeping the
//! decisions here is what makes them testable without spawning a process
//! — in particular the one that matters, that a bare `aluda-pil` judges
//! only the targets **this build can honestly speak for**.

use aluda_rung::physical::{Interpreter, PhysicalModel, load, shipped};
use aluda_sim::Scenario;
use aluda_sim::robot::reference_scenarios;

/// What the operator asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Args {
    /// `--target <name>`: one physical model, instead of every one this
    /// build can speak for.
    pub target: Option<String>,
    /// `--scenario <name>`: one reference scenario, instead of all four.
    pub scenario: Option<String>,
    /// `--list`: print the shipped physical models and stop.
    pub list: bool,
    /// `--help`.
    pub help: bool,
}

/// The usage text, which is also the documentation of the flags above.
pub const USAGE: &str = "\
aluda-pil — rung C4 (processor in the loop, wasm-micro)

  --target <name>      one physical model (models/targets/<name>.toml)
  --scenario <name>    one reference scenario
  --list               the shipped physical models
  --help               this text

With no --target, every shipped model whose interpreter this build runs
is judged; a model for another interpreter is not something this binary
can speak for (docs/fleet-rung.md §12.4).
";

impl Args {
    /// Parses argv (without the program name).
    ///
    /// # Errors
    ///
    /// The message to print, for an unknown flag or a flag whose value is
    /// missing. A missing value is an error rather than a default,
    /// because `--target` with nothing after it is more likely a shell
    /// mistake than a request to judge everything.
    pub fn parse<S: AsRef<str>>(argv: &[S]) -> Result<Self, String> {
        let mut args = Args::default();
        let mut i = 0;
        while i < argv.len() {
            let flag = argv[i].as_ref();
            match flag {
                "--list" => args.list = true,
                "-h" | "--help" => args.help = true,
                "--target" | "--scenario" => {
                    let value = argv
                        .get(i + 1)
                        .map(AsRef::as_ref)
                        .filter(|v| !v.starts_with('-'))
                        .ok_or_else(|| format!("{flag} needs a value"))?;
                    if flag == "--target" {
                        args.target = Some(value.to_owned());
                    } else {
                        args.scenario = Some(value.to_owned());
                    }
                    i += 1;
                }
                other => return Err(format!("unknown argument {other:?} (try --help)")),
            }
            i += 1;
        }
        Ok(args)
    }
}

/// What a run will actually do.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The physical models to judge against, in file order.
    pub targets: Vec<PhysicalModel>,
    /// The scenarios to run.
    pub scenarios: Vec<Scenario>,
}

impl Plan {
    /// Resolves `args` against the shipped physical models and the
    /// reference scenarios.
    ///
    /// With no `--target`, the plan holds every shipped model whose
    /// `interpreter` is `backend` — the interpreter this binary was built
    /// on. A model for the other interpreter is left out rather than
    /// judged and failed: a bare run should report on what it can speak
    /// for, while `--target rp2350` still names one explicitly and gets
    /// the failing `interpreter` row that says why
    /// (`a_c4_run_is_not_a_verdict_on_a_wasmi_target`).
    ///
    /// # Errors
    ///
    /// The message to print: an unknown target, an unknown scenario, or
    /// no model this build can speak for.
    pub fn resolve(args: &Args, backend: &str) -> Result<Self, String> {
        let targets = match &args.target {
            Some(name) => vec![load(name).map_err(|e| e.to_string())?],
            None => {
                let mut models = Vec::new();
                for name in shipped().map_err(|e| e.to_string())? {
                    let m = load(&name).map_err(|e| e.to_string())?;
                    if m.interpreter.backend_name() == backend {
                        models.push(m);
                    }
                }
                if models.is_empty() {
                    return Err(format!(
                        "no shipped physical model names the `{backend}` interpreter, so this \
                         build can speak for none of them; see models/targets/README.md"
                    ));
                }
                models
            }
        };
        let scenarios: Vec<Scenario> = reference_scenarios()
            .into_iter()
            .filter(|s| args.scenario.as_ref().is_none_or(|name| &s.name == name))
            .collect();
        if scenarios.is_empty() {
            let asked = args.scenario.as_deref().unwrap_or_default();
            let known: Vec<String> = reference_scenarios().into_iter().map(|s| s.name).collect();
            return Err(format!(
                "no reference scenario named {asked:?}; the four are {}",
                known.join(", ")
            ));
        }
        Ok(Plan { targets, scenarios })
    }
}

/// One line per shipped physical model: name, interpreter, provenance.
///
/// # Errors
///
/// The message to print when `models/targets` cannot be read or one of
/// its files is not a usable model.
pub fn list_targets() -> Result<Vec<String>, String> {
    let mut lines = vec![format!("{:<14} {:<8} {}", "target", "interp", "provenance")];
    for name in shipped().map_err(|e| e.to_string())? {
        let m = load(&name).map_err(|e| e.to_string())?;
        lines.push(format!(
            "{:<14} {:<8} {}",
            m.name,
            m.interpreter.backend_name(),
            m.provenance.source()
        ));
    }
    Ok(lines)
}

/// Whether `interpreter` is the one this build runs, for a caller that
/// wants to warn before judging.
#[must_use]
pub fn speaks_for(interpreter: Interpreter, backend: &str) -> bool {
    interpreter.backend_name() == backend
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn no_arguments_asks_for_everything() {
        let args = Args::parse::<&str>(&[]).unwrap();
        assert_eq!(args, Args::default());
        assert!(args.target.is_none() && args.scenario.is_none() && !args.list && !args.help);
    }

    #[test]
    fn flags_parse_with_their_values() {
        let args = Args::parse(&["--target", "rp2040", "--scenario", "tc3_weak_motors"]).unwrap();
        assert_eq!(args.target.as_deref(), Some("rp2040"));
        assert_eq!(args.scenario.as_deref(), Some("tc3_weak_motors"));
        assert!(Args::parse(&["--list"]).unwrap().list);
        assert!(Args::parse(&["--help"]).unwrap().help);
        assert!(Args::parse(&["-h"]).unwrap().help);
    }

    /// A missing value is an error, not a silent "everything": `--target`
    /// with nothing after it is a shell mistake, and swallowing it would
    /// judge every target under a command that asked for one.
    #[test]
    fn a_flag_without_a_value_is_an_error() {
        assert!(Args::parse(&["--target"]).unwrap_err().contains("--target"));
        assert!(
            Args::parse(&["--target", "--list"])
                .unwrap_err()
                .contains("--target"),
            "the next flag is not a value"
        );
        assert!(
            Args::parse(&["--interpreter", "micro"])
                .unwrap_err()
                .contains("--help")
        );
    }

    /// AL-PIL-13. A bare run judges only the targets this build can speak
    /// for. A `micro` build reports on the `micro` targets; it does not
    /// silently fail the wasmi ones, and it does not silently pass them
    /// either — they are simply not this binary's to judge.
    #[test]
    fn a_bare_run_judges_only_the_targets_this_build_speaks_for() {
        let plan = Plan::resolve(&Args::default(), "micro").unwrap();
        assert!(!plan.targets.is_empty());
        for t in &plan.targets {
            assert_eq!(t.interpreter, Interpreter::Micro, "{}", t.name);
        }
        assert!(
            plan.targets.iter().any(|t| t.name == "rp2040"),
            "the headline C4 target must be in a bare run"
        );
        assert!(
            !plan.targets.iter().any(|t| t.name == "rp2350"),
            "a wasmi target is not a micro build's to judge"
        );
        // The mirror image: a wasmi build would pick up exactly the
        // others, from the same files.
        let wasmi = Plan::resolve(&Args::default(), "wasmi").unwrap();
        assert!(wasmi.targets.iter().any(|t| t.name == "rp2350"));
        assert!(!wasmi.targets.iter().any(|t| t.name == "rp2040"));
        // And an interpreter no model names is an error naming the gap,
        // not an empty run that reports nothing and exits zero.
        let err = Plan::resolve(&Args::default(), "wasmtime").unwrap_err();
        assert!(err.contains("wasmtime") && err.contains("README"));
    }

    /// An explicitly named target is judged whatever its interpreter —
    /// that is how the failing `interpreter` row is reachable from the
    /// command line.
    #[test]
    fn an_explicit_target_is_judged_whatever_its_interpreter() {
        let args = Args {
            target: Some("rp2350".to_owned()),
            ..Args::default()
        };
        let plan = Plan::resolve(&args, "micro").unwrap();
        assert_eq!(plan.targets.len(), 1);
        assert_eq!(plan.targets[0].interpreter, Interpreter::Wasmi);
        assert!(!speaks_for(plan.targets[0].interpreter, "micro"));
    }

    #[test]
    fn a_bare_run_holds_all_four_reference_scenarios() {
        let plan = Plan::resolve(&Args::default(), "micro").unwrap();
        assert_eq!(plan.scenarios.len(), 4);
        let one = Plan::resolve(
            &Args {
                scenario: Some("tc1_nominal".to_owned()),
                ..Args::default()
            },
            "micro",
        )
        .unwrap();
        assert_eq!(one.scenarios.len(), 1);
        assert_eq!(one.scenarios[0].name, "tc1_nominal");
    }

    #[test]
    fn an_unknown_target_or_scenario_names_what_is_known() {
        let err = Plan::resolve(
            &Args {
                target: Some("no-such-chip".to_owned()),
                ..Args::default()
            },
            "micro",
        )
        .unwrap_err();
        assert!(err.contains("no-such-chip"));

        let err = Plan::resolve(
            &Args {
                scenario: Some("tc9".to_owned()),
                ..Args::default()
            },
            "micro",
        )
        .unwrap_err();
        assert!(err.contains("tc9") && err.contains("tc1_nominal"));
    }

    #[test]
    fn the_target_list_names_every_model_and_its_provenance() {
        let lines = list_targets().unwrap();
        assert!(lines.len() >= 5, "a header and four targets: {lines:?}");
        assert!(lines[0].contains("provenance"));
        let body = lines[1..].join("\n");
        for name in ["rp2040", "rp2350", "esp32c3", "posix-node"] {
            assert!(body.contains(name), "{name} missing from {body}");
        }
        assert!(body.contains("middleware/"), "every row cites its source");
    }

    #[test]
    fn the_usage_text_documents_every_flag() {
        for flag in ["--target", "--scenario", "--list", "--help"] {
            assert!(USAGE.contains(flag), "{flag} undocumented");
        }
    }
}
