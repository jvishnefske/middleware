//! The `mw-scraper` binary from the outside: the thin `src/main.rs` shim
//! over [`mw_scraper::cli_main`] must still answer `--help` like a normal
//! clap program, naming the real program. Nothing here needs a
//! chromedriver: only parse paths run.

use std::process::Command;

fn scraper() -> Command {
    Command::new(env!("CARGO_BIN_EXE_mw-scraper"))
}

#[test]
fn help_exits_zero_and_names_the_program() {
    let out = scraper().arg("--help").output().expect("spawn mw-scraper");
    assert!(out.status.success(), "--help: {:?}", out.status);
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("Usage: mw-scraper"),
        "usage line names the program:\n{stdout}"
    );
    assert!(
        stdout.contains("search") && stdout.contains("evaluate"),
        "subcommands are listed:\n{stdout}"
    );
}

#[test]
fn subcommand_help_exits_zero() {
    let out = scraper()
        .args(["search", "--help"])
        .output()
        .expect("spawn mw-scraper");
    assert!(out.status.success(), "search --help: {:?}", out.status);
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("mw-scraper search"),
        "usage line names program and subcommand:\n{stdout}"
    );
}

#[test]
fn version_exits_zero() {
    let out = scraper()
        .arg("--version")
        .output()
        .expect("spawn mw-scraper");
    assert!(out.status.success(), "--version: {:?}", out.status);
    assert!(!out.stdout.is_empty());
}

#[test]
fn a_missing_subcommand_is_a_usage_error() {
    let out = scraper().output().expect("spawn mw-scraper");
    assert_eq!(out.status.code(), Some(2), "clap's usage-error exit code");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("mw-scraper"),
        "the error names the program:\n{stderr}"
    );
}
