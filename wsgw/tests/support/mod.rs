//! The external-world rig for `mw-wsgw`'s integration tests: a real
//! zenoh router, a real three-layer PKI, a real identity provider and a
//! real `mw-posix-node`.
//!
//! Nothing here is a stand-in for the thing under test. `docs/wsgw.md` §8
//! names two gates that are each completely silent — the router's ACL and
//! whether the node serves the key at all — and §3 names eight token
//! checks that read claims an introspection answer either carries or does
//! not. Every one of those is a property of a *real* router, a *real*
//! node and a *real* provider, so a test against mocks of them would
//! prove that `mw-wsgw` agrees with this file.
//!
//! ```text
//!   this test binary                docker                 this host
//!
//!   mwctl --zenoh tls/127.0.0.1:P ──▶ zenohd 1.10.1 ◀── mw-posix-node (client)
//!   zenoh client (operator creds)     mTLS, ACL            MW_ZENOH_TLS_DIR
//!   mw_wsgw (the endpoint, added      default deny         MW_GATEWAY_SYS_ALLOW
//!     by the endpoint's own tests)
//!
//!   python3 scripts/demo/idp.py on 127.0.0.1:Q  ── the bearer the page holds
//! ```
//!
//! # Layout
//!
//! * [`pki`] — root → issuing CA → router, operator and node leaves, each
//!   written as a directory of `ca`, `cert`, `key`.
//! * [`router`] — `deploy/zenoh/mtls/zenohd.json5` *derived*, then run as
//!   `eclipse/zenoh:1.10.1` in docker.
//! * [`node`] — `mw-posix-node` as a child process, plus the build of the
//!   two binaries the rig runs.
//! * [`idp`] — `scripts/demo/idp.py` and the device-code login.
//!
//! # Skipping rather than failing
//!
//! Docker is not on every machine that can build this workspace, and
//! `scripts/zenoh-e2e.sh`'s `exit 2` would make a developer's perfectly
//! good checkout go red. [`docker`] therefore follows
//! `scripts/mesh-pki-rehearsal.sh`'s idiom instead: print a loud reason
//! and pass. Every rig test opens with
//!
//! ```ignore
//! let Some(rig) = support::rig() else { return };
//! ```
//!
//! A failure *after* docker was found reachable is a real failure and
//! panics with the step that failed, because at that point the
//! prerequisites were all present.
//!
//! # Bounds and cleanup
//!
//! Every port comes from binding `127.0.0.1:0` and dropping the listener;
//! no port is hard-coded, and 7447 in particular is already in use on the
//! development host. Every wait is [`wait_until`]: a poll with a deadline
//! and an error naming what never happened — never a bare sleep that is
//! "probably enough". Everything the rig creates lives under
//! `CARGO_TARGET_TMPDIR` and is removed on drop, the node and the
//! container included.

// Test support, included by each integration test that needs it: whatever
// one test does not use is dead code in *that* test binary, which is the
// normal shape of a `tests/support` module and not a defect.
#![allow(dead_code)]

pub mod idp;
pub mod node;
pub mod pki;
pub mod router;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Set to keep the rig's scratch directory (PKI, derived router config,
/// node log, IdP log) after a run.
pub const ENV_KEEP: &str = "MW_WSGW_RIG_KEEP";

/// A reachable docker CLI, together with the environment it needs.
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
            // The rootless socket lives under the runtime directory, and
            // some docker CLI paths read `XDG_RUNTIME_DIR` directly
            // rather than the socket path.
            if let Some(dir) = h
                .strip_prefix("unix://")
                .and_then(|p| Path::new(p).parent())
            {
                c.env("XDG_RUNTIME_DIR", dir);
            }
        }
        c
    }

    /// The server version string, or `None` when the daemon is not
    /// answering. The *server*, not the client: a docker CLI with no
    /// daemon behind it answers `docker version` for the client half and
    /// would look reachable.
    fn server_version(&self) -> Option<String> {
        let out = self
            .cmd()
            .args(["version", "--format", "{{.Server.Version}}"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let v = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if v.is_empty() { None } else { Some(v) }
    }
}

/// This process's uid, read from `/proc/self/status` so that no `libc`
/// call and no `unsafe` is needed.
fn uid() -> u32 {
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

/// A reachable docker, or `None` with a loud printed reason.
///
/// `DOCKER_HOST`, when set, is the **only** candidate: a developer who
/// named a daemon meant that daemon, and quietly using another would be
/// worse than skipping. Unset, the default socket is tried (CI's
/// `ubuntu-latest`) and then this uid's rootless socket, which is how
/// rootless docker is reached on the development host — it is started by
/// hand there and does not survive a reboot.
#[must_use]
pub fn docker() -> Option<Docker> {
    let explicit = std::env::var("DOCKER_HOST").ok().filter(|h| !h.is_empty());
    let rootless = format!("unix:///run/user/{}/docker.sock", uid());
    let candidates: Vec<Option<String>> = match &explicit {
        Some(h) => vec![Some(h.clone())],
        None => vec![None, Some(rootless.clone())],
    };
    for host in candidates {
        let d = Docker { host };
        if d.server_version().is_some() {
            return Some(d);
        }
    }
    let tried = match &explicit {
        Some(h) => format!("DOCKER_HOST={h}"),
        None => format!("the default socket and {rootless}"),
    };
    eprintln!(
        "\nSKIP  the mw-wsgw rig needs a docker daemon for its router ({image}), and none\n\
         \x20     answered. Tried {tried}.\n\
         \x20     Start one — rootless: `dockerd-rootless.sh` with /run/wrappers/bin first on\n\
         \x20     PATH, then DOCKER_HOST={rootless} — or unset DOCKER_HOST to let this look\n\
         \x20     for one. The endpoint's own unit tests ran; only the rig-backed tests were\n\
         \x20     skipped.\n",
        image = router::IMAGE,
    );
    None
}

/// A loopback TCP port nobody is listening on: bind 0, read the port,
/// drop the listener.
///
/// Not a hard-coded number anywhere in this rig. 7447 — the port the
/// shipped router config and `scripts/zenoh-e2e.sh` both name — is
/// already in use on the development host, and two concurrent rigs must
/// not collide in any case.
///
/// # Errors
///
/// A string with the bind failure.
pub fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("reserve a loopback port: {e}"))
}

/// Nanoseconds of the current second. Part of a name, never the whole of
/// its uniqueness: see [`unique_name`].
fn nanos() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos())
}

/// `<prefix>-<pid>-<nanos>-<n>`: a name no other call in this process
/// returns, for a container or a scratch directory.
///
/// Each part does one job. The pid keeps two test processes apart and
/// makes a leftover attributable to the run that leaked it. The counter
/// keeps two *threads* of one process apart, which the clock cannot:
/// `cargo test` runs a binary's tests on parallel threads, they all leave
/// the same gate at the same moment, and nothing stops two of them reading
/// the same nanosecond. Two rigs with one name is a `docker run` refused
/// with "the container name is already in use", and — worse — a refused
/// rig whose cleanup removes the *other* rig's router. The nanosecond is
/// kept so that a recycled pid (whose counter starts at 0 again) does not
/// meet a name an earlier process leaked.
///
/// Only `[a-z0-9-]` after the prefix, so the result is a valid docker
/// container name and holds no character zenoh refuses in a TLS path.
pub fn unique_name(prefix: &str) -> String {
    unique_name_at(prefix, nanos())
}

/// [`unique_name`] with the clock reading supplied, so that a test can
/// freeze the clock and show the names are distinct anyway.
pub fn unique_name_at(prefix: &str, nanos: u32) -> String {
    /// Process-wide, and only ever incremented: no two calls see one value.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{nanos:09}-{n}", std::process::id())
}

/// Polls `ready` until it is true or `budget` runs out.
///
/// # Errors
///
/// A sentence naming `what` never happened and how long was waited. The
/// message is the whole point: a timeout whose text is "timed out" costs
/// an hour to diagnose.
pub fn wait_until(
    mut ready: impl FnMut() -> bool,
    budget: Duration,
    what: &str,
) -> Result<(), String> {
    let deadline = Instant::now() + budget;
    loop {
        if ready() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "waited {budget:?} for {what}, and it never happened"
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 16 lowercase hex digits from the OS CSPRNG, fresh per rig.
///
/// Not a constant and not derived from one: on a real router a node id is
/// a routing key *and* the node certificate's CN, so two rigs on one
/// machine must not share one. `getrandom` is already a dependency of
/// this crate (the endpoint's one-time tickets come from it).
///
/// # Errors
///
/// A string when the OS CSPRNG is unavailable, which is not a case worth
/// a fallback: a rig that quietly reused an id would make two concurrent
/// runs interfere in a way nothing would explain.
pub fn fresh_node_id() -> Result<String, String> {
    let mut id = [0u8; 8];
    getrandom::fill(&mut id).map_err(|e| format!("the OS CSPRNG: {e}"))?;
    Ok(id.iter().map(|b| format!("{b:02x}")).collect())
}

/// The repository root: the parent of this crate's manifest directory.
///
/// `CARGO_MANIFEST_DIR` is `<repo>/wsgw`, and the workspace root is its
/// parent. Taken from the environment rather than from `git rev-parse` so
/// that it works in a tarball and under `cargo package`.
#[must_use]
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// The rig's scratch directory, removed on drop.
///
/// Rooted at `CARGO_TARGET_TMPDIR`, which cargo creates per test target
/// and which is inside `target/` — so `cargo clean` reaches it and
/// nothing is left in `/tmp` or in `$HOME`. The name holds no character
/// zenoh refuses in a TLS path (`# ; = | " \`), because the PKI lives
/// under here and its paths go into a `tls/` endpoint's parameters.
pub struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    /// Creates a fresh scratch directory, named by [`unique_name`] so that
    /// two rigs brought up at once by one test binary never share one.
    ///
    /// # Errors
    ///
    /// A string with the filesystem failure.
    pub fn new() -> Result<Self, String> {
        let root =
            option_env!("CARGO_TARGET_TMPDIR").map_or_else(std::env::temp_dir, PathBuf::from);
        let dir = root.join(unique_name("wsgw-rig"));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Scratch { dir })
    }

    /// The directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if std::env::var_os(ENV_KEEP).is_some() {
            eprintln!(
                "{ENV_KEEP} is set: the rig is kept at {}",
                self.dir.display()
            );
            return;
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The whole external world, brought up in order.
///
/// Field order **is** teardown order, because Rust drops fields in
/// declaration order: the node first (it holds a session on the router),
/// then the identity provider, then the container, and the scratch
/// directory last — so every log the earlier drops might want is still
/// there while they run.
pub struct Rig {
    /// The real `mw-posix-node`.
    pub node: node::Node,
    /// The real identity provider.
    pub idp: idp::Idp,
    /// The real router, in docker.
    pub router: router::Router,
    /// The minted hierarchy: `pki.tool.dir` is the operator credential,
    /// `pki.node.dir` the node's.
    pub pki: pki::Pki,
    /// A credential with the operator's CN from an **unrelated** CA.
    pub foreign_operator: pki::Party,
    /// The two binaries the rig runs, and the repository root.
    pub tools: node::Tools,
    /// Kept last: dropping this removes everything above's files.
    scratch: Scratch,
}

impl Rig {
    /// Brings up PKI, router, node and identity provider.
    ///
    /// Order is forced by what depends on what: the PKI must exist before
    /// the router config can name its CNs, the router before the node can
    /// connect to it, and the node before anything can be asked of it.
    /// The identity provider is independent of all three and is started
    /// last so that a mesh failure is reported as a mesh failure.
    ///
    /// # Errors
    ///
    /// A string naming the step that failed, with the relevant log tail
    /// appended. Anything already constructed is torn down by its own
    /// `Drop` as the error propagates, so a failure here leaks nothing.
    pub fn up(docker: &Docker) -> Result<Self, String> {
        let scratch = Scratch::new()?;
        let dir = scratch.path().to_path_buf();
        let tools = node::Tools::new(&repo_root());
        tools.ensure_built()?;

        let node_id = fresh_node_id()?;
        // The node's CN is its node id: `mw-pki` issues
        // `kd240-<16 lowercase hex digits>` and nothing else, so a name
        // like `kd240-ci` is refused by the real tool and must not appear
        // here either.
        let node_cn = format!("kd240-{node_id}");
        // The operator's CN is a `tool-*` name, which is the prefix the
        // shipped ACL's second subject pins and the shape
        // `POST /api/enroll` with `profile: "tool"` issues
        // (`docs/wsgw.md` §6).
        let tool_cn = format!("tool-wsgw-{}", node_id.get(..6).unwrap_or("rig"));
        let pki = pki::mint(&dir, &tool_cn, &node_cn)?;
        let foreign_operator = pki::foreign(&dir.join("foreign"), &tool_cn)?;

        let router = router::Router::up(
            docker,
            &pki,
            &dir,
            &tools.repo.join(router::CONFIG),
            &pki.tool.cn,
        )?;
        let node = node::Node::start(
            &tools,
            &dir,
            &node_id,
            &router.endpoint,
            &pki.node.dir,
            &pki.tool.dir,
            &node::Options::default(),
        )
        .map_err(|e| format!("{e}\n--- router log ---\n{}", router.logs()))?;
        let idp = idp::Idp::up(&tools.repo, &dir, &pki.idp)?;

        Ok(Rig {
            node,
            idp,
            router,
            pki,
            foreign_operator,
            tools,
            scratch,
        })
    }

    /// `tls/127.0.0.1:<port>` — `MW_ZENOH_ROUTER`.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.router.endpoint
    }

    /// The operator's credentials directory — `MW_ZENOH_TLS_DIR` for the
    /// endpoint under test, and `--zenoh-tls-dir` for `mwctl`. Its CN is
    /// the one the derived router ACL admits as a `tool` subject.
    #[must_use]
    pub fn operator_creds(&self) -> &Path {
        &self.pki.tool.dir
    }

    /// The 16 hex digits the node answers under, and the suffix of its
    /// certificate's CN.
    #[must_use]
    pub fn node_id(&self) -> &str {
        &self.node.node_id
    }

    /// `MW_AUTH_ISSUER`.
    #[must_use]
    pub fn issuer(&self) -> &str {
        &self.idp.issuer
    }

    /// The rig's scratch root, for a test that needs a file of its own
    /// (a payload, a key) that disappears with the rig.
    #[must_use]
    pub fn scratch(&self) -> &Path {
        self.scratch.path()
    }

    /// A fresh access token for the verified operator.
    ///
    /// Minted on demand rather than once at startup: the stand-in's
    /// access tokens live 300 seconds by default, and a token handed out
    /// at rig construction could expire in the middle of a long test and
    /// fail it as `401 inactive` — a refusal that would look like a bug
    /// in the endpoint.
    ///
    /// # Errors
    ///
    /// A string naming the request that failed.
    pub fn operator_token(&self) -> Result<String, String> {
        self.idp.login(idp::OPERATOR_EMAIL, idp::OPERATOR_PASSWORD)
    }

    /// A fresh access token for the account whose address was never
    /// verified. The provider issues it happily; `mw-wsgw` must refuse it
    /// with `403 email-unverified` (`docs/wsgw.md` §3, check 7).
    ///
    /// # Errors
    ///
    /// A string naming the request that failed.
    pub fn intruder_token(&self) -> Result<String, String> {
        self.idp.login(idp::INTRUDER_EMAIL, idp::INTRUDER_PASSWORD)
    }

    /// `mwctl` over the mesh as the operator, asking this rig's node.
    #[must_use]
    pub fn mwctl(&self) -> Command {
        self.tools
            .mwctl_cmd(self.endpoint(), self.operator_creds(), self.node_id())
    }

    /// `mwctl` over the mesh as `creds`, for the refusal cases.
    #[must_use]
    pub fn mwctl_as(&self, creds: &Path) -> Command {
        self.tools.mwctl_cmd(self.endpoint(), creds, self.node_id())
    }

    /// Runs `mwctl <args>` as the operator and returns its stdout.
    ///
    /// Shelling out to the product's own tool, rather than re-opening a
    /// zenoh session here, is the least mistakable proof that the rig is
    /// correct: it is the binary an operator runs.
    ///
    /// # Errors
    ///
    /// A string with the exit status, stderr and the router's log — the
    /// three things a denial could be hiding in.
    pub fn run_mwctl(&self, args: &[&str]) -> Result<String, String> {
        let out = self
            .mwctl()
            .args(args)
            .output()
            .map_err(|e| format!("{}: {e}", self.tools.mwctl.display()))?;
        if !out.status.success() {
            return Err(format!(
                "mwctl {} failed ({}):\n{}\n--- node log ---\n{}\n--- router log ---\n{}",
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr),
                self.node.tail(),
                self.router.logs()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// The environment `mw-wsgw` itself would be configured with against
    /// this rig: the whole of `docs/wsgw.md` §3's table except
    /// `MW_WSGW_LISTEN`, which is the caller's to choose, and
    /// `MW_WSGW_ALLOW_KEYS`, which is *deliberately* left unset so the
    /// endpoint takes its own default set (set-but-empty allows none).
    ///
    /// Provided here so that the endpoint's own tests do not each restate
    /// the eight token checks' configuration and get one of them subtly
    /// wrong. The names are spelled as literals rather than taken from
    /// `mw_wsgw::server::ENV_*`, so that this module keeps compiling while
    /// the endpoint is being edited; `rig.rs` pins every one of them
    /// against the crate's own constant, so a rename is loud.
    ///
    /// # Errors
    ///
    /// A string when a path in it is not valid UTF-8.
    pub fn wsgw_env(&self) -> Result<Vec<(String, String)>, String> {
        let creds = self
            .operator_creds()
            .to_str()
            .ok_or_else(|| "the operator credentials path is not UTF-8".to_owned())?
            .to_owned();
        let auth_ca = self
            .idp
            .ca
            .to_str()
            .ok_or_else(|| "the identity provider's CA path is not UTF-8".to_owned())?
            .to_owned();
        Ok(vec![
            ("MW_AUTH_ISSUER".to_owned(), self.issuer().to_owned()),
            // The provider serves HTTPS with a certificate from the rig's
            // own hierarchy, so the endpoint is told which CA to trust.
            ("MW_AUTH_CA".to_owned(), auth_ca),
            (
                "MW_WSGW_INTROSPECT_CLIENT".to_owned(),
                idp::INTROSPECT_CLIENT.to_owned(),
            ),
            ("MW_WSGW_AUDIENCE".to_owned(), idp::AUDIENCE.to_owned()),
            ("MW_WSGW_CLIENTS".to_owned(), idp::CLIENT_ID.to_owned()),
            ("MW_WSGW_ALLOW".to_owned(), idp::OPERATOR_EMAIL.to_owned()),
            (
                "MW_WSGW_ALLOW_TELEMETRY".to_owned(),
                router::ALLOW_TELEMETRY.to_owned(),
            ),
            ("MW_ZENOH_ROUTER".to_owned(), self.endpoint().to_owned()),
            ("MW_ZENOH_TLS_DIR".to_owned(), creds),
            // The node this endpoint serves. A browser's upgrade URL
            // carries only the ticket (`new WebSocket(url)` can set no
            // header), so the node cannot come from the request and comes
            // from here instead — `wsgw/src/server.rs` names this module
            // as one of the three places that must agree.
            ("MW_WSGW_NODE".to_owned(), self.node_id().to_owned()),
        ])
    }

    /// Writes every log the rig has to stderr. Call this from a failing
    /// test before asserting, so that the failure carries the three
    /// places the reason could be.
    pub fn dump(&self) {
        self.node.dump();
        self.router.dump();
        self.idp.dump();
    }
}

/// The rig, or `None` with a printed reason when docker is unreachable.
///
/// The one-line opening every rig test uses:
///
/// ```ignore
/// let Some(rig) = support::rig() else { return };
/// ```
///
/// # Panics
///
/// When docker *was* reachable and the rig still could not be brought up.
/// That is a real failure and not a missing prerequisite, so it must be
/// loud: the panic message is the step that failed plus the log tail of
/// whichever piece failed.
#[must_use]
pub fn rig() -> Option<Rig> {
    let docker = docker()?;
    match Rig::up(&docker) {
        Ok(r) => Some(r),
        Err(e) => panic!("the mw-wsgw rig could not be brought up: {e}"),
    }
}
