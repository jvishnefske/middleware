//! The binary's help path: `--help`, `-h` and `help` print [`USAGE`] to
//! stdout and exit 0 (the multicall binary `mw` relies on this), and a
//! command the parser refuses is a usage error on stderr, exit 2.
//! Neither path touches a token, so no SoftHSM is needed.

use mw_key::cli::USAGE;
use std::process::Command;

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mw-key"))
        .args(args)
        .output()
        .expect("spawn mw-key")
}

#[test]
fn help_prints_usage_to_stdout_and_exits_zero() {
    for flag in ["--help", "-h", "help"] {
        let out = run(&[flag]);
        assert!(out.status.success(), "{flag}: {:?}", out.status);
        assert_eq!(String::from_utf8(out.stdout).unwrap(), USAGE, "{flag}");
        assert!(out.stderr.is_empty(), "{flag}: stderr is for errors");
    }
}

#[test]
fn a_bad_command_is_a_usage_error_on_stderr() {
    let out = run(&["no-such-command"]);
    assert_eq!(out.status.code(), Some(2), "usage errors exit 2");
    assert!(out.stdout.is_empty(), "nothing but results on stdout");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.starts_with("mw-key: ") && stderr.contains("--help"),
        "{stderr}"
    );
}
