//! `mw-scraper`: finds pages on the web with Selenium and Chromium. The
//! command itself lives in the library ([`mw_scraper::cli_main`],
//! `src/app.rs`) so the multicall binary can run it too; this is the
//! standalone entry point.

fn main() -> std::process::ExitCode {
    mw_scraper::cli_main(std::env::args().skip(1).collect())
}
