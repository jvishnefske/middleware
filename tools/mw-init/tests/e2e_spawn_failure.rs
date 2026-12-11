//! An unprivileged end-to-end of the spawn-failure path: a service whose
//! program does not exist. The supervisor treats the failed start as an
//! instant exit with 127 (the shell's command-not-found convention);
//! with `respawn=never` it gives up and exits 127.
//!
//! One test, alone in its own file: the supervisor sweeps `waitpid(-1)`,
//! which must not race another test's children in the same process.

use mw_init::init_cli_main;
use std::process::ExitCode;

#[test]
fn supervisor_exits_127_when_the_program_is_missing() {
    let path = std::env::temp_dir().join(format!("mw-init-e2e-{}.conf", std::process::id()));
    std::fs::write(
        &path,
        "run=/definitely/not/a/program --with args\nrespawn=never\n",
    )
    .unwrap();
    let code = init_cli_main(vec!["--config".into(), path.to_str().unwrap().into()]);
    std::fs::remove_file(&path).ok();
    assert_eq!(
        format!("{code:?}"),
        format!("{:?}", ExitCode::from(127)),
        "a service that cannot start counts as exit 127"
    );
}
