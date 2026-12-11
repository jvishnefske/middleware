//! The `*_cli_main` entries where they are safe to call in-process: help
//! (exit 0), usage errors (exit 2), the mount-table listing, and the
//! errno paths (exit 1) that need no privilege. `ExitCode` has no
//! `PartialEq`, so the assertions compare its `Debug` form. Nothing here
//! spawns children or touches signals, so this binary's tests can run in
//! parallel threads.

use mw_init::{init_cli_main, mount_cli_main, umount_cli_main};
use std::process::ExitCode;

fn s(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

/// `ExitCode` equality via Debug (std gives it no PartialEq).
fn assert_exit(got: ExitCode, want: u8, what: &str) {
    assert_eq!(
        format!("{got:?}"),
        format!("{:?}", ExitCode::from(want)),
        "{what}"
    );
}

#[test]
fn help_exits_zero_everywhere() {
    for flag in ["-h", "--help"] {
        assert_exit(init_cli_main(s(&[flag])), 0, "init");
        assert_exit(mount_cli_main(s(&[flag])), 0, "mount");
        assert_exit(umount_cli_main(s(&[flag])), 0, "umount");
    }
}

#[test]
fn usage_errors_exit_two_everywhere() {
    assert_exit(init_cli_main(s(&["--bogus"])), 2, "init unknown flag");
    assert_exit(init_cli_main(s(&["--config"])), 2, "init --config w/o file");
    assert_exit(mount_cli_main(s(&["-x"])), 2, "mount unknown flag");
    assert_exit(mount_cli_main(s(&["one"])), 2, "mount one positional");
    assert_exit(mount_cli_main(s(&["-t"])), 2, "mount -t w/o type");
    assert_exit(umount_cli_main(s(&[])), 2, "umount w/o target");
    assert_exit(umount_cli_main(s(&["a", "b"])), 2, "umount two targets");
    assert_exit(umount_cli_main(s(&["-x", "/m"])), 2, "umount unknown flag");
}

#[test]
fn mount_without_arguments_lists_the_mount_table() {
    // Prints /proc/self/mounts to (libtest-captured) stdout and succeeds.
    assert_exit(mount_cli_main(vec![]), 0, "mount list");
}

#[test]
fn mount_errno_path_is_exit_one() {
    if mw_init::sys::geteuid() == 0 {
        return; // as root this mount would succeed and shadow /tmp
    }
    // EPERM without CAP_SYS_ADMIN: `mw mount: <errno message>`, exit 1.
    let code = mount_cli_main(s(&["-t", "tmpfs", "tmpfs", "/tmp"]));
    assert_exit(code, 1, "unprivileged mount");
}

#[test]
fn umount_errno_path_is_exit_one() {
    // Not a mount point (and not even a path): ENOENT/EINVAL, exit 1 —
    // safe to run with any privilege.
    let code = umount_cli_main(s(&["/definitely/not/mounted/anywhere"]));
    assert_exit(code, 1, "umount of a non-mount");
    let code = umount_cli_main(s(&["-l", "/definitely/not/mounted/anywhere"]));
    assert_exit(code, 1, "lazy umount of a non-mount");
}

#[test]
fn init_with_an_unreadable_or_bad_config_exits_two_unprivileged() {
    // A directory: read fails (not NotFound), and we are not PID 1.
    assert_exit(init_cli_main(s(&["--config", "/"])), 2, "config is a dir");
    // A file that parses badly.
    let path = std::env::temp_dir().join(format!("mw-init-bad-{}.conf", std::process::id()));
    std::fs::write(&path, "respawn=perhaps\n").unwrap();
    let code = init_cli_main(s(&["--config", path.to_str().unwrap()]));
    std::fs::remove_file(&path).ok();
    assert_exit(code, 2, "bad config, not PID 1");
}
