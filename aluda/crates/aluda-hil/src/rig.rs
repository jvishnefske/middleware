//! The **C5 bench rig**: the scratch run directory, the `socat` PTY pair,
//! the in-process Zenoh listener the node needs, the `mw-posix-node`
//! process, and the deploy, with kill-on-drop cleanup.
//!
//! The deploy itself is not here: it is [`crate::ctl::run_deploy`], shared
//! with the C6 mesh rung, reached over the [`CtlLink::Serial`] transport.
//! What is here is everything that makes a *local* node exist.
//!
//! One rig owns one run directory with its own PTY pair, so concurrent
//! rigs never share paths. Drop order (field order below): the node is
//! killed first, then `socat`, then the Zenoh session; the run directory
//! is removed last unless `keep` was set.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use middleware::zenoh::{SessionConfig, ZenohTransport};

use crate::HilError;
use crate::binding::Binding;
use crate::ctl::{Ctl, DeployPlan, NodeInfo, Signer, path_str, run_deploy};
use crate::evidence::RunFacts;
use crate::link::CtlLink;

/// Fixed node id for the **local** C5 rig.
///
/// Any 16 hex digits will do here, because this rig's node talks to an
/// in-process Zenoh listener on a loopback port of its own: two C5 rigs
/// never share a Zenoh network, so two nodes with this id cannot meet.
///
/// That reasoning does **not** survive a real router, which is exactly
/// what the C6 rung introduces — on a shared mesh a node id is a routing
/// key and a collision reaches the wrong board. So the mesh side never
/// defaults an id: `crate::mesh::check_node_id` validates one and the C6
/// rig generates a fresh one per run (`fleet_node_id_is_not_defaulted`).
pub const NODE_ID: &str = "a1da000000000001";

/// A child process killed (and reaped) on drop.
struct ChildGuard {
    child: Child,
}

impl ChildGuard {
    fn spawn(name: &'static str, cmd: &mut Command) -> Result<Self, HilError> {
        let child = cmd
            .spawn()
            .map_err(|e| HilError::Spawn(name, e.to_string()))?;
        Ok(ChildGuard { child })
    }

    /// Whether the child already exited (its status text, if so).
    fn exited(&mut self) -> Option<String> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(status.to_string()),
            Ok(None) => None,
            Err(e) => Some(format!("try_wait: {e}")),
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The in-process Zenoh listener the node's session connects to
/// (`mw-posix-node` refuses to start without a reachable
/// `MW_ZENOH_ROUTER`). The session must outlive the node process.
struct ZenohListener {
    _session: ZenohTransport,
    _rt: tokio::runtime::Runtime,
    endpoint: String,
}

impl ZenohListener {
    fn open() -> Result<Self, HilError> {
        // Reserve a loopback port by binding port 0 (never probed), as
        // posix-node's own end-to-end test does.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map_err(|e| HilError::Zenoh(format!("reserve port: {e}")))?
            .port();
        let endpoint = format!("tcp/127.0.0.1:{port}");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|e| HilError::Zenoh(format!("tokio: {e}")))?;
        let config = SessionConfig::new()
            .listen(endpoint.clone())
            .build()
            .map_err(|e| HilError::Zenoh(format!("config: {e}")))?;
        let session = rt
            .block_on(ZenohTransport::open(config))
            .map_err(|e| HilError::Zenoh(format!("open: {e}")))?;
        Ok(ZenohListener {
            _session: session,
            _rt: rt,
            endpoint,
        })
    }
}

/// Where the middleware checkout and its two binaries live.
#[derive(Debug, Clone)]
pub struct MiddlewareTools {
    /// The middleware repository root (the repository this workspace sits in, by default).
    pub repo: PathBuf,
    /// `mw-posix-node` binary.
    pub node: PathBuf,
    /// `mwctl` binary.
    pub mwctl: PathBuf,
}

impl MiddlewareTools {
    /// Resolves the middleware repository that holds this workspace
    /// (`ALUDA_HIL_MIDDLEWARE` overrides) and its debug binaries
    /// (`ALUDA_HIL_NODE_BIN` / `ALUDA_HIL_MWCTL_BIN` override).
    ///
    /// # Errors
    ///
    /// [`HilError::MissingTool`] when the repository does not exist.
    pub fn resolve() -> Result<Self, HilError> {
        let repo = match std::env::var_os("ALUDA_HIL_MIDDLEWARE") {
            Some(d) if !d.is_empty() => PathBuf::from(d),
            _ => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."),
        };
        let repo = repo.canonicalize().unwrap_or(repo);
        if !repo.is_dir() {
            return Err(HilError::MissingTool(repo, "middleware checkout".into()));
        }
        let bin = |env: &str, name: &str| match std::env::var_os(env) {
            Some(p) if !p.is_empty() => PathBuf::from(p),
            _ => repo.join("target/debug").join(name),
        };
        Ok(MiddlewareTools {
            node: bin("ALUDA_HIL_NODE_BIN", "mw-posix-node"),
            mwctl: bin("ALUDA_HIL_MWCTL_BIN", "mwctl"),
            repo,
        })
    }

    /// Builds the missing binaries with `cargo build -p mw-posix-node -p
    /// mwctl` from the middleware repo root. The first build compiles the
    /// whole middleware tree (several minutes); later calls are no-ops.
    ///
    /// Cargo is taken from `$CARGO` (cargo sets it for the processes it
    /// spawns, so the test runner's own cargo is reused) and falls back to
    /// `cargo` on `PATH`. It is deliberately *not* `nix develop -c cargo`:
    /// the dev shell is how cargo gets onto `PATH` here in the first place,
    /// so by the time a test runs it is already there, and CI runners have
    /// no `nix` at all. Middleware's own CI builds these two binaries with
    /// plain cargo on `ubuntu-latest`, so no dev shell is needed for them.
    ///
    /// The test run's own build environment is scrubbed first, the same way
    /// `aluda_codegen_wasm` scrubs it for the payload build. These two are
    /// tools the rig *runs*, not code under test: under `cargo llvm-cov`
    /// the inherited `RUSTFLAGS` would build them with `-C
    /// instrument-coverage`, which both slows the node enough to threaten
    /// the §7.5 C5 latency tolerances and merges its counters into this
    /// repo's coverage report.
    ///
    /// # Errors
    ///
    /// [`HilError::Build`] when the build fails.
    pub fn ensure_built(&self) -> Result<(), HilError> {
        if self.node.is_file() && self.mwctl.is_file() {
            return Ok(());
        }
        self.build()
    }

    /// Like [`MiddlewareTools::ensure_built`], but also makes sure the
    /// `mwctl` on disk is the **Zenoh-capable** build.
    ///
    /// `mwctl`'s `zenoh` feature is off by default and `ensure_built` only
    /// checks that the file exists, so the mesh rung would otherwise
    /// cheerfully use a binary that fails at the point of use with "built
    /// without Zenoh" — after the rig has already called the target
    /// reachable.
    ///
    /// Note the shared path: `mwctl` is one file
    /// (`<repo>/target/debug/mwctl`), so a default build and a
    /// `--features zenoh` build overwrite each other. Rather than keep two
    /// target directories, the rig builds **both rungs' `mwctl` with the
    /// feature**: the feature only adds the `--zenoh` code path and changes
    /// nothing about `--port`, so a C5 deploy is the same deploy either
    /// way, and the C5 argv — the thing that would actually matter — is
    /// pinned by its own test. The capability is then probed rather than
    /// assumed ([`crate::mesh::probe_zenoh_feature`]).
    ///
    /// # Errors
    ///
    /// [`HilError::Build`] when the build fails, [`HilError::NoZenoh`] when
    /// it succeeds and the binary still has no Zenoh.
    pub fn ensure_zenoh_built(&self) -> Result<(), HilError> {
        if !(self.node.is_file() && self.mwctl.is_file())
            || crate::mesh::probe_zenoh_feature(&self.mwctl).is_err()
        {
            self.build()?;
        }
        crate::mesh::probe_zenoh_feature(&self.mwctl)
    }

    /// `deploy/zenoh/mtls/zenohd.json5` in this checkout: the mesh
    /// router's own configuration, which the C6 rig derives its test
    /// router from rather than writing a fresh one.
    #[must_use]
    pub fn zenohd_config(&self) -> PathBuf {
        self.repo.join("deploy/zenoh/mtls/zenohd.json5")
    }

    fn build(&self) -> Result<(), HilError> {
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
            .map_err(|e| HilError::Build(format!("{}: {e}", Path::new(&cargo).display())))?;
        if !out.status.success() {
            return Err(HilError::Build(format!(
                "middleware build failed ({}):\n{}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        if self.node.is_file() && self.mwctl.is_file() {
            Ok(())
        } else {
            Err(HilError::Build(
                "build succeeded but binaries missing".into(),
            ))
        }
    }

    /// `git describe --always --dirty --tags` of the checkout (provenance
    /// for the evidence record); `"unknown"` when git fails.
    #[must_use]
    pub fn describe(&self) -> String {
        self.git(&["describe", "--always", "--dirty", "--tags"])
    }

    /// The checkout's exact `HEAD` commit; `"unknown"` when git fails.
    #[must_use]
    pub fn commit(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    fn git(&self, args: &[&str]) -> String {
        Command::new("git")
            .args(args)
            .current_dir(&self.repo)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map_or_else(
                || "unknown".to_string(),
                |o| String::from_utf8_lossy(&o.stdout).trim().to_string(),
            )
    }
}

/// A deployed rig: node running the uploaded payload, host PTY free for
/// the plant link.
pub struct Rig {
    /// The scratch run directory (PTYs, state, key, logs).
    pub run_dir: PathBuf,
    /// The host end of the PTY pair (open with
    /// [`crate::serial::PlantLink::open`] after deploy).
    pub host_pty: PathBuf,
    /// `mwctl info` facts after the payload started.
    pub info: NodeInfo,
    /// The channel→key map that was bound (C5: the committed one).
    pub binding: Binding,
    /// The binding version signed into `sys/payload/bind`.
    pub binding_version: u64,
    /// The signed upload version.
    pub upload_version: u64,
    /// Tool paths and provenance.
    pub tools: MiddlewareTools,
    /// Keep the run directory on drop (diagnostics).
    pub keep: bool,
    node: ChildGuard,
    socat: ChildGuard,
    _zenoh: ZenohListener,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.node.child.kill();
        let _ = self.node.child.wait();
        let _ = self.socat.child.kill();
        let _ = self.socat.child.wait();
        if !self.keep {
            let _ = fs::remove_dir_all(&self.run_dir);
        }
    }
}

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1)
}

impl Rig {
    /// Brings the whole rig up and deploys `image_dir` (a per-set
    /// `aluda build` output directory: `payload.wasm` + `binding.bin` +
    /// `manifest.json`):
    ///
    /// scratch run dir → in-process Zenoh listener → `socat` PTY pair →
    /// `mw-posix-node` on the node PTY with a fresh state dir → `mwctl
    /// key new` (dev seed in the run dir) → poll `mwctl info` → `trust
    /// claim` → `bind` (same channel→key map as the committed
    /// `binding.bin`) → `upload --key --start` → poll `info` until
    /// `payload status: running`.
    ///
    /// # Errors
    ///
    /// Any [`HilError`]; failures carry the step's captured output and
    /// the node log tail.
    pub fn deploy(image_dir: &Path, keep: bool) -> Result<Self, HilError> {
        let tools = MiddlewareTools::resolve()?;
        tools.ensure_built()?;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let run_dir =
            std::env::temp_dir().join(format!("aluda-hil-{}-{nanos:09}", std::process::id()));
        fs::create_dir_all(run_dir.join("state")).map_err(|e| HilError::Io(run_dir.clone(), e))?;

        let zenoh = ZenohListener::open()?;

        let node_pty = run_dir.join("node.pty");
        let host_pty = run_dir.join("host.pty");
        let pty_arg = |p: &Path| format!("pty,raw,echo=0,link={}", p.display());
        let socat = ChildGuard::spawn(
            "socat",
            Command::new("socat")
                .arg(pty_arg(&node_pty))
                .arg(pty_arg(&host_pty))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )?;
        wait_for(
            || node_pty.exists() && host_pty.exists(),
            Duration::from_secs(10),
            "socat PTY pair",
        )?;

        let node_log = fs::File::create(run_dir.join("node.log"))
            .map_err(|e| HilError::Io(run_dir.clone(), e))?;
        let node_log_err = node_log
            .try_clone()
            .map_err(|e| HilError::Io(run_dir.clone(), e))?;
        let mut node_cmd = Command::new(&tools.node);
        node_cmd
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("MW_POSIX_NODE_STATE", run_dir.join("state"))
            .env("MW_POSIX_NODE_NODE_ID", NODE_ID)
            .env("MW_POSIX_NODE_LOCAL_SERIAL", &node_pty)
            .env("MW_ZENOH_ROUTER", &zenoh.endpoint)
            .stdin(Stdio::null())
            .stdout(Stdio::from(node_log))
            .stderr(Stdio::from(node_log_err));
        let node = ChildGuard::spawn("mw-posix-node", &mut node_cmd)?;

        let mut rig = Rig {
            host_pty,
            info: NodeInfo::default(),
            binding: Binding::local(),
            binding_version: unix_time(),
            upload_version: unix_time(),
            tools,
            keep,
            node,
            socat,
            _zenoh: zenoh,
            run_dir,
        };

        let key = rig.run_dir.join("dev.key");
        let ctl = rig.ctl();
        ctl.run_global(&["key", "new", &path_str(&key)])?;

        // The rig's own throwaway key, named explicitly: a test owns its
        // key and never signs with the operator's default signer.
        let signer = Signer::KeyFile(key);
        let plan = DeployPlan {
            image_dir,
            binding: &rig.binding,
            signer: &signer,
            binding_version: rig.binding_version,
            upload_version: rig.upload_version,
            // The PTY is this rig's physical presence: claiming over it is
            // what pins the dev key the rest of the deploy signs with.
            claim: true,
        };
        // Only `rig.node` is borrowed by the health check (edition 2024
        // closures capture fields, not the whole binding), so the plan's
        // borrow of `rig.binding` coexists with it.
        let info = {
            let node = &mut rig.node;
            let mut health = || node.exited();
            run_deploy(&ctl, &plan, &mut health)?
        };
        rig.info = info;
        Ok(rig)
    }

    /// This rig's `mwctl` over its PTY, with the node log for context.
    #[must_use]
    pub fn ctl(&self) -> Ctl {
        Ctl::new(
            self.tools.mwctl.clone(),
            CtlLink::serial(&self.host_pty),
            Some(self.run_dir.join("node.log")),
        )
    }

    /// What this rig's run contributes to an evidence record.
    ///
    /// A method rather than public fields: the fields below `tools` are
    /// the Drop order (module docs) and must not be reachable from
    /// outside, so the record is assembled from facts instead.
    #[must_use]
    pub fn facts(&self) -> RunFacts {
        let link = CtlLink::serial(&self.host_pty);
        RunFacts {
            rung: link.rung(),
            transport: link.transport(),
            router_endpoint: None,
            node_id: self.info.node_id.clone(),
            abi_version: self.info.abi_version,
            // C5 does not read the binding back: the serial deploy already
            // failed loudly if the node disagreed about the image, and
            // adding a query would change the M5 argv this rung pins.
            payload_sha256_confirmed: None,
            trust: None,
            binding_version: self.binding_version,
            upload_version: self.upload_version,
            binding: self.binding.clone(),
            operator: None,
            signer: None,
            tools: self.tools.clone(),
        }
    }
}

/// Waits (polling) until `ready` or the timeout.
fn wait_for(
    ready: impl Fn() -> bool,
    timeout: Duration,
    what: &'static str,
) -> Result<(), HilError> {
    let deadline = Instant::now() + timeout;
    while !ready() {
        if Instant::now() >= deadline {
            return Err(HilError::Deploy(format!("timed out waiting for {what}")));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}
