//! `mwctl` binary: one call into the library's application module.
//!
//! Everything — parsing, the transports, the commands, the typed exit
//! statuses — lives in [`mwctl::app`] (entered through [`mwctl::cli_main`]),
//! so a multicall binary can carry the same command surface as `mw ctl ...`
//! while this standalone binary keeps behaving identically.

use std::process::ExitCode;

fn main() -> ExitCode {
    mwctl::cli_main(std::env::args().skip(1).collect())
}
