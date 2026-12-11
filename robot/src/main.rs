//! The `mw-robot` binary: a thin shim over [`mw_robot::cli_main`] (`boot`),
//! so a multicall binary runs the same body.
#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    mw_robot::cli_main(std::env::args().skip(1).collect())
}
