//! Transport-agnostic messaging middleware.
//!
//! One set of traits — [`Publisher`], [`Subscriber`], [`Requester`],
//! [`Gather`] and [`Responder`], plus [`discovery::Announce`] and
//! [`discovery::Browse`] — is implemented by several transports, so
//! application code written against the traits runs unchanged on a
//! microcontroller talking BLE or on a cloud service talking Zenoh or gRPC
//! inside an Istio mesh.
//!
//! # Layers
//!
//! * [`key`] — validated, transport-neutral addresses (`sensor/temperature`).
//! * [`kv`] — persistence: the [`kv::KvStore`] key-value trait (revisions,
//!   compare-and-swap, ordered paged scans) and its blocking twin
//!   [`kv::KvStoreSync`]; the heap-free [`kv::table::KvTable`], the remote
//!   store over any transport ([`kv::remote`], [`kv::wire`]) (always built,
//!   `no_std`), and the durable `kv::file::FileKv` log (`kv-file`).
//! * [`transport`] — byte-level traits (the 0.5 contract: request metadata
//!   and options, gather, declared delivery, gaps, split; 0.6 adds W3C
//!   trace context and request ids to requests). Every call takes
//!   caller-owned buffers, so implementations need no heap. The in-process
//!   backend `transport::memory` needs `memory`.
//! * [`dedup`] — duplicate suppression and gap counting over 8-bit
//!   wrapping sequence numbers (always built, pure).
//! * [`discovery`] — service records, the `Announce` / `Browse` traits, the
//!   pure [`discovery::Directory`] cache and pub/sub beacons (always built,
//!   pure). Backends: `beacon::PubSubDiscovery` over any pub/sub link,
//!   `zenoh::ZenohDiscovery`, `mdns::announce::MdnsAnnouncer` and
//!   `mdns::socket::MdnsSocket`, `dns::unicast::UnicastDnsSd`, and gRPC
//!   health (`grpc::GrpcAnnouncer`, `grpc::mesh::MeshBrowse`).
//! * [`dns`] — the DNS message codec, decode and encode (always built,
//!   pure); unicast DNS-SD in `dns::unicast` needs `dns-sd`.
//! * [`codec`] — [`Codec`] turns typed messages into bytes; [`typed::Client`]
//!   combines a transport with a codec, [`typed::TypedHandler`] serves typed
//!   requests and [`typed::TypedBrowser`] decodes typed service descriptions.
//! * [`serial`] — COBS-framed wire format for byte streams (always built, pure);
//!   its async `SerialLink` transport needs the `serial` feature.
//! * [`loader`] — system keys and the pure state machine for installing WASM
//!   payloads on a device over any transport; [`loader::trust`] holds the
//!   signed-payload wire types and rules (its crypto needs `trust`).
//! * [`wasm_abi`] — the import/export contract between payloads and firmware.
//! * [`fw_ota`] — A/B firmware update for the RP2350 (always built, pure):
//!   the `sys/fw/*` wire format, the update state machine, the IMAGE_DEF
//!   parser, the persisted record and the `FwPlatform` hardware seam; its
//!   shell `fw_ota::service` needs `trust`, its bootrom model
//!   `fw_ota::sim` needs `fw-sim` (host only).
//! * [`stream`] — chunked frame streams over keys (always built, pure): the
//!   chunk wire format, the source chunker, the sink state machine, a test
//!   pattern and looped stored frames (the fake JPEG camera), behind the
//!   ABI 4 DMA routes.
//! * [`rpc`] — request/response over a datagram radio (always built, pure):
//!   the ESP-NOW request and response frames, the requester's retry rule
//!   and the responder's duplicate suppression, bound to a SHA-256 digest
//!   of each request (`loader::sha256`, always built over `sha2`'s block
//!   function); `espnow::rpc` runs them
//!   over an ESP-NOW radio.
//! * [`zenoh_wire`] — the middleware's Zenoh attachments, reply-error
//!   payloads and reserved key expressions (always built, pure, `no_std`):
//!   shared by the host backend (as `zenoh::wire`) and the board client
//!   `zenoh_lite`, so both write the same bytes.
//! * [`crc`] — CRC-16 for frames, CRC-32 for payload images, CRC-8 for the
//!   SMBus Packet Error Code.
//! * [`clock`] — the [`clock::Clock`] seam (milliseconds and waiting) and
//!   [`datagram`] — the [`datagram::Datagram`] UDP seam (always built,
//!   `no_std`): the board Zenoh client and the mDNS shells take time and
//!   sockets from them.
//! * [`mdns`] — mDNS constants and the DNS-SD message format (re-exported
//!   from [`dns`]); its querier (a [`discovery::Browse`]) and announcer (a
//!   [`discovery::Announce`]) are generic over the seams with `mdns-core`,
//!   bound to tokio with `mdns` and to embassy-net with `mdns-embassy`.
//! * Backends, each behind a cargo feature:
//!
//! | feature    | module      | target            | needs                     |
//! |------------|-------------|-------------------|---------------------------|
//! | `ble`      | `ble`       | `no_std`, no heap | a radio binding (traits)  |
//! | `serial`   | `serial::link` | `no_std`, no heap | `embedded-io-async`    |
//! | `espnow`   | `espnow`    | `no_std`, no heap | a radio binding (trait)   |
//! | `smbus`    | `smbus`     | `no_std`, no heap | `embedded-hal(-async)` 1.0 master, an `I2cTarget` adapter, a `Clock` |
//! | `trust`    | `loader::trust` checks, image hashing, `fw_ota::service` | `no_std`, no heap | ed25519-dalek (verify only), p256 |
//! | `secure-chip` | `secure_chip::SecureChip`, the key custody trait | `no_std`, no heap | none |
//! | `fw-sim`   | `fw_ota::sim` | `std`         | `trust`; the in-memory RP2350 bootrom and flash model for tests |
//! | `cam-fixtures` | `stream::frames::fixtures` | `no_std`, no heap | 53 KB of baked JPEG frames (`fixtures/cam`) |
//! | `zenoh`    | `zenoh`     | `std`             | tokio, zenoh              |
//! | `zenoh-lite` | `zenoh_lite` | `no_std`, no heap | `embedded-io-async`; Zenoh 1.x client over one TCP stream |
//! | `mtls-lite` | `mtls_lite` | `no_std`, no heap | `zenoh-lite`, `secure-chip`, embedded-tls, p256, p384 (the offline root's curve, verify only); mTLS to the mesh router from a board |
//! | `grpc`     | `grpc`      | `std`             | tokio, tonic              |
//! | `istio`    | `grpc::istio`, `grpc::mesh` | `std` | `grpc`                |
//! | `mdns-core` | `mdns::socket`, `mdns::announce`, `mdns::origin` (generic shells) | `no_std`, no heap | the `Datagram` and `Clock` seams |
//! | `mdns`     | `mdns::host`, the builders | `std` | `mdns-core`, tokio, socket2 |
//! | `mdns-embassy` | `mdns::embassy_seam` | `no_std`, no heap | `mdns-core`, embassy-net, embassy-time |
//! | `dns-sd`   | `dns::unicast` | `std`          | tokio, getrandom          |
//! | `memory`   | `transport::memory` | `std`     | tokio (timers); for tests and examples |
//! | `kv-file`  | `kv::file`  | `std`             | the filesystem; no extra crates |
//! | `udp`      | `udp::UdpTransport` | `std`     | tokio (net, timers); one raw frame per datagram |
//! | `postcard` | `codec::postcard` | `no_std`    | serde                     |
//! | `prost`    | `codec::prost`    | `no_std` + `alloc` | prost              |
//!
//! With no features the crate is `#![no_std]`, allocation free and builds for
//! `thumbv6m-none-eabi`. Enabling `zenoh`, `grpc`, `mdns`, `dns-sd`,
//! `memory` or `udp` turns on `std`; the
//! embedded features never do, so firmware never links cloud dependencies and
//! cloud builds never compile the BLE stack unless asked.
//!
//! `README.md` tabulates what each backend supports (delivery, timeouts,
//! node targeting, gather, caller identity, discovery, gaps), and
//! `examples/discover_and_call.rs` runs discovery and calls across Zenoh,
//! mDNS, unicast DNS-SD and gRPC on loopback.
#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]
#![allow(async_fn_in_trait)]

pub mod clock;
pub mod codec;
pub mod crc;
pub mod datagram;
pub mod dedup;
pub mod discovery;
pub mod dns;
pub mod fw_ota;
pub mod key;
pub mod kv;
pub mod loader;
pub mod mdns;
pub mod native;
pub mod os_ab;
pub mod rpc;
pub mod secure_chip;
pub mod serial;
pub mod stream;
pub mod transport;
pub mod typed;
pub mod udp;
pub mod wasm_abi;
pub mod zenoh_wire;

#[cfg(feature = "ble")]
pub mod ble;
#[cfg(feature = "espnow")]
pub mod espnow;
#[cfg(feature = "grpc")]
pub mod grpc;
#[cfg(feature = "mtls-lite")]
pub mod mtls_lite;
#[cfg(feature = "smbus")]
pub mod smbus;
#[cfg(feature = "zenoh")]
pub mod zenoh;
#[cfg(feature = "zenoh-lite")]
pub mod zenoh_lite;

pub use clock::Clock;
pub use codec::Codec;
pub use key::{AsKey, Filter, Key, KeyBuf, KeyError, KeyFilter, KeyFilterBuf};
pub use transport::{
    Delivery, Flow, Gather, Handler, HandlerError, Limits, Overflow, Publisher, Reply, Request,
    RequestId, RequestMeta, RequestOptions, Requester, Responder, Sample, SampleMeta, SenderId,
    Split, Subscribe, Subscriber, Target, TraceParent,
};
