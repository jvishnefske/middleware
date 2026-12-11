//! The `mw-otel-bridge` binary from the outside: the thin `src/main.rs`
//! shim over [`mw_otel::cli_main`] must still answer `--help` like a
//! normal clap program, naming the real program.

use std::process::Command;

fn bridge() -> Command {
    Command::new(env!("CARGO_BIN_EXE_mw-otel-bridge"))
}

#[test]
fn help_exits_zero_and_names_the_program() {
    let out = bridge().arg("--help").output().expect("spawn the bridge");
    assert!(out.status.success(), "--help: {:?}", out.status);
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("Usage: mw-otel-bridge"),
        "usage line names the program:\n{stdout}"
    );
    assert!(stdout.contains("--listen"), "options are listed:\n{stdout}");
}

#[test]
fn version_exits_zero() {
    let out = bridge()
        .arg("--version")
        .output()
        .expect("spawn the bridge");
    assert!(out.status.success(), "--version: {:?}", out.status);
    assert!(!out.stdout.is_empty());
}

#[test]
fn an_unknown_flag_is_a_usage_error() {
    let out = bridge()
        .arg("--no-such-flag")
        .output()
        .expect("spawn the bridge");
    assert_eq!(out.status.code(), Some(2), "clap's usage-error exit code");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("mw-otel-bridge"),
        "the error names the program:\n{stderr}"
    );
}
