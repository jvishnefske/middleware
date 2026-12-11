//! `mw-wsgw`'s command line, through the real executable: `-h`/`--help`
//! prints the environment the config reads and succeeds, and any other
//! argument is a usage error (exit 2, the usage on stderr). The binary
//! used to accept and silently ignore its arguments, which let a caller
//! believe a flag it passed was in effect.

use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mw-wsgw"))
        .args(args)
        .output()
        .expect("spawn")
}

#[test]
fn help_prints_the_usage_on_stdout_and_succeeds() {
    for flag in ["-h", "--help"] {
        let out = run(&[flag]);
        assert!(out.status.success(), "{flag}: {:?}", out.status);
        let stdout = String::from_utf8(out.stdout).expect("utf-8");
        assert!(stdout.starts_with("usage:"), "{flag}: {stdout}");
        for var in ["MW_WSGW_NODE", "MW_ZENOH_ROUTER", "MW_WSGW_ALLOW"] {
            assert!(stdout.contains(var), "{flag}: {var} not in {stdout}");
        }
        assert!(out.stderr.is_empty(), "{flag} wrote to stderr");
    }
}

#[test]
fn a_stray_argument_is_a_usage_error() {
    let out = run(&["--listen"]);
    assert_eq!(out.status.code(), Some(2), "{:?}", out.status);
    let stderr = String::from_utf8(out.stderr).expect("utf-8");
    assert!(stderr.contains("unexpected argument --listen"), "{stderr}");
    assert!(stderr.contains("usage:"), "{stderr}");
    assert!(out.stdout.is_empty(), "the usage of a refusal is on stderr");
}

#[test]
fn an_empty_environment_is_refused_with_the_variable_named() {
    let out = Command::new(env!("CARGO_BIN_EXE_mw-wsgw"))
        .env_clear()
        .output()
        .expect("spawn");
    assert_eq!(out.status.code(), Some(1), "{:?}", out.status);
    let stderr = String::from_utf8(out.stderr).expect("utf-8");
    assert!(stderr.contains("MW_AUTH_ISSUER"), "{stderr}");
}
