//! The `mw-posix-node` command line, end to end: `-h`/`--help` prints the
//! node's help (the service print commands and the `trust` subcommand) to
//! stdout and exits 0 with a scrubbed environment, `trust -h` prints the
//! trust usage, and a malformed line still prints the service usage to
//! stderr and exits 2 (the thin `main` shim passes the arguments through).

use std::process::Command;

/// Runs the node binary with `args` and no inherited environment: help must
/// work on a bare machine, before any configuration or state is read.
fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mw-posix-node"))
        .args(args)
        .env_clear()
        .output()
        .expect("spawn")
}

#[test]
fn help_prints_the_node_help_to_stdout_and_exits_0() {
    for flag in ["-h", "--help"] {
        let out = run(&[flag]);
        assert!(out.status.success(), "{flag}: {out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        // The one text the library builds: it embeds the service usage and
        // the trust usage, so the three never diverge.
        assert_eq!(text, mw_posix_node::app::help(), "{flag}");
        assert!(text.contains(mw_service::run::USAGE), "{flag}: {text}");
        assert!(
            text.contains(mw_gateway::provision::TRUST_USAGE),
            "{flag}: {text}"
        );
        assert!(out.stderr.is_empty(), "{flag}");
    }
}

#[test]
fn trust_help_prints_the_trust_usage_to_stdout_and_exits_0() {
    for flag in ["-h", "--help"] {
        let out = run(&["trust", flag]);
        assert!(out.status.success(), "{flag}: {out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("{}\n", mw_gateway::provision::TRUST_USAGE),
            "{flag}"
        );
        assert!(out.stderr.is_empty(), "{flag}");
    }
}

#[test]
fn trust_rejects_an_unknown_subcommand_with_usage_on_stderr() {
    let out = run(&["trust", "bogus"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        format!("{}\n", mw_gateway::provision::TRUST_USAGE)
    );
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
