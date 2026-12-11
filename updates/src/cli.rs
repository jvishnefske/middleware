//! The binaries' entry points as library functions.
//!
//! The multicall `mw` executable calls a binary's logic as a function, so
//! each bin's `main` is a one-line shim over its entry here:
//! [`updates::updates_cli_main`], [`updater::updater_cli_main`] and
//! [`release::release_cli_main`] take argv after the program name and
//! return the process's exit code. `-h`/`--help` as the first argument
//! prints the usage to stdout and succeeds; everything else behaves as
//! the bins always did, on the same runtime.

pub mod release;
pub mod updater;
pub mod updates;

/// The runtime the bins' `#[tokio::main(flavor = "multi_thread",
/// worker_threads = 2)]` built, spelled out because the entries are
/// synchronous functions. The panic message is the macro's own.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("Failed building the Runtime")
}
