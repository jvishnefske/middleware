//! `mw-pki` binary: a thin shim over [`mw_pki::cli_main`], which parses
//! the command line and runs one command (the multicall binary `mw`
//! calls the same function). Exit status: 0 success (`--help` included),
//! 1 failure.

use std::process::ExitCode;

fn main() -> ExitCode {
    mw_pki::cli_main(std::env::args().skip(1).collect())
}
