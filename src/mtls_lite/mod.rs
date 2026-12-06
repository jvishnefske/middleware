//! Mutual TLS for boards (feature `mtls-lite`, `no_std`, no heap): what an
//! MCU needs to join the mesh router (`tls/<host>:<port>`, client
//! certificates from the mesh CA) with its own key.
//!
//! * [`csr`] — `sys/cert/csr`: a PKCS#10 request for the chip's key, made
//!   and signed on the board (PEM).
//! * [`identity`] — `sys/cert/install`: the router and the signed chain,
//!   checked against the board's name and key before they are kept, and the
//!   record they are kept in.
//! * [`tls`] — the TLS 1.3 client's provider: the installed trust anchor as
//!   the only root, the router's name, server certificates only; the
//!   board's certificate and CertificateVerify by its chip. A
//!   `TlsConnection` is an `embedded-io-async` stream, so `zenoh_lite` runs
//!   over it unchanged.
//! * [`flash_key`] — a `SecureChip` with the key in plain flash (no
//!   protection: see there).
//!
//! The certificate profile is `mw-pki`'s: P-256 keys with
//! ecdsa-with-SHA256, the board's CN `kd240-<node id>` with clientAuth, the
//! router's DNS SAN with serverAuth, a CA with basicConstraints cA. The one
//! exception is the offline root (docs/pki-three-layer.md), which is P-384
//! with ecdsa-with-SHA384; [`x509`] takes that pair as well, because a
//! board that trusts the root checks the issuing CA's signature by it.

pub mod csr;
pub mod der;
pub mod flash_key;
pub mod identity;
pub mod pem;
pub mod tls;
pub mod x509;

#[cfg(test)]
mod test_chain;

pub use identity::{Identity, IdentityError};
