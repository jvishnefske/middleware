//! The host's load, for attributing a timing failure.
//!
//! The rig-owning tests are serialised (`support::serialise` within the
//! mesh binary, and `cargo test` runs one test binary at a time), so when
//! a timing-judged run goes stale the competition came from outside the
//! test process: another build, another agent, a VM. These tests cannot
//! isolate themselves from that, and a stale-tick or dropped-wheels
//! failure on a busy host says nothing about the rung. Reading the load
//! into the failure message lets the reader tell the two apart without
//! re-running anything.
//!
//! Included by `#[path]` from `tests/hil.rs` and `tests/board.rs`, which
//! do not take the mesh support module.

#![allow(dead_code)]

/// The load averages over the run just finished, and the CPU count they
/// are measured against. Linux reads `/proc/loadavg`; elsewhere the load
/// is reported as unknown.
#[must_use]
pub fn load_note() -> String {
    let cpus = std::thread::available_parallelism().map_or(0, std::num::NonZero::get);
    match std::fs::read_to_string("/proc/loadavg") {
        Ok(text) => format!(
            "host load average {} (1/5/15 min) on {cpus} CPUs",
            text.split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join(" / ")
        ),
        Err(_) => format!("host load unknown on {cpus} CPUs"),
    }
}

/// The advice that goes with [`load_note`] in a timing assertion.
pub const TIMING_HINT: &str = "rig tests are serialised, so any load came from outside this \
     test binary; if it is near or above the CPU count, re-run on a quiet host before \
     re-measuring the profile";
