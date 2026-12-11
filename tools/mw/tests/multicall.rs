//! The multicall binary as a process: `--help` for the root and for every
//! subcommand, argv[0] dispatch through copies and symlinks, the planned
//! stubs, and a real `mw zenohd` router accepting a TCP connection.

use std::io::{BufRead as _, BufReader};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn mw(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mw"))
        .args(args)
        .output()
        .expect("spawn mw")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// Every dispatchable subcommand. `node` is absent: mw-posix-node's help
/// is covered by its own crate's tests and by the argv[0] test below —
/// here the list drives the "all subcommands answer --help" sweep.
const SUBCOMMANDS: &[&str] = &[
    "node",
    "gateway",
    "update",
    "wsgw",
    "updates",
    "updater",
    "release",
    "robot",
    "key",
    "pki",
    "otel",
    "scraper",
    "ctl",
    "cluster",
    "zenohd",
    "init",
    "sh",
    "mount",
    "umount",
    "fleet",
    "discover",
    "flash",
    "provision",
];

const PLANNED: &[&str] = &["daemon"];

#[test]
fn root_help_exits_zero_and_names_every_command() {
    let out = mw(&["--help"]);
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    for name in SUBCOMMANDS.iter().chain(PLANNED) {
        assert!(text.contains(name), "root help misses '{name}'");
    }
    // `mw help` and `-h` are the same answer.
    assert_eq!(stdout(&mw(&["help"])), text);
    assert_eq!(stdout(&mw(&["-h"])), text);
}

#[test]
fn version_prints_the_crate_version() {
    let out = mw(&["--version"]);
    assert!(out.status.success());
    assert_eq!(stdout(&out), format!("mw {}\n", env!("CARGO_PKG_VERSION")));
}

#[test]
fn no_command_and_unknown_command_exit_2_with_help() {
    for args in [&[][..], &["frobnicate"][..]] {
        let out = mw(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(stderr(&out).contains("USAGE"), "{args:?}");
    }
}

#[test]
fn every_subcommand_answers_help() {
    for name in SUBCOMMANDS {
        let out = mw(&[name, "--help"]);
        assert!(
            out.status.success(),
            "mw {name} --help: {:?}\nstderr: {}",
            out.status,
            stderr(&out)
        );
        assert!(!stdout(&out).is_empty(), "mw {name} --help prints nothing");
    }
}

#[test]
fn planned_commands_are_stubs_that_point_at_the_plan() {
    for name in PLANNED {
        let help = mw(&[name, "--help"]);
        assert!(help.status.success(), "mw {name} --help: {help:?}");
        assert!(stdout(&help).contains("docs/home-infra.md"));
        let run = mw(&[name]);
        assert_eq!(run.status.code(), Some(2), "mw {name}: {run:?}");
        assert!(stderr(&run).contains("docs/home-infra.md"));
    }
}

/// A scratch directory under the target dir, cleaned per test name.
fn scratch(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mw-multicall-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn argv0_dispatch_through_symlink_and_copy() {
    let dir = scratch("argv0");
    // A symlink named after the old binary: how the images will ship it.
    let link = dir.join("mw-posix-node");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_mw"), &link).unwrap();
    let out = Command::new(&link).arg("--help").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out), stdout(&mw(&["node", "--help"])));

    // A copy named mwctl: a renamed download behaves as the old tool.
    let copy = dir.join("mwctl");
    std::fs::copy(env!("CARGO_BIN_EXE_mw"), &copy).unwrap();
    let out = Command::new(&copy).arg("--help").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out), stdout(&mw(&["ctl", "--help"])));

    // zenohd by its own name, help only (the router test is below).
    let zlink = dir.join("zenohd");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_mw"), &zlink).unwrap();
    let out = Command::new(&zlink).arg("--help").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).contains("router"));

    // An unknown argv[0] (the release asset's name) is the dispatcher.
    let asset = dir.join("mw-x86_64-linux");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_mw"), &asset).unwrap();
    let out = Command::new(&asset).arg("--help").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out), stdout(&mw(&["--help"])));
}

#[test]
fn coreutils_applets_run_as_subcommand_and_symlink() {
    // In-process coreutils: echo through the subcommand...
    let out = mw(&["echo", "multicall"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(stdout(&out), "multicall\n");
    // ...and ls through an argv[0] symlink, listing a known directory.
    let dir = scratch("coreutils");
    std::fs::write(dir.join("marker-file"), b"x").unwrap();
    let ls = dir.join("ls");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_mw"), &ls).unwrap();
    let out = Command::new(&ls).arg(&dir).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).contains("marker-file"), "{out:?}");
    // cat --help names the applet, not mw.
    let out = mw(&["cat", "--help"]);
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).contains("cat"), "{out:?}");
    // false propagates its status through the dispatcher.
    assert_eq!(mw(&["false"]).status.code(), Some(1));
}

#[test]
fn zenohd_usage_error_exits_2() {
    let out = mw(&["zenohd", "--bogus"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(stderr(&out).contains("unknown argument"));
}

#[test]
fn zenohd_serves_a_tcp_listener() {
    // A free port, chosen by the OS and released before the router takes
    // it (the usual bind-then-drop race; the window is tiny).
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let endpoint = format!("tcp/127.0.0.1:{port}");
    let mut child = Command::new(env!("CARGO_BIN_EXE_mw"))
        .args(["zenohd", "-l", &endpoint])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Wait for the readiness line, then prove the endpoint accepts.
    let out = child.stdout.take().unwrap();
    let mut lines = BufReader::new(out).lines();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut up = false;
    while Instant::now() < deadline {
        match lines.next() {
            Some(Ok(l)) if l.contains("router") && l.contains("up") => {
                up = true;
                break;
            }
            Some(Ok(_)) => continue,
            _ => break,
        }
    }
    assert!(up, "mw zenohd never reported the router up");
    let connected = TcpStream::connect(("127.0.0.1", port)).is_ok();
    child.kill().unwrap();
    let _ = child.wait();
    assert!(connected, "nothing listening on {endpoint}");
}
