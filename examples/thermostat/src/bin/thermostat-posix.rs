//! The thermostat as a Linux daemon: see `mw_example_thermostat::posix`.
//!
//! ```sh
//! MW_ZENOH_ROUTER=tcp/192.0.2.10:7447 THERMOSTAT_STATE=/var/lib/thermostat/kv thermostat-posix
//! ```
#![forbid(unsafe_code)]

use std::process::ExitCode;

use middleware::codec::prost::Prost;
use mw_example_thermostat::posix::{Settings, daemon};

fn main() -> ExitCode {
    let run = Settings::from_env(&|name| std::env::var(name).ok()).and_then(|settings| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("runtime: {e}"))?
            .block_on(daemon(settings, Prost))
    });
    match run {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("thermostat-posix: {e}");
            ExitCode::FAILURE
        }
    }
}
