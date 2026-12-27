//! The C6 mesh rig: a real `zenohd` 1.10.1 router with mutual TLS in
//! docker, and a real `mw-posix-node` connected to it as a remote client.
//!
//! Bounded and per-run by construction: the host port comes from binding
//! `127.0.0.1:0` and dropping the listener, the container is named after
//! this process and a nanosecond, and every wait is a polling loop with a
//! deadline. [`Drop`] removes the container and kills the children, so a
//! panicking test leaks nothing.
//!
//! ```text
//!   aluda (this test)                  docker                      this host
//!   mwctl --zenoh tls/127.0.0.1:P ──▶ zenohd 1.10.1 ◀── mw-posix-node (peer)
//!   MeshPlantLink (zenoh client)       mTLS, ACL          MW_ZENOH_TLS_DIR
//!                                      default deny       MW_GATEWAY_DOWNLINK
//!                                                         MW_POSIX_NODE_LOCAL_SERIAL
//!                                                           └── socat PTY, for the
//!                                                               out-of-band claim only
//! ```
//!
//! # Docker, and skipping rather than failing
//!
//! `hil_tc1_within_hil_tolerance` is an ungated `#[test]` that *fails*
//! without its prerequisites, which is right for it: `socat` and a cargo
//! toolchain are on every machine that can build this workspace. Docker is
//! not. Copying that precedent would make the C6 tests fail on a developer
//! machine that is working perfectly, so [`docker`] returns `None` with a
//! printed reason and the docker-dependent tests skip. Everything that does
//! **not** need docker — PKI minting, argv construction, tolerance
//! comparison, credential validation, evidence field names, the router
//! config derivation — is an ordinary always-run test, so coverage does not
//! depend on a container runtime.
//!
//! Local docker here is rootless and started by hand, so it needs
//! `DOCKER_HOST=unix:///run/user/<uid>/docker.sock`; CI's `ubuntu-latest`
//! has a running daemon on the default socket and no such variable. Both
//! are handled: an explicit `DOCKER_HOST` is honoured, otherwise the
//! default socket is tried, otherwise the rootless socket of this uid.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::pki;
use super::router_config;

/// The router image. Pulled by CI in a step of its own, so a registry
/// failure is reported as a registry failure and not as a test failure.
pub const ROUTER_IMAGE: &str = "eclipse/zenoh:1.10.1";

/// How long the rig waits for the router's port to accept a connection.
const ROUTER_BUDGET: Duration = Duration::from_secs(30);

/// How long the rig waits for the node to answer through the router.
const NODE_BUDGET: Duration = Duration::from_secs(45);

/// A reachable docker CLI, with the environment it needs.
#[derive(Debug, Clone)]
pub struct Docker {
    host: Option<String>,
}

impl Docker {
    /// A `docker` command with this handle's environment applied.
    pub fn cmd(&self) -> Command {
        let mut c = Command::new("docker");
        if let Some(h) = &self.host {
            c.env("DOCKER_HOST", h);
            // The rootless socket lives under the runtime dir; some docker
            // CLI paths read it directly.
            if let Some(dir) = h
                .strip_prefix("unix://")
                .and_then(|p| Path::new(p).parent())
            {
                c.env("XDG_RUNTIME_DIR", dir);
            }
        }
        c
    }

    fn works(&self) -> bool {
        self.cmd()
            .args(["version", "--format", "{{.Server.Version}}"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

/// A reachable docker, or `None` with the reason printed.
///
/// `DOCKER_HOST`, when set, is the **only** candidate: a developer who
/// named a daemon meant that daemon, and quietly using another one would be
/// worse than skipping. Unset, the default socket is tried (CI's
/// `ubuntu-latest`) and then this uid's rootless socket (a hand-started
/// rootless `dockerd`, which is how this is run locally).
#[must_use]
pub fn docker() -> Option<Docker> {
    let uid = users_uid();
    let explicit = std::env::var("DOCKER_HOST").ok().filter(|h| !h.is_empty());
    let rootless = format!("unix:///run/user/{uid}/docker.sock");
    let candidates: Vec<Option<String>> = match &explicit {
        Some(h) => vec![Some(h.clone())],
        None => vec![None, Some(rootless)],
    };
    for host in candidates {
        let d = Docker { host };
        if d.works() {
            return Some(d);
        }
    }
    // The message names the sockets by their pattern, not this process's uid:
    // account identifiers stay out of test logs.
    let tried = match &explicit {
        Some(h) => format!("DOCKER_HOST={h}"),
        None => String::from("the default socket and this user's rootless socket"),
    };
    eprintln!(
        "SKIP: no reachable docker daemon, so the C6 mesh rig cannot be brought up \
         (it needs {ROUTER_IMAGE}). Tried {tried}. Start a daemon — rootless: \
         `dockerd-rootless.sh`, then DOCKER_HOST=unix://$XDG_RUNTIME_DIR/docker.sock — \
         or unset DOCKER_HOST to let this look for one. The rung's pure tests ran; only \
         the container-backed ones were skipped."
    );
    None
}

/// This process's uid, read from `/proc/self/status` so no libc call is
/// needed (the workspace forbids `unsafe_code`).
fn users_uid() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("Uid:"))
                .and_then(|v| v.split_whitespace().next().map(str::to_owned))
        })
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000)
}

/// A loopback TCP port nobody is listening on, obtained the way the C5 rig
/// obtains one: bind port 0, read the port, drop the listener.
fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("reserve a port: {e}"))
}

/// 16 lowercase hex digits, fresh per rig.
///
/// Not a constant and not derived from a constant: on a real router a node
/// id is a routing key, so two rigs on one machine must not share one. The
/// digits come from a SHA-256 over the pid, the clock and an address from
/// this process's heap, which is enough to separate concurrent rigs
/// without pulling in an RNG.
#[must_use]
pub fn fresh_node_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let marker = Box::new(0u8);
    let seed = format!(
        "{}-{now}-{:p}-{:?}",
        std::process::id(),
        marker,
        std::thread::current().id()
    );
    let digest = middleware::loader::sha256::ImageHash::digest(seed.as_bytes());
    digest
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

/// A child killed and reaped on drop.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The rig: PKI, router container, node process.
pub struct MeshRig {
    /// The scratch directory holding the PKI, the config and the logs.
    pub dir: PathBuf,
    /// `tls/127.0.0.1:<port>`, the locator every party uses.
    pub endpoint: String,
    /// The node id this rig configured, which is also its certificate CN's
    /// suffix.
    pub node_id: String,
    /// The minted hierarchy.
    pub pki: pki::Pki,
    /// The operator's credentials directory.
    pub tool_creds: PathBuf,
    /// The payload signing key, claimed over the node's local serial port.
    pub signing_key: PathBuf,
    /// The node's log.
    pub node_log: PathBuf,
    docker: Docker,
    container: String,
    node: Option<ChildGuard>,
    socat: Option<ChildGuard>,
}

/// Set to keep the rig's scratch directory (PKI, router config, node log)
/// after a run, as the C5 rig's `keep` flag does.
pub const ENV_KEEP: &str = "ALUDA_C6_KEEP";

impl Drop for MeshRig {
    /// Node first, then `socat`, then the container, then the scratch
    /// directory: the same order the C5 rig tears down in, and the reason
    /// a panicking test leaks nothing. A failing test has already printed
    /// the logs through [`MeshRig::dump`], so removing the directory
    /// loses nothing; `ALUDA_C6_KEEP` keeps it anyway.
    fn drop(&mut self) {
        self.node = None;
        self.socat = None;
        let _ = self
            .docker
            .cmd()
            .args(["rm", "-f", &self.container])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if std::env::var_os(ENV_KEEP).is_none() {
            let _ = std::fs::remove_dir_all(&self.dir);
        } else {
            eprintln!("C6 rig kept at {}", self.dir.display());
        }
    }
}

/// How the rig should be set up.
#[derive(Debug, Clone)]
pub struct RigOptions {
    /// Start the node at all. `false` leaves the router with nobody on it
    /// (the offline-node case).
    pub start_node: bool,
    /// Claim the payload signing key over the node's local serial port.
    /// `false` leaves the node unclaimed.
    pub claim: bool,
    /// Put this CN in the router's ACL as the operator subject instead of
    /// the one the rig actually mints for the operator.
    ///
    /// This is how the "enrolled by the right CA, named by nothing in the
    /// ACL" case is built: the operator still presents a certificate the
    /// router's own root signed, so the handshake succeeds, and then every
    /// key is denied.
    pub acl_tool_cn: Option<String>,
}

impl Default for RigOptions {
    fn default() -> Self {
        RigOptions {
            start_node: true,
            claim: true,
            acl_tool_cn: None,
        }
    }
}

impl MeshRig {
    /// Brings up the router and, per `opts`, the node.
    ///
    /// # Errors
    ///
    /// A string naming the step that failed, with the router or node log
    /// tail where that is the useful part.
    pub fn up(
        docker: &Docker,
        tools: &aluda_hil::MiddlewareTools,
        opts: &RigOptions,
    ) -> Result<Self, String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let dir = std::env::temp_dir().join(format!("aluda-c6-{}-{nanos:09}", std::process::id()));
        // Zenoh refuses a TLS path holding # ; = | " \, so the scratch
        // path must stay free of them; the name above is.
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;

        let node_id = fresh_node_id();
        let tool_cn = format!("tool-aluda-{}", &node_id[..6]);
        let node_cn = format!("kd240-{node_id}");
        let pki = pki::mint(&dir, &tool_cn, &node_cn)?;

        let source_path = tools.zenohd_config();
        let source = std::fs::read_to_string(&source_path).map_err(|e| {
            format!(
                "{}: {e} — the C6 rig derives its router config from middleware's own",
                source_path.display()
            )
        })?;
        let acl_tool_cn = opts.acl_tool_cn.clone().unwrap_or_else(|| tool_cn.clone());
        let config = router_config::derive(&source, &node_cn, &acl_tool_cn)
            .map_err(|d| format!("{}: {d}", source_path.display()))?;
        let config_path = dir.join("zenohd.json5");
        std::fs::write(&config_path, &config).map_err(|e| format!("router config: {e}"))?;

        let port = free_port()?;
        let endpoint = format!("tls/127.0.0.1:{port}");
        let container = format!("aluda-c6-{}-{nanos:09}", std::process::id());
        let run = docker
            .cmd()
            .args([
                "run",
                "-d",
                "--name",
                &container,
                "-p",
                &format!("127.0.0.1:{port}:7447"),
                "-v",
                &format!("{}:/etc/mesh/conf/zenohd.json5:ro", config_path.display()),
                "-v",
                &format!("{}:/etc/mesh/tls:ro", pki.router.dir.display()),
                ROUTER_IMAGE,
                "-c",
                "/etc/mesh/conf/zenohd.json5",
            ])
            .output()
            .map_err(|e| format!("docker run: {e}"))?;
        let mut rig = MeshRig {
            dir,
            endpoint,
            node_id,
            tool_creds: pki.tool.dir.clone(),
            signing_key: PathBuf::new(),
            node_log: PathBuf::new(),
            pki,
            docker: docker.clone(),
            container,
            node: None,
            socat: None,
        };
        rig.signing_key = rig.dir.join("payload.key");
        rig.node_log = rig.dir.join("node.log");
        if !run.status.success() {
            return Err(format!(
                "docker run {ROUTER_IMAGE} failed ({}):\n{}",
                run.status,
                String::from_utf8_lossy(&run.stderr)
            ));
        }
        wait_until(
            || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok(),
            ROUTER_BUDGET,
            "the router's TLS port",
        )
        .map_err(|e| format!("{e}\n--- router log ---\n{}", rig.router_log()))?;

        if opts.start_node {
            rig.start_node(tools, opts.acl_tool_cn.is_none())?;
            if opts.claim {
                rig.claim(tools)?;
            }
        }
        Ok(rig)
    }

    /// Starts `mw-posix-node` as a remote Zenoh client over TLS,
    /// configured **only** through its environment (it takes no flags for
    /// any of this).
    fn start_node(
        &mut self,
        tools: &aluda_hil::MiddlewareTools,
        admitted: bool,
    ) -> Result<(), String> {
        let state = self.dir.join("state");
        std::fs::create_dir_all(&state).map_err(|e| format!("state: {e}"))?;

        // A PTY pair, for the out-of-band claim and for nothing else: the
        // deploy, the plant loop and the verdict all go over the mesh.
        let node_pty = self.dir.join("node.pty");
        let host_pty = self.dir.join("host.pty");
        let pty_arg = |p: &Path| format!("pty,raw,echo=0,link={}", p.display());
        let socat = Command::new("socat")
            .arg(pty_arg(&node_pty))
            .arg(pty_arg(&host_pty))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("socat: {e}"))?;
        self.socat = Some(ChildGuard(socat));
        wait_until(
            || node_pty.exists() && host_pty.exists(),
            Duration::from_secs(10),
            "the socat PTY pair",
        )?;

        let log = std::fs::File::create(&self.node_log).map_err(|e| format!("node log: {e}"))?;
        let log_err = log.try_clone().map_err(|e| format!("node log: {e}"))?;
        let binding = aluda_hil::Binding::mesh();
        let child = Command::new(&tools.node)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("MW_POSIX_NODE_STATE", &state)
            .env("MW_POSIX_NODE_NODE_ID", &self.node_id)
            .env("MW_POSIX_NODE_LOCAL_SERIAL", &node_pty)
            // A pure client: MW_ZENOH_LISTEN stays unset, so the node
            // listens on nothing and only connects out to the router.
            .env("MW_ZENOH_ROUTER", &self.endpoint)
            .env("MW_ZENOH_TLS_DIR", &self.pki.node.dir)
            // The gateway subscribes to these cluster keys and delivers
            // them to the payload; `app/robot/wheels` travels the other
            // way and is uplinked by the `app/**` rule.
            .env("MW_GATEWAY_DOWNLINK", binding.downlink_filters())
            // `sys/payload/binding` beside the three default keys, so the
            // node can be asked which image it is bound to. The router's
            // own ACL already admits `@mw/node/*/sys/payload/binding` for
            // a tool subject; the node has to list it too, because the
            // gateway forwards only what its allowlist names (at most 8
            // keys). Without it the C6 evidence record's
            // `payload_sha256_confirmed` is null, which is honest but
            // weaker.
            .env(
                "MW_GATEWAY_SYS_ALLOW",
                "sys/info,sys/log,sys/manifest,sys/payload/binding",
            )
            .env("MW_GATEWAY_STATE", self.dir.join("gateway"))
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .spawn()
            .map_err(|e| format!("mw-posix-node: {e}"))?;
        self.node = Some(ChildGuard(child));

        // Readiness over the node's **local** link first.
        //
        // That is a real claim about the node, not a weaker stand-in: the
        // node opens its Zenoh session to the router *before* it starts
        // the device thread that serves the local port (posix-node
        // `app::run` opens the session, then calls `start`), so a node
        // answering on the PTY has already completed the mutual-TLS
        // handshake with the router and declared its queryables.
        //
        // It is checked here rather than only over the mesh because the
        // operator may deliberately be an identity the router's ACL does
        // not list (`RigOptions::acl_tool_cn`), and then no mesh
        // observation by this process is possible at all — which is the
        // very thing that test is about.
        let serial = self.serial_ctl(tools);
        let mut none = || None;
        wait_until(
            || serial.poll_info(&mut none).is_ok(),
            NODE_BUDGET,
            "the node to answer sys/info on its local serial port",
        )
        .map_err(|e| format!("{e}\n--- node log ---\n{}", self.node_tail()))?;

        if admitted {
            let ctl = self.operator_ctl(tools);
            wait_until(
                || ctl.run(&["info"]).is_ok(),
                NODE_BUDGET,
                "the node to answer sys/info through the router",
            )
            .map_err(|e| {
                format!(
                    "{e}\n--- node log ---\n{}\n--- router log ---\n{}",
                    self.node_tail(),
                    self.router_log()
                )
            })?;
        }
        Ok(())
    }

    /// Pins the payload signing key over the node's **local serial port**.
    ///
    /// Out of band on purpose: `mwctl` refuses `trust claim` over Zenoh and
    /// the router ACL denies the key, because pinning the key that
    /// authorises every future deploy is exactly the operation that should
    /// need presence (`docs/fleet-rung.md` §4). The rig's PTY stands in for
    /// that presence.
    fn claim(&self, tools: &aluda_hil::MiddlewareTools) -> Result<(), String> {
        let key = aluda_hil::ctl::path_str(&self.signing_key);
        let serial = self.serial_ctl(tools);
        serial
            .run_global(&["key", "new", &key])
            .map_err(|e| format!("key new: {e}"))?;
        let mut none = || None;
        serial
            .poll_info(&mut none)
            .map_err(|e| format!("the node's local serial link: {e}"))?;
        serial
            .run(&["trust", "claim", "--key", &key])
            .map_err(|e| format!("trust claim over the local serial port: {e}"))?;
        Ok(())
    }

    /// `mwctl` over the node's local serial port.
    ///
    /// Used for the out-of-band claim and for the readiness check; the
    /// deploy, the plant loop and the verdict all go over the mesh.
    #[must_use]
    pub fn serial_ctl(&self, tools: &aluda_hil::MiddlewareTools) -> aluda_hil::Ctl {
        aluda_hil::Ctl::new(
            tools.mwctl.clone(),
            aluda_hil::CtlLink::serial(&self.dir.join("host.pty")),
            Some(self.node_log.clone()),
        )
    }

    /// The operator's `mwctl` over the mesh.
    #[must_use]
    pub fn operator_ctl(&self, tools: &aluda_hil::MiddlewareTools) -> aluda_hil::Ctl {
        aluda_hil::Ctl::new(
            tools.mwctl.clone(),
            aluda_hil::CtlLink::mesh(&self.endpoint, &self.tool_creds, &self.node_id),
            // No local log in the error text: over the mesh the node's log
            // is not supposed to be readable, and the C6 error messages
            // have to stand without it.
            None,
        )
    }

    /// What this rig's `aluda deploy` arguments would be.
    #[must_use]
    pub fn remote_deploy(&self, scenario: &str) -> aluda_hil::RemoteDeploy {
        aluda_hil::RemoteDeploy {
            node_id: self.node_id.clone(),
            router: self.endpoint.clone(),
            creds: self.tool_creds.clone(),
            // The rig's own key, named explicitly: a test owns its key.
            signer: aluda_hil::ctl::Signer::KeyFile(self.signing_key.clone()),
            scenario: scenario.to_owned(),
            images: None,
            evidence_out: None,
            evidence_tag: None,
        }
    }

    /// The router container's log.
    #[must_use]
    pub fn router_log(&self) -> String {
        self.docker
            .cmd()
            .args(["logs", "--tail", "40", &self.container])
            .output()
            .map(|o| {
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )
            })
            .unwrap_or_default()
    }

    /// The last lines of the node's log.
    #[must_use]
    pub fn node_tail(&self) -> String {
        std::fs::read_to_string(&self.node_log)
            .map(|s| {
                let lines: Vec<&str> = s.lines().rev().take(25).collect();
                lines.into_iter().rev().collect::<Vec<_>>().join("\n")
            })
            .unwrap_or_default()
    }

    /// Writes the rig's diagnostics to stderr (for a failing test).
    pub fn dump(&self) {
        let mut err = std::io::stderr();
        let _ = writeln!(err, "--- node log ---\n{}", self.node_tail());
        let _ = writeln!(err, "--- router log ---\n{}", self.router_log());
    }
}

/// Polls `ready` until it is true or `budget` runs out.
fn wait_until(mut ready: impl FnMut() -> bool, budget: Duration, what: &str) -> Result<(), String> {
    let deadline = Instant::now() + budget;
    while !ready() {
        if Instant::now() >= deadline {
            return Err(format!("timed out after {budget:?} waiting for {what}"));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}
