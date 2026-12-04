//! Claiming a node over the network and the node's own record: the shared
//! store in [`mw_gateway::provision`], under this crate's old path.
//!
//! A standalone gateway claims a serial-attached MCU the same way, so the
//! store, the root CLI and the node record live in `mw-gateway` and are
//! re-exported here: `crate::provision::PROPOSE`, `fingerprint` and `cli`
//! keep working, as does `mw_posix_node::provision` for callers outside.

pub use mw_gateway::provision::*;
