//! The binaries' command lines, end to end: `-h`/`--help` prints the usage
//! to stdout and exits 0 with a scrubbed environment (help must work on a
//! bare machine, before any configuration is read), and a malformed line
//! still prints the usage to stderr and exits 2 (the thin `main` shims pass
//! the arguments through unchanged).

use std::process::Command;

/// Runs `bin` with `args` and no inherited environment.
fn run(bin: &str, args: &[&str]) -> std::process::Output {
    Command::new(bin)
        .args(args)
        .env_clear()
        .output()
        .expect("spawn")
}

#[test]
fn mw_gateway_help_prints_usage_to_stdout_and_exits_0() {
    for flag in ["-h", "--help"] {
        let out = run(env!("CARGO_BIN_EXE_mw-gateway"), &[flag]);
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
fn mw_gateway_rejects_an_unknown_argument_with_usage_on_stderr() {
    let out = run(env!("CARGO_BIN_EXE_mw-gateway"), &["--bogus"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("unknown argument \"--bogus\""), "{err}");
    assert!(err.contains(mw_service::run::USAGE), "{err}");
}

#[test]
fn mw_update_help_prints_its_help_to_stdout_and_exits_0() {
    for flag in ["-h", "--help"] {
        let out = run(env!("CARGO_BIN_EXE_mw-update"), &[flag]);
        assert!(out.status.success(), "{flag}: {out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            mw_gateway::remote::cli::HELP,
            "{flag}"
        );
        assert!(out.stderr.is_empty(), "{flag}");
    }
}

#[test]
fn mw_update_rejects_an_unknown_argument_with_help_on_stderr() {
    let out = run(env!("CARGO_BIN_EXE_mw-update"), &["--bogus"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.starts_with("mw-update: "), "{err}");
    assert!(err.contains(mw_gateway::remote::cli::HELP), "{err}");
}
