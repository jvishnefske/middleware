//! The `mw-gateway` binary: a thin shim over [`mw_gateway::cli_main`]
//! (`boot`), so a multicall binary runs the same body.
#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    mw_gateway::cli_main(std::env::args().skip(1).collect())
}
