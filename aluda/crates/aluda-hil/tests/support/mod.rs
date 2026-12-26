//! Shared rig support for the C6 mesh tests.
//!
//! Split three ways so that the pure parts can be tested without a
//! container runtime: [`pki`] mints certificates, [`router_config`] derives
//! the router's configuration from middleware's own, and [`mesh_rig`] is
//! the only part that needs docker.

#![allow(dead_code)]

pub mod host;
pub mod mesh_rig;
pub mod pki;
pub mod router_config;

/// Serialises the rigs.
///
/// `crates/aluda-hil/tests/hil.rs` warns that HIL tests must not run
/// concurrently: they share `target/aluda-hil/images` (built on demand) and
/// they contend for wall-clock accuracy, which is the thing a C5/C6 verdict
/// measures. Nothing enforced it, and a second `#[test]` in a second test
/// binary would have been enough to break it — within a binary `cargo test`
/// runs tests on a thread pool.
///
/// Two things now enforce it:
///
/// * this mutex, which every rig-owning test takes for its whole body, so
///   the mesh tests are serial with each other;
/// * the evidence path is per rung (`evidence::file_name`), so a C5 record
///   and a C6 record of the same test case are different files even if the
///   two binaries ever did overlap.
///
/// `cargo test` runs one test *binary* at a time, so `tests/hil.rs` and
/// `tests/mesh.rs` are already serial with respect to each other; this
/// mutex is what makes the mesh binary's own tests serial.
///
/// What no lock here can serialise is the rest of the host. A loaded
/// machine (a build, another agent's test run) stretches the pose→wheels
/// round trip past Ts and TC-1 goes stale with no other rig running; the
/// timing assertions therefore print [`host::load_note`] so such a failure
/// is attributable without a re-run.
pub static RIG: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Takes [`RIG`], recovering from a previous test's panic (a poisoned lock
/// would otherwise cascade one failure into every later test).
pub fn serialise() -> std::sync::MutexGuard<'static, ()> {
    RIG.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
