//! The transport seam: how `mwctl` is pointed at a node, and how the plant
//! loop reaches the payload.
//!
//! # Why one argv prefix is the whole seam
//!
//! The C5 rig reached the node by prepending `--port <host PTY> --timeout
//! 2000` to every `mwctl` invocation. Everything downstream of that — the
//! deploy verbs, the `info` polling, `parse_info` — operates on `mwctl
//! info` *text* and never learns which link carried it. So the difference
//! between the bench rung and the mesh rung is exactly the prefix:
//!
//! | rung | prefix |
//! | --- | --- |
//! | C5 | `--port <host PTY> --timeout 2000` |
//! | C6 | `--zenoh <tls endpoint> --zenoh-tls-dir <creds> --node <id> --timeout <ms>` |
//!
//! [`CtlLink`] is that prefix, as data. It is an **enum, not a trait**:
//! there are exactly two transports, both of them named options of the
//! product's own CLI, and the prefix is pure data with no behaviour to
//! dispatch. Keeping both arms in one place means one test
//! (`c5_argv_is_unchanged` / `c6_argv_names_the_mesh_options`) can pin both
//! argv strings side by side, which is the property that makes this
//! refactor safe: a C5 argv that drifts by one token is a different deploy.
//!
//! # The plant loop's end
//!
//! [`PlantTransport`] is a trait, because here the two ends really do
//! differ in behaviour: [`crate::serial::PlantLink`] is bound to a file
//! descriptor (a `File` plus a blocking reader thread) and cannot drive a
//! mesh loop, while [`crate::mesh::MeshPlantLink`] owns a Zenoh client
//! session and a tokio runtime. `crate::plant::run_plant` takes
//! `&mut dyn PlantTransport` so that **one** plant loop — one wall-clock
//! schedule, one set of HIL-04 statistics, one metric computation — serves
//! both rungs.

use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::HilError;

/// One wheels publication, timestamped at arrival.
///
/// On C5 that is when the chunk carrying the frame was read from the PTY;
/// on C6 when the Zenoh sample left the subscriber's FIFO. Both are the
/// first moment this process could have seen the value, which is what
/// HIL-04 latency measures.
#[derive(Debug, Clone, Copy)]
pub struct WheelsMsg {
    /// When the value arrived here.
    pub at: Instant,
    /// `[w_r, w_l]` in rad/s (the payload's own bytes).
    pub wheels: [f64; 2],
}

/// The plant loop's end of the control loop (module docs).
pub trait PlantTransport {
    /// Publishes little-endian `f64`s on `key` as one publication.
    ///
    /// # Errors
    ///
    /// Transport-specific; `key` that is not a valid middleware key is
    /// [`HilError::Deploy`].
    fn publish_f64s(&mut self, key: &str, values: &[f64]) -> Result<(), HilError>;

    /// Collects every wheels publication arriving before `deadline`,
    /// sleeping in between. Returns at the deadline.
    ///
    /// # Errors
    ///
    /// Transport-specific; a link that has gone away must error rather
    /// than let the loop free-run without a device.
    fn wheels_until(&mut self, deadline: Instant) -> Result<Vec<WheelsMsg>, HilError>;

    /// Wheels publications seen with a wrong payload length (diagnostic;
    /// reported in the HIL-04 statistics).
    fn malformed_wheels(&self) -> u32;
}

/// How `mwctl` is pointed at the node, as the argv prefix every
/// invocation carries (module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtlLink {
    /// C5: the host end of a `socat` PTY pair.
    Serial {
        /// The host PTY `mwctl --port` opens.
        port: PathBuf,
        /// `--timeout`, milliseconds.
        timeout_ms: u32,
    },
    /// C6: a Zenoh client session through a mutual-TLS router.
    Mesh {
        /// `--zenoh`: a `tls/host:port` locator. TLS parameters are
        /// attached only to endpoints starting with `tls/`
        /// (`middleware::zenoh::tls_endpoint`), so a `tcp/` locator here
        /// would connect unencrypted with `--zenoh-tls-dir` ignored.
        endpoint: String,
        /// `--zenoh-tls-dir`: a directory holding `ca`, `cert`, `key`.
        creds: PathBuf,
        /// `--node`: the node id, so exactly one node answers.
        node_id: String,
        /// `--timeout`, milliseconds.
        timeout_ms: u32,
    },
}

/// The C5 `--timeout`: what the M5 rig has always passed. Changing it
/// would change the deploy under test, so it is pinned by
/// `c5_argv_is_unchanged`.
pub const SERIAL_TIMEOUT_MS: u32 = 2000;

/// The C6 `--timeout`.
///
/// Measured, not guessed: on the rig of `crates/aluda-hil/tests/mesh.rs`
/// (a `zenohd` 1.10.1 container on loopback, mutual TLS, one router hop)
/// an `mwctl info` query answers in well under 100 ms once the node is up,
/// but a `sys/loader/commit` makes the node hash the image and a
/// `sys/payload/start` makes it instantiate the module, and those are the
/// slow verbs. `mwctl`'s own `zlink` gives the erasing verbs 8 s on any
/// transport (`SLOW_QUERY_TIMEOUT`), so 8000 ms here keeps the rig's
/// budget no tighter than the tool's own and leaves the *rig's*
/// [`crate::ctl::POLL_BUDGET`] as the thing that bounds a hung deploy.
pub const MESH_TIMEOUT_MS: u32 = 8000;

impl CtlLink {
    /// The C5 link on `port` with the pinned timeout.
    #[must_use]
    pub fn serial(port: &Path) -> Self {
        CtlLink::Serial {
            port: port.to_path_buf(),
            timeout_ms: SERIAL_TIMEOUT_MS,
        }
    }

    /// The C6 link to `node_id` through `endpoint` with `creds`.
    #[must_use]
    pub fn mesh(endpoint: &str, creds: &Path, node_id: &str) -> Self {
        CtlLink::Mesh {
            endpoint: endpoint.to_owned(),
            creds: creds.to_path_buf(),
            node_id: node_id.to_owned(),
            timeout_ms: MESH_TIMEOUT_MS,
        }
    }

    /// The argv prefix (module docs). Token for token what the rung's
    /// `mwctl` invocation starts with.
    #[must_use]
    pub fn prefix(&self) -> Vec<String> {
        match self {
            CtlLink::Serial { port, timeout_ms } => vec![
                "--port".to_owned(),
                port.display().to_string(),
                "--timeout".to_owned(),
                timeout_ms.to_string(),
            ],
            CtlLink::Mesh {
                endpoint,
                creds,
                node_id,
                timeout_ms,
            } => vec![
                "--zenoh".to_owned(),
                endpoint.clone(),
                "--zenoh-tls-dir".to_owned(),
                creds.display().to_string(),
                "--node".to_owned(),
                node_id.clone(),
                "--timeout".to_owned(),
                timeout_ms.to_string(),
            ],
        }
    }

    /// The rung this link closes the loop at: `"C5"` or `"C6"`.
    #[must_use]
    pub fn rung(&self) -> &'static str {
        match self {
            CtlLink::Serial { .. } => "C5",
            CtlLink::Mesh { .. } => "C6",
        }
    }

    /// The transport name the evidence record carries.
    #[must_use]
    pub fn transport(&self) -> &'static str {
        match self {
            CtlLink::Serial { .. } => "serial-pty",
            CtlLink::Mesh { .. } => "zenoh-mtls",
        }
    }

    /// The router endpoint, for the rungs that have one.
    #[must_use]
    pub fn router_endpoint(&self) -> Option<&str> {
        match self {
            CtlLink::Serial { .. } => None,
            CtlLink::Mesh { endpoint, .. } => Some(endpoint),
        }
    }

    /// The node id this link names, for the rungs that name one.
    ///
    /// C5 does not: a PTY reaches exactly one node, so the M5 rig never
    /// passed `--node`.
    #[must_use]
    pub fn node_id(&self) -> Option<&str> {
        match self {
            CtlLink::Serial { .. } => None,
            CtlLink::Mesh { node_id, .. } => Some(node_id),
        }
    }
}
