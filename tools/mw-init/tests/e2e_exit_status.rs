//! An unprivileged end-to-end of the supervisor's status propagation:
//! `respawn=never` with one *external* failing service (`/bin/sh -c
//! false`, exit 1 — /bin/sh is guaranteed even on NixOS). `mw init`
//! must exit with the last service's status.
//!
//! One test, alone in its own file: the supervisor sweeps `waitpid(-1)`,
//! which must not race another test's children in the same process.

use mw_init::init_cli_main;
use std::process::ExitCode;

#[test]
fn supervisor_propagates_a_failing_external_service_status() {
    let path = std::env::temp_dir().join(format!("mw-init-e2e-{}.conf", std::process::id()));
    std::fs::write(&path, "run=/bin/sh -c false\nrespawn=never\n").unwrap();
    let code = init_cli_main(vec!["--config".into(), path.to_str().unwrap().into()]);
    std::fs::remove_file(&path).ok();
    assert_eq!(
        format!("{code:?}"),
        format!("{:?}", ExitCode::from(1)),
        "`sh -c false` exits 1, and so must the supervisor"
    );
}
