//! `mw-key` binary: a thin shim over [`mw_key::cli_main`], which parses
//! the command line and runs one command (the multicall binary `mw`
//! calls the same function). Exit status: 0 success, 1 failure (or a
//! signature that does not verify), 2 usage error.

use std::process::ExitCode;

fn main() -> ExitCode {
    mw_key::cli_main(std::env::args().skip(1).collect())
}
