//! `mw-wsgw`: a shim over [`mw_wsgw::cli_main`] (crate `mw_wsgw`, module
//! `boot`), so this binary and the multicall `mw` executable share one
//! implementation.
#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    mw_wsgw::cli_main(std::env::args().skip(1).collect())
}
