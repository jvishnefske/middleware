//! `mw-wsgw`: the browser's way onto the mesh.
//!
//! A page cannot be a mesh peer. It has no sockets to give a zenoh client,
//! no way to present a client certificate from a non-extractable
//! `CryptoKey`, and putting a reverse proxy in front of the router would
//! replace a default-deny ACL with "whatever the proxy decides". The
//! alternatives, and why each was rejected, are in aluda's
//! `docs/fleet-rung.md` §10.1–10.3.
//!
//! So this endpoint terminates the browser's connection and speaks the
//! mesh on its own behalf, holding a normal `tool-<name>` mTLS identity as
//! a zenoh **client** (zenoh 1.10 does not relay between two peers of one
//! router, so a tool that reaches a node through a hub must be a client).
//!
//! # The one property that matters
//!
//! **It never signs anything.** The 54-byte commit signature and the
//! binding signature are made in the page by a key the page itself cannot
//! read, and pass through here opaque — this endpoint parses a frame only
//! far enough to read a key and a correlation id. A compromised endpoint
//! can deny service, read telemetry and lie to the operator; it **cannot**
//! change what a node runs, because the node verifies every deploy against
//! the key *it* pinned. That is what keeps M8's trust model intact across
//! M9, and it is the property every other shape of this loses.
//!
//! Two consequences worth stating plainly:
//!
//! * The attributable identity in an evidence record stays the payload
//!   signing key's fingerprint. The OIDC subject and this endpoint's name
//!   are *transport-asserted*, with `authenticated_by_node: false` — the
//!   node never learns either. Writing the OIDC subject down as though the
//!   node had authenticated it would be a lie in an evidence record.
//! * [`policy`] refuses `sys/trust/**` by classification rather than by
//!   omission. Claiming a node needs presence, and no configuration
//!   mistake should be able to open it.
//!
//! # The protocol is the product's own
//!
//! After the upgrade the socket carries COBS-delimited
//! `middleware::serial::frame` runs as binary messages — byte for byte
//! what a UART carries ([`proto`] opens the session with a small versioned
//! envelope first). The page therefore reuses `web/src/device/client.ts`
//! and `web/src/device/upload.ts` unchanged behind a `PortLike` adapter,
//! so there is exactly **one** implementation of the upload sequence, in
//! one place, tested on both sides. A second protocol here would be a
//! second thing to get wrong in an authorisation boundary.
//!
//! # Layout
//!
//! The logic is in pure modules and the async shell is thin, which is both
//! how it gets tested and how it stays inside the workspace's coverage
//! floor:
//!
//! | module | what |
//! | --- | --- |
//! | [`policy`] | which keys a page may reach, and which are never forwarded |
//! | [`auth`] | the OIDC bearer check, over an injectable introspection client |
//! | [`proto`] | the versioned session envelope |
//! | [`frames`] | cutting a request out of a byte stream, and answering it |
//! | [`limits`] | the bounds: rate, in-flight, idle, message size |
//! | [`mesh`] | the zenoh client session, and one query per request |
//! | [`metrics`] | counters and their text exposition |
//! | [`ticket`] | the one-time ticket, because a browser cannot set a header on a WebSocket handshake |
//! | [`session`] | one connection's state machine, over a socket, a clock and a node it can be given fakes of |
//! | [`server`] | the `axum` wiring: four routes, the introspection client, and the structured log |
//! | [`boot`] | the entry ([`cli_main`]): the environment, the runtime, the probes, serve — shared by the `mw-wsgw` bin and the multicall `mw` executable |

#![forbid(unsafe_code)]

pub mod auth;
pub mod boot;
pub mod frames;
pub mod limits;
pub mod mesh;
pub mod metrics;
pub mod policy;
pub mod proto;
pub mod server;
pub mod session;
pub mod ticket;

pub use boot::cli_main;
