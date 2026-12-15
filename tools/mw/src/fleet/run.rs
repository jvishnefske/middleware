//! The one place the device lifecycle starts a process.
//!
//! Every external step — a flasher (`espflash`, `picotool`, `dfu-util`,
//! `probe-rs`), and this executable's own `ctl` applet for anything said
//! to a board — is a [`Cmd`]: a program and an argument vector, never a
//! shell string. The planners build `Cmd`s and are pure; a [`Runner`]
//! runs them, so every flow is tested with a recording runner and the
//! real one ([`System`]) is a dozen lines.

use std::io::Write as _;
use std::process::{Command, Stdio};

/// One process to run: program and arguments, no shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    /// Program (looked up on `PATH` unless it contains a `/`).
    pub program: String,
    /// Arguments.
    pub args: Vec<String>,
    /// Variables added to the inherited environment (never shown by
    /// [`Cmd::line`]).
    pub env: Vec<(String, String)>,
}

impl Cmd {
    /// `program args...`.
    pub fn new<S: Into<String>>(
        program: impl Into<String>,
        args: impl IntoIterator<Item = S>,
    ) -> Cmd {
        Cmd {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            env: Vec::new(),
        }
    }

    /// The same command with `key=value` added to its environment.
    #[must_use]
    pub fn env(mut self, key: &str, value: &str) -> Cmd {
        self.env.push((key.to_string(), value.to_string()));
        self
    }

    /// The command as one line for a listing: words with anything but
    /// plain characters single-quoted, so a pasted line runs as shown.
    pub fn line(&self) -> String {
        std::iter::once(&self.program)
            .chain(&self.args)
            .map(|w| quote(w))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=,@+".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// What a captured process said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// Exit status (a signal death is 128 + the signal, as a shell says).
    pub code: i32,
    /// Standard output, lossily decoded.
    pub stdout: String,
    /// Standard error, lossily decoded.
    pub stderr: String,
}

impl Output {
    /// The first non-empty of stderr and stdout, trimmed: why it failed.
    pub fn why(&self) -> String {
        let e = self.stderr.trim();
        if e.is_empty() {
            self.stdout.trim().to_string()
        } else {
            e.to_string()
        }
    }
}

/// Why a [`Cmd`] did not run to an exit status. A process that started
/// and failed is not this: it reports its status in [`Output`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// The program is not on `PATH`.
    NotInstalled {
        /// The program asked for.
        program: String,
    },
    /// The OS would not start it.
    CannotStart {
        /// The program asked for.
        program: String,
        /// The OS's reason.
        reason: String,
    },
    /// It started but could not be waited for.
    Wait {
        /// The program asked for.
        program: String,
        /// The OS's reason.
        reason: String,
    },
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::NotInstalled { program } => {
                write!(f, "{program} is not installed (not on PATH)")
            }
            RunError::CannotStart { program, reason } => {
                write!(f, "cannot start {program}: {reason}")
            }
            RunError::Wait { program, reason } => write!(f, "{program}: {reason}"),
        }
    }
}

impl std::error::Error for RunError {}

/// The fleet commands report a sentence; this is it, so `?` works there.
impl From<RunError> for String {
    fn from(e: RunError) -> String {
        e.to_string()
    }
}

/// Runs [`Cmd`]s. An `Err` is "could not start"; a started process
/// reports its status.
pub trait Runner {
    /// Runs with the terminal's own stdio (a flasher's progress bar).
    ///
    /// # Errors
    ///
    /// [`RunError`] when the program could not be started or waited for.
    fn run(&mut self, cmd: &Cmd) -> Result<i32, RunError>;
    /// Runs capturing stdout and stderr; `stdin`, when given, is written
    /// to the process and closed.
    ///
    /// # Errors
    ///
    /// [`RunError`] when the program could not be started or waited for.
    fn capture(&mut self, cmd: &Cmd, stdin: Option<&str>) -> Result<Output, RunError>;
}

/// The real runner: `std::process::Command`.
#[derive(Debug, Default, Clone, Copy)]
pub struct System;

fn code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt as _;
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

fn cannot_start(cmd: &Cmd, e: &std::io::Error) -> RunError {
    if e.kind() == std::io::ErrorKind::NotFound {
        RunError::NotInstalled {
            program: cmd.program.clone(),
        }
    } else {
        RunError::CannotStart {
            program: cmd.program.clone(),
            reason: e.to_string(),
        }
    }
}

impl Runner for System {
    fn run(&mut self, cmd: &Cmd) -> Result<i32, RunError> {
        Command::new(&cmd.program)
            .args(&cmd.args)
            .envs(cmd.env.iter().map(|(k, v)| (k, v)))
            .status()
            .map(code)
            .map_err(|e| cannot_start(cmd, &e))
    }

    fn capture(&mut self, cmd: &Cmd, stdin: Option<&str>) -> Result<Output, RunError> {
        let mut child = Command::new(&cmd.program)
            .args(&cmd.args)
            .envs(cmd.env.iter().map(|(k, v)| (k, v)))
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| cannot_start(cmd, &e))?;
        if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
            // A process that exits without reading closes the pipe: its
            // status and stderr say why, so the write error is not ours.
            let _ = pipe.write_all(text.as_bytes());
        }
        let out = child.wait_with_output().map_err(|e| RunError::Wait {
            program: cmd.program.clone(),
            reason: e.to_string(),
        })?;
        Ok(Output {
            code: code(out.status),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// This executable, for running its own `ctl` applet as a child (the
/// board conversation's output is parsed, so it must be captured).
/// `MW_SELF` names another one: a test's stand-in, or a glibc build with
/// PKCS#11 beside a static one.
pub fn self_exe(var: impl Fn(&str) -> Option<String>) -> String {
    var("MW_SELF")
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .map(|p| p.display().to_string())
        })
        .unwrap_or_else(|| "/proc/self/exe".into())
}

/// A recording runner for tests: answers from a script, keeps every
/// command it was asked to run.
#[cfg(test)]
pub mod fake {
    use super::{Cmd, Output, RunError, Runner};

    /// One scripted answer: the first rule whose `needle` is in the
    /// command line wins.
    pub struct Rule {
        pub needle: String,
        pub answer: Result<Output, RunError>,
    }

    #[derive(Default)]
    pub struct Fake {
        pub rules: Vec<Rule>,
        /// Every command run or captured, as its line.
        pub seen: Vec<String>,
        /// What was written to each captured command's stdin.
        pub stdin: Vec<Option<String>>,
        /// The variables each command was given.
        pub envs: Vec<Vec<(String, String)>>,
    }

    impl Fake {
        pub fn on(mut self, needle: &str, code: i32, stdout: &str, stderr: &str) -> Fake {
            self.rules.push(Rule {
                needle: needle.into(),
                answer: Ok(Output {
                    code,
                    stdout: stdout.into(),
                    stderr: stderr.into(),
                }),
            });
            self
        }

        pub fn missing(mut self, needle: &str) -> Fake {
            self.rules.push(Rule {
                needle: needle.into(),
                answer: Err(RunError::NotInstalled {
                    program: needle.into(),
                }),
            });
            self
        }

        fn answer(&mut self, cmd: &Cmd) -> Result<Output, RunError> {
            let line = cmd.line();
            self.seen.push(line.clone());
            self.envs.push(cmd.env.clone());
            self.rules
                .iter()
                .find(|r| line.contains(&r.needle))
                .map_or_else(
                    || {
                        Ok(Output {
                            code: 0,
                            stdout: String::new(),
                            stderr: String::new(),
                        })
                    },
                    |r| r.answer.clone(),
                )
        }
    }

    impl Runner for Fake {
        fn run(&mut self, cmd: &Cmd) -> Result<i32, RunError> {
            self.answer(cmd).map(|o| o.code)
        }

        fn capture(&mut self, cmd: &Cmd, stdin: Option<&str>) -> Result<Output, RunError> {
            self.stdin.push(stdin.map(str::to_string));
            self.answer(cmd)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_quotes_only_what_needs_it() {
        let c = Cmd::new(
            "probe-rs",
            ["download", "--probe", "0d28:0204:99", "a b", "", "it's"],
        );
        assert_eq!(
            c.line(),
            "probe-rs download --probe 0d28:0204:99 'a b' '' 'it'\\''s'"
        );
    }

    #[test]
    fn why_prefers_stderr() {
        let o = |out: &str, err: &str| Output {
            code: 1,
            stdout: out.into(),
            stderr: err.into(),
        };
        assert_eq!(o("out\n", " err \n").why(), "err");
        assert_eq!(o(" out \n", "  \n").why(), "out");
    }

    #[test]
    fn the_system_runner_runs_captures_and_names_a_missing_program() {
        let mut sys = System;
        assert_eq!(sys.run(&Cmd::new("true", [""; 0])), Ok(0));
        assert_eq!(sys.run(&Cmd::new("false", [""; 0])), Ok(1));
        let out = sys
            .capture(
                &Cmd::new("sh", ["-c", "cat; echo err >&2; exit 3"]),
                Some("in"),
            )
            .unwrap();
        assert_eq!(
            (out.code, out.stdout.as_str(), out.stderr.as_str()),
            (3, "in", "err\n")
        );
        let out = sys
            .capture(&Cmd::new("sh", ["-c", "echo hi"]), None)
            .unwrap();
        assert_eq!(out.stdout, "hi\n");
        // Added variables reach the child and stay out of the listing.
        let with_env = Cmd::new("sh", ["-c", "echo $MW_T1; exit $MW_T2"])
            .env("MW_T1", "one")
            .env("MW_T2", "4");
        assert_eq!(with_env.line(), "sh -c 'echo $MW_T1; exit $MW_T2'");
        assert_eq!(sys.capture(&with_env, None).unwrap().stdout, "one\n");
        assert_eq!(
            sys.run(&Cmd::new("sh", ["-c", "exit $MW_T2"]).env("MW_T2", "4")),
            Ok(4)
        );
        // Killed by a signal: 128 + the signal number.
        let out = sys
            .capture(&Cmd::new("sh", ["-c", "kill -9 $$"]), None)
            .unwrap();
        assert_eq!(out.code, 137);
        let gone = Cmd::new("surely-not-a-program-mw", [""; 0]);
        let not_installed = RunError::NotInstalled {
            program: "surely-not-a-program-mw".into(),
        };
        assert_eq!(sys.run(&gone).unwrap_err(), not_installed);
        assert_eq!(sys.capture(&gone, None).unwrap_err(), not_installed);
        assert_eq!(
            not_installed.to_string(),
            "surely-not-a-program-mw is not installed (not on PATH)"
        );
        // Present but not runnable: the other message.
        let e = sys.run(&Cmd::new("/", [""; 0])).unwrap_err();
        assert!(matches!(e, RunError::CannotStart { .. }), "{e:?}");
        assert!(e.to_string().starts_with("cannot start /"), "{e}");
    }

    #[test]
    fn self_exe_prefers_the_variable() {
        assert_eq!(self_exe(|_| Some("/x/mw".into())), "/x/mw");
        let own = self_exe(|_| None);
        assert!(own.starts_with('/'), "{own}");
        assert_eq!(self_exe(|_| Some(String::new())), own);
    }
}
