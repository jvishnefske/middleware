//! One application, three deployments.
//!
//! A thermostat written once against the `middleware` traits and wired
//! onto a microcontroller, a POSIX process and an Istio mesh service. The
//! repository README walks through it; this crate is the code it quotes,
//! built and run by CI.
//!
//! * [`messages`]: the three messages, as protobuf (`prost`) and as serde
//!   types (`postcard`).
//! * [`app`]: the application. [`app::Thermostat`] is a pure
//!   [`Handler`](middleware::Handler) with its state in a
//!   [`KvStoreSync`](middleware::kv::KvStoreSync); [`app::run`] serves it
//!   and publishes readings on any node that is a
//!   [`Publisher`](middleware::Publisher) and a
//!   [`Responder`](middleware::Responder), timed by a
//!   [`Clock`](middleware::clock::Clock). Generic over the codec.
//! * `board` (feature `board`): the microcontroller wirings, over a serial
//!   link and over the heap-free Zenoh client. `no_std`, no heap.
//! * `posix` (feature `posix`): a Zenoh session on a tokio runtime.
//! * `mesh` (feature `mesh`): an `mw-service` declaration, which serves
//!   behind an Istio sidecar and renders its own manifests.
//!
//! `examples/three_wirings.rs` runs all of them on loopback.
#![no_std]
#![forbid(unsafe_code)]

#[cfg(any(feature = "posix", feature = "mesh"))]
extern crate std;

pub mod app;
pub mod messages;

#[cfg(feature = "board")]
pub mod board;
#[cfg(feature = "mesh")]
pub mod mesh;
#[cfg(feature = "posix")]
pub mod posix;
