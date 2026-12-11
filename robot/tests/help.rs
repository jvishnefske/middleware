//! The `mw-robot` command line, end to end: `-h`/`--help` prints the usage
//! to stdout and exits 0 with a scrubbed environment (help is decided
//! before the robot's configuration is read), and a malformed line still
//! prints the usage to stderr and exits 2 (the thin `main` shim passes the
//! arguments through unchanged).

use std::process::Command;

/// Runs the robot binary with `args` and no inherited environment.
fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mw-robot"))
        .args(args)
        .env_clear()
        .output()
        .expect("spawn")
}

#[test]
fn help_prints_the_usage_to_stdout_and_exits_0() {
    for flag in ["-h", "--help"] {
        let out = run(&[flag]);
        assert!(out.status.success(), "{flag}: {out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("{}\n", mw_service::run::USAGE),
            "{flag}"
        );
        assert!(out.stderr.is_empty(), "{flag}");
    }
}

#[test]
fn an_unknown_argument_prints_the_usage_on_stderr_and_exits_2() {
    let out = run(&["--bogus"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("unknown argument \"--bogus\""), "{err}");
    assert!(err.contains(mw_service::run::USAGE), "{err}");
}
