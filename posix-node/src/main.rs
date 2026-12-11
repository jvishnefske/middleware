//! The `mw-posix-node` binary: a thin shim over [`mw_posix_node::cli_main`]
//! (`app`), so a multicall binary runs the same body.
#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    mw_posix_node::cli_main(std::env::args().skip(1).collect())
}
