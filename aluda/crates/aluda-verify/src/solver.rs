//! The solver, as a separate program on this computer.
//!
//! Any program that reads SMT-LIB 2 from its input will do; `z3` and
//! `cvc5` are looked for by name. It is given the formula on its standard
//! input and nothing else, and is stopped when its time is up.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::reply::{Reply, read};
use crate::smt::Script;

/// Names the solver to use instead of the one found by name.
pub const SOLVER_VARIABLE: &str = "ALUDA_SMT_SOLVER";
/// Most output read from a solver.
const MAX_REPLY: u64 = 1 << 20;

/// Something that answers formulas.
pub trait Solve {
    /// What to call it in a report.
    fn name(&self) -> &str;
    /// Answers one formula.
    fn solve(&self, script: &Script) -> Reply;
}

/// A solver program.
#[derive(Debug, Clone)]
pub struct Program {
    path: PathBuf,
    name: String,
    limit: Duration,
}

impl Program {
    /// The solver at `path`, given `limit` for each formula.
    #[must_use]
    pub fn new(path: &Path, limit: Duration) -> Self {
        let name = path.file_stem().map_or_else(
            || "solver".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        Self {
            path: path.to_owned(),
            name,
            limit,
        }
    }

    /// The solver named by [`SOLVER_VARIABLE`], else `z3` or `cvc5` from
    /// the search path; `None` when there is none that starts.
    #[must_use]
    pub fn find(limit: Duration) -> Option<Self> {
        let named = std::env::var_os(SOLVER_VARIABLE).filter(|v| !v.is_empty());
        let paths: Vec<PathBuf> = match named {
            Some(path) => vec![path.into()],
            None => vec!["z3".into(), "cvc5".into()],
        };
        paths.iter().map(|p| Self::new(p, limit)).find(Self::starts)
    }

    fn starts(&self) -> bool {
        Command::new(&self.path)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn arguments(&self) -> Vec<String> {
        let ms = self.limit.as_millis();
        if self.name.contains("cvc5") {
            vec![
                "--lang=smt2".to_owned(),
                "--produce-models".to_owned(),
                format!("--tlimit={ms}"),
                "-".to_owned(),
            ]
        } else if self.name.contains("z3") {
            vec![
                "-in".to_owned(),
                "-smt2".to_owned(),
                "pp.decimal=true".to_owned(),
                "pp.decimal_precision=25".to_owned(),
                format!("-t:{ms}"),
            ]
        } else {
            Vec::new()
        }
    }

    fn start(&self) -> std::io::Result<Child> {
        Command::new(&self.path)
            .args(self.arguments())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    }

    fn ask(&self, text: &str) -> std::io::Result<String> {
        let mut child = self.start()?;
        let (input, output) = (child.stdin.take(), child.stdout.take());
        // Both ends in threads of their own, so neither side can wait for
        // the other while the clock runs here.
        let said = std::thread::scope(|scope| {
            scope.spawn(move || {
                if let Some(mut input) = input {
                    // A solver that stops early has said why.
                    let _ = input.write_all(text.as_bytes());
                }
            });
            let reader = scope.spawn(move || {
                let mut said = Vec::new();
                if let Some(output) = output {
                    let _ = output.take(MAX_REPLY).read_to_end(&mut said);
                }
                said
            });
            stop_in_time(&mut child, self.limit + Duration::from_millis(500));
            reader.join().unwrap_or_default()
        });
        Ok(String::from_utf8_lossy(&said).into_owned())
    }
}

/// Waits for the program to end, and ends it when it does not.
fn stop_in_time(child: &mut Child, limit: Duration) {
    let end = Instant::now() + limit;
    let mut pause = Duration::from_millis(1);
    while Instant::now() < end {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

impl Solve for Program {
    fn name(&self) -> &str {
        &self.name
    }

    fn solve(&self, script: &Script) -> Reply {
        match self.ask(&script.text) {
            Ok(said) => read(&said, script.asked.len()),
            Err(e) => Reply::Unknown(format!("{} did not start: {e}", self.name)),
        }
    }
}
