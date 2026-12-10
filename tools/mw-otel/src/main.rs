//! `mw-otel-bridge`: a Zenoh node that exports what the boards on its
//! network say, over OTLP. The command itself lives in the library
//! ([`mw_otel::cli_main`], `src/app.rs`) so the multicall binary can run
//! it too; this is the standalone entry point.

fn main() -> std::process::ExitCode {
    mw_otel::cli_main(std::env::args().skip(1).collect())
}
