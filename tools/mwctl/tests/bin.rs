//! The standalone binary through its front door: `main` must stay one call
//! to [`mwctl::cli_main`], so the shim is proven by spawning the real
//! executable (Cargo names it in `CARGO_BIN_EXE_mwctl`) and checking the
//! contract a script relies on — the help text on stdout with status 0, and
//! the usage status 2 for an argument the CLI refuses.

use std::process::Command;

/// Runs the built `mwctl` with `args` and returns its output.
fn mwctl(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mwctl"))
        .args(args)
        .output()
        .expect("spawn the mwctl binary")
}

/// `--help` (and `-h`) print the one help text on stdout and exit 0:
/// `cli::parse` yields `Parsed::Help`, never an error.
#[test]
fn help_exits_zero_with_help_on_stdout() {
    for flag in ["--help", "-h"] {
        let out = mwctl(&[flag]);
        assert_eq!(out.status.code(), Some(0), "{flag} must exit 0");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            mwctl::cli::HELP,
            "{flag} must print cli::HELP on stdout, exactly"
        );
        assert!(out.stderr.is_empty(), "{flag} must print nothing on stderr");
    }
}

/// A word the CLI does not know is a usage error: status 2 (nothing was
/// attempted), the complaint and the help on stderr, nothing on stdout.
#[test]
fn garbage_argument_exits_two() {
    let out = mwctl(&["definitely-not-a-command"]);
    assert_eq!(out.status.code(), Some(2), "a usage error is status 2");
    assert!(
        out.stdout.is_empty(),
        "a usage error prints nothing on stdout"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("definitely-not-a-command"),
        "stderr names the refused argument: {err}"
    );
}
