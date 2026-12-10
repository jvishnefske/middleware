//! The three binaries' command line, through the real executables:
//! `-h`/`--help` prints the usage to stdout and succeeds, `mw-updates`
//! refuses an unknown command, and `mw-updater` refuses any argument at
//! all — it is configured by the environment, and an argument it ignored
//! would mean settings its caller believes are in effect and are not.

use std::process::{Command, Output};

fn run(bin: &str, args: &[&str]) -> Output {
    Command::new(bin).args(args).output().expect("spawn")
}

#[test]
fn help_prints_the_usage_on_stdout_and_succeeds() {
    for (bin, needle) in [
        (env!("CARGO_BIN_EXE_mw-updates"), "router-config"),
        (env!("CARGO_BIN_EXE_mw-updater"), "MW_UPDATER_DEVICES"),
        (env!("CARGO_BIN_EXE_mw-release"), "publish --channel"),
    ] {
        for flag in ["-h", "--help"] {
            let out = run(bin, &[flag]);
            assert!(out.status.success(), "{bin} {flag}: {:?}", out.status);
            let stdout = String::from_utf8(out.stdout).expect("utf-8");
            assert!(stdout.starts_with("usage:"), "{bin} {flag}: {stdout}");
            assert!(stdout.contains(needle), "{bin} {flag}: {stdout}");
            assert!(out.stderr.is_empty(), "{bin} {flag} wrote to stderr");
        }
    }
}

#[test]
fn release_with_no_arguments_prints_the_usage() {
    let out = run(env!("CARGO_BIN_EXE_mw-release"), &[]);
    assert!(out.status.success(), "{:?}", out.status);
    let stdout = String::from_utf8(out.stdout).expect("utf-8");
    assert!(stdout.starts_with("usage:"), "{stdout}");
}

#[test]
fn updates_refuses_an_unknown_command() {
    let out = run(env!("CARGO_BIN_EXE_mw-updates"), &["bogus"]);
    assert_eq!(out.status.code(), Some(2), "{:?}", out.status);
    let stderr = String::from_utf8(out.stderr).expect("utf-8");
    assert!(stderr.contains("unknown command bogus"), "{stderr}");
    assert!(stderr.contains("usage:"), "{stderr}");
    assert!(out.stdout.is_empty(), "the usage of a refusal is on stderr");
}

#[test]
fn updater_refuses_a_stray_argument() {
    let out = run(env!("CARGO_BIN_EXE_mw-updater"), &["--poll"]);
    assert_eq!(out.status.code(), Some(2), "{:?}", out.status);
    let stderr = String::from_utf8(out.stderr).expect("utf-8");
    assert!(stderr.contains("unexpected argument --poll"), "{stderr}");
    assert!(stderr.contains("usage:"), "{stderr}");
    assert!(out.stdout.is_empty(), "the usage of a refusal is on stderr");
}
