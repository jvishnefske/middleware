//! `mw-updater`: a shim over [`mw_updates::updater_cli_main`] (crate
//! `mw_updates`, module `cli::updater`), so this binary and the multicall
//! `mw` executable share one implementation.
#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    mw_updates::updater_cli_main(std::env::args().skip(1).collect())
}
