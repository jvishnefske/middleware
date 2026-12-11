//! An unprivileged end-to-end of the supervisor: `respawn=never` with one
//! short-lived *internal* service (`run=--list`, i.e. `/proc/self/exe
//! --list` — this very test binary, whose libtest exits 0 at once). Not
//! PID 1, so `mw init` skips the mounts and, once the service has exited
//! and been reaped, returns the service's status.
//!
//! One test, alone in its own file: the supervisor blocks signals on its
//! thread and sweeps `waitpid(-1)`, which must not race another test's
//! children in the same process. The missed-SIGCHLD case (delivery to an
//! unblocked harness thread) is covered by the loop's 1 s wake-up sweep.

use mw_init::init_cli_main;
use std::process::ExitCode;

#[test]
fn supervisor_runs_one_internal_service_and_exits_with_its_status() {
    let path = std::env::temp_dir().join(format!("mw-init-e2e-{}.conf", std::process::id()));
    std::fs::write(
        &path,
        "# one short-lived internal service\nrun=--list\nrespawn=never\nrespawn_delay_ms=10\n",
    )
    .unwrap();
    let code = init_cli_main(vec!["--config".into(), path.to_str().unwrap().into()]);
    std::fs::remove_file(&path).ok();
    assert_eq!(
        format!("{code:?}"),
        format!("{:?}", ExitCode::from(0)),
        "`/proc/self/exe --list` exits 0, and so must the supervisor"
    );
}
