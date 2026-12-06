//! A real `mw-posix-node` as a child process, connected to the rig's
//! router as a mutual-TLS client.
//!
//! Not a fake and not an in-process stand-in: `docs/wsgw.md` §8 names two
//! gates that are each silent — the router's ACL, and whether the node
//! *serves* the key at all ([`mw_posix_node::sysnode::keys_served`]) — and
//! only a real node has the second one. A test against a stand-in that
//! answered everything would pass while the deployed endpoint timed out.
//!
//! The node is configured entirely through its environment; it takes no
//! flag for any of this ([`mw_posix_node::config`]):
//!
//! | variable | why the rig sets it |
//! |---|---|
//! | `MW_ZENOH_ROUTER` | the rig's `tls/127.0.0.1:<port>` locator |
//! | `MW_ZENOH_TLS_DIR` | the node's own `ca`/`cert`/`key` from the rig's PKI |
//! | `MW_POSIX_NODE_NODE_ID` | the 16 hex digits the node's certificate CN carries, so the ACL subject and the routing key agree |
//! | `MW_POSIX_NODE_STATE` | a fresh scratch directory: the payload store and the trust record, locked while the node runs, so no run inherits another's claim |
//! | `MW_GATEWAY_STATE` | the gateway's control counter, kept beside it |
//! | `MW_GATEWAY_SYS_ALLOW` | `sys/payload/binding` beside the three defaults — see below |
//!
//! `MW_ZENOH_LISTEN` is deliberately left unset: the node is a pure
//! client, it listens on nothing, and it only connects out to the router.
//!
//! # `MW_GATEWAY_SYS_ALLOW`, and the second silent gate
//!
//! `docs/wsgw.md` §8 states the measured consequence: a posix-node with
//! the default allowlist serves `sys/info`, `sys/manifest`,
//! `sys/node/status` and the six deploy keys — but **not
//! `sys/payload/binding`**, which the router's ACL permits and for which
//! the node declares no responder. Reading a binding back therefore needs
//! that key added to the node's allowlist, and a rig that left it out
//! would make any test of `mwctl binding` or of the endpoint's binding
//! path time out for a reason nothing logs. Four of the eight
//! `MAX_SYS_ALLOW` slots are used, so a caller can still add its own.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use super::wait_until;

/// How long the rig waits for the node to answer `sys/info` through the
/// router. Generous because it covers a debug-build process start, a
/// mutual-TLS handshake and the node's queryable declarations, and polled
/// rather than slept.
const READY_BUDGET: Duration = Duration::from_secs(90);

/// The gateway allowlist the rig gives the node. See the module docs.
pub const SYS_ALLOW: &str = "sys/info,sys/log,sys/manifest,sys/payload/binding";

/// The binaries the rig runs, and where they are.
#[derive(Debug, Clone)]
pub struct Tools {
    /// The repository root, which is also the cargo workspace root.
    pub repo: PathBuf,
    /// `target/debug/mw-posix-node`.
    pub node: PathBuf,
    /// `target/debug/mwctl`, built with the `zenoh` feature.
    pub mwctl: PathBuf,
}

impl Tools {
    /// The tool paths for `repo`, honouring `CARGO_TARGET_DIR`.
    pub fn new(repo: &Path) -> Self {
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| repo.join("target"), PathBuf::from)
            .join("debug");
        Tools {
            repo: repo.to_path_buf(),
            node: target.join("mw-posix-node"),
            mwctl: target.join("mwctl"),
        }
    }

    /// Builds whichever of the two binaries is missing.
    ///
    /// Cargo comes from `$CARGO` — cargo sets it for the processes it
    /// spawns, so the test runner's own cargo is reused — and falls back
    /// to `cargo` on `PATH`. It is deliberately *not* `nix develop -c
    /// cargo`: the dev shell is how cargo got onto `PATH` in the first
    /// place, so by the time this test runs it is already there, and CI's
    /// `ubuntu-latest` has no `nix` at all.
    ///
    /// # The environment scrub, and why it matters
    ///
    /// The test run's own build environment is removed first, exactly as
    /// aluda's `MiddlewareTools::build` does. These are tools the rig
    /// *runs*, not code under test: under `cargo llvm-cov` the inherited
    /// `RUSTFLAGS` would build them with `-C instrument-coverage`, which
    /// both slows the node down — threatening the latency figures
    /// `docs/wsgw.md` §7 reports — and merges the node's counters into
    /// this repository's coverage report, inflating it with lines no test
    /// here exercises. `CARGO_BUILD_TARGET` and the `RUSTC_*` wrappers go
    /// for the same reason: a cross target or a wrapper meant for the
    /// crate under test would produce a binary this host cannot run.
    ///
    /// `mwctl` is built **with `--features mwctl/zenoh`** because the
    /// feature is off by default and `mwctl` is one file: a default build
    /// and a feature build overwrite each other, and a default one fails
    /// at the point of use with "built without Zenoh", long after the rig
    /// has called the router reachable.
    ///
    /// # Errors
    ///
    /// A string with cargo's stderr when the build fails, or naming the
    /// binary that is still missing afterwards.
    pub fn ensure_built(&self) -> Result<(), String> {
        if self.node.is_file() && self.mwctl.is_file() {
            return Ok(());
        }
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let out = Command::new(&cargo)
            .args([
                "build",
                "-p",
                "mw-posix-node",
                "-p",
                "mwctl",
                "--features",
                "mwctl/zenoh",
            ])
            .current_dir(&self.repo)
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .env_remove("RUSTC_WORKSPACE_WRAPPER")
            .env_remove("RUSTC_WRAPPER")
            .env_remove("LLVM_PROFILE_FILE")
            .output()
            .map_err(|e| format!("{}: {e}", Path::new(&cargo).display()))?;
        if !out.status.success() {
            return Err(format!(
                "cargo build -p mw-posix-node -p mwctl --features mwctl/zenoh failed ({}):\n{}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        for p in [&self.node, &self.mwctl] {
            if !p.is_file() {
                return Err(format!(
                    "the build succeeded and {} is still missing",
                    p.display()
                ));
            }
        }
        Ok(())
    }

    /// `mwctl` over the mesh as `creds`, asking `node_id`.
    ///
    /// The product's own tool, shelled out to: for proving the rig is
    /// correct it is the least mistakable evidence available, because it
    /// is the binary an operator runs and not a re-implementation of what
    /// it does.
    pub fn mwctl_cmd(&self, endpoint: &str, creds: &Path, node_id: &str) -> Command {
        let mut c = Command::new(&self.mwctl);
        c.arg("--zenoh")
            .arg(endpoint)
            .arg("--zenoh-tls-dir")
            .arg(creds)
            .arg("--node")
            .arg(node_id);
        c
    }
}

/// How the node should be started.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// `MW_GATEWAY_DOWNLINK`: the cluster keys the gateway delivers to the
    /// payload. Unset by default — a rig test needs none, and a payload
    /// test states its own.
    pub downlink: Option<String>,
    /// Anything else, applied after the rig's own variables, so a caller
    /// can override one without this module growing a field per test.
    pub extra_env: Vec<(String, String)>,
}

/// A running `mw-posix-node`, killed and reaped on drop.
pub struct Node {
    /// The 16 hex digits this node answers under.
    pub node_id: String,
    /// The node's combined stdout and stderr.
    pub log: PathBuf,
    /// `MW_POSIX_NODE_STATE`.
    pub state: PathBuf,
    child: Child,
}

impl Node {
    /// Starts the node and waits until it answers `sys/info` through the
    /// router as `operator_creds`.
    ///
    /// Readiness is checked *through the router* rather than by looking
    /// for a line in the log: that is the claim the rig actually needs —
    /// the node completed the mutual-TLS handshake, the ACL admitted both
    /// certificates, and the queryable is declared. A log line proves the
    /// node started, which is a strictly weaker thing.
    ///
    /// # Errors
    ///
    /// A string naming what never happened, with the tail of the node's
    /// log appended, because a node that fails to start says why there and
    /// nowhere else.
    pub fn start(
        tools: &Tools,
        dir: &Path,
        node_id: &str,
        endpoint: &str,
        node_creds: &Path,
        operator_creds: &Path,
        opts: &Options,
    ) -> Result<Self, String> {
        let state = dir.join("node-state");
        std::fs::create_dir_all(&state).map_err(|e| format!("{}: {e}", state.display()))?;
        let log = dir.join("node.log");
        let out = std::fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        let errs = out
            .try_clone()
            .map_err(|e| format!("{}: {e}", log.display()))?;

        let mut cmd = Command::new(&tools.node);
        // `env_clear` then an explicit PATH: the test runner's own
        // RUSTFLAGS, LLVM_PROFILE_FILE and MW_* variables must not reach
        // the node, or a developer's shell would silently reconfigure it.
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("MW_ZENOH_ROUTER", endpoint)
            .env("MW_ZENOH_TLS_DIR", node_creds)
            .env("MW_POSIX_NODE_NODE_ID", node_id)
            .env("MW_POSIX_NODE_STATE", &state)
            .env("MW_GATEWAY_STATE", dir.join("gateway-state"))
            .env("MW_GATEWAY_SYS_ALLOW", SYS_ALLOW);
        if let Some(downlink) = &opts.downlink {
            cmd.env("MW_GATEWAY_DOWNLINK", downlink);
        }
        for (k, v) in &opts.extra_env {
            cmd.env(k, v);
        }
        let child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(errs))
            .spawn()
            .map_err(|e| format!("{}: {e}", tools.node.display()))?;

        let node = Node {
            node_id: node_id.to_owned(),
            log,
            state,
            child,
        };
        wait_until(
            || {
                tools
                    .mwctl_cmd(endpoint, operator_creds, node_id)
                    .arg("info")
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            },
            READY_BUDGET,
            &format!("mw-posix-node {node_id} to answer sys/info through {endpoint}"),
        )
        .map_err(|e| format!("{e}\n--- node log ---\n{}", node.tail()))?;
        Ok(node)
    }

    /// The node's process id, so a test can assert the rig left no
    /// process behind.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The last lines of the node's log.
    pub fn tail(&self) -> String {
        std::fs::read_to_string(&self.log)
            .map(|s| {
                let mut lines: Vec<&str> = s.lines().rev().take(30).collect();
                lines.reverse();
                lines.join("\n")
            })
            .unwrap_or_default()
    }

    /// Writes the node's log tail to stderr (for a failing test).
    pub fn dump(&self) {
        let mut err = std::io::stderr();
        let _ = writeln!(
            err,
            "--- node log ({}) ---\n{}",
            self.log.display(),
            self.tail()
        );
    }
}

impl Drop for Node {
    /// Kill and **reap**: without the `wait` the child would stay a
    /// zombie for the life of the test binary, and a test asserting that
    /// the rig left no process behind would see it.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
