//! The binary's help path: `--help` and `-h` print the usage to stdout
//! and exit 0 (the multicall binary `mw` relies on this), and a missing
//! or unknown command is unchanged: `mw-pki: usage: ...` on stderr, exit
//! 1. Neither path touches a token, so no SoftHSM is needed.

use std::process::Command;

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mw-pki"))
        .args(args)
        .output()
        .expect("spawn mw-pki")
}

#[test]
fn help_prints_usage_to_stdout_and_exits_zero() {
    for flag in ["--help", "-h"] {
        let out = run(&[flag]);
        assert!(out.status.success(), "{flag}: {:?}", out.status);
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(stdout.starts_with("usage: mw-pki ca "), "{flag}: {stdout}");
        for cmd in ["ca ", "csr ", "client ", "server "] {
            assert!(stdout.contains(cmd), "{flag}: usage names {cmd}");
        }
        assert!(out.stderr.is_empty(), "{flag}: stderr is for errors");
    }
}

#[test]
fn a_missing_command_is_still_a_usage_error_on_stderr() {
    let out = run(&[]);
    assert_eq!(out.status.code(), Some(1), "failures exit 1, as before");
    assert!(out.stdout.is_empty(), "nothing but results on stdout");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.starts_with("mw-pki: usage: mw-pki ca "), "{stderr}");
}
