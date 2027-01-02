//! Lowering from the aluda IR to a middleware wasm payload.
//!
//! The intended pipeline is `aluda-model` → `aluda-ir` → **aluda-lower** →
//! `wire-core`, which checks the wiring and compiles it to a middleware
//! WASM payload (ABI 10). The ABI contract this crate builds against is
//! pinned in `docs/middleware-pin.md` — we pin the contract, not a commit.
//!
//! Two routes:
//!
//! * [`component`] compiles a component written in equations. No compiler
//!   runs: its step is already a `wire_core::real::Program`, which the
//!   simulator interprets and `wire-core` writes out as WebAssembly
//!   operation for operation, so what runs on a node is what was simulated
//!   and proved, and a web page can build it.
//! * [`payload_gen`] generates a `no_std` crate around
//!   `aluda-robot-core`, which `aluda-codegen-wasm` compiles to the
//!   template image of the reference robot (`docs/payload-image.md`).

pub mod component;
pub mod payload_gen;

pub use component::{Image, LowerError, lower};
