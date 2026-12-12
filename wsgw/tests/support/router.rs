//! The test router: a real `eclipse/zenoh:1.10.1` in docker, configured
//! from **this repository's own** `deploy/zenoh/mtls/zenohd.json5` rather
//! than from a config written here.
//!
//! # Why derive instead of writing one
//!
//! That file *is* the mutual-TLS mesh router this repository ships and
//! that `scripts/zenoh-e2e.sh` and CI's `zenoh-mtls` job run:
//! `tls/0.0.0.0:7447`, `enable_mtls: true`, certificates at
//! `/etc/mesh/tls/{ca,cert,key}`, `access_control` with
//! `default_permission: "deny"` and subjects pinned by client certificate
//! CN. A fresh config written in this module would drift from it, and then
//! a green `mw-wsgw` integration test would prove only that `mw-wsgw`
//! agrees with `mw-wsgw`. Two things are changed, and both are necessary:
//!
//! 1. **the two client CNs become this rig's own.** The rig mints a fresh
//!    node id per run (two rigs on one machine must not share a routing
//!    key), so its CNs cannot be the strings the file carries.
//! 2. **rules are added for the `app/` keys a telemetry test needs.** A
//!    zenoh ACL rule covers a message only if the rule's key expression
//!    *includes* the message's key (`docs/wsgw.md` §5), and the shipped
//!    ACL gives a `tool` subject `app/proc/*/state`, `app/telemetry/**`
//!    and `app/log/**` — all of it `tool-receive`, which is **egress
//!    `put`** only. A page may publish exactly where it may read
//!    (`docs/wsgw.md` §5), so the endpoint's certificate needs *ingress*
//!    `put` as well, and `app/proc/*/state` is a middle wildcard that
//!    `KeyFilter::Prefix` cannot express at all. The rig therefore adds
//!    ingress and egress `put`/`declare_subscriber` for exactly
//!    [`RIG_KEYS`], to both policies, and widens `@mw/node/**` by not one
//!    key. This is what aluda's C6 rig does for `app/robot/**`.
//!
//! # Drift, and why it is loud
//!
//! A substitution that silently misses is the worst available outcome:
//! the router completes the TLS handshake, matches no subject, and denies
//! every key — which from the endpoint is indistinguishable from a node
//! that is simply not answering (`docs/wsgw.md` §8: "A denial at either
//! gate looks identical from here: a query that times out"). Every anchor
//! [`derive`] relies on is therefore checked, and a missing one is a
//! [`Drift`] naming the anchor and the file.
//!
//! The subjects are matched by *prefix* rather than by the exact CN
//! strings in the file, so that renaming the committed test identity does
//! not break this rig.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use super::pki::Pki;
use super::{Docker, free_port, unique_name, wait_until};

/// The router image. `scripts/zenoh-e2e.sh` and CI's `zenoh-mtls` job use
/// the same tag. [`ensure_image`] pulls it in a step of its own, before
/// any container is created, so that a registry failure is reported as a
/// registry failure and not as a test failure.
pub const IMAGE: &str = "eclipse/zenoh:1.10.1";

/// The prefix of every container this rig creates; [`unique_name`] adds
/// the pid, so a leftover names the test process that leaked it.
pub const CONTAINER_PREFIX: &str = "mw-wsgw-rig";

/// `deploy/zenoh/mtls/zenohd.json5`, relative to the repository root.
pub const CONFIG: &str = "deploy/zenoh/mtls/zenohd.json5";

/// How long the rig waits for the container's port to accept a TCP
/// connection. Generous, and polled: a cold container start on a loaded
/// machine is seconds, and a bare sleep that is "probably enough" is the
/// shape of a flake.
const PORT_BUDGET: Duration = Duration::from_secs(60);

/// The ACL subject prefixes the committed file must pin, and whose CNs
/// [`derive`] substitutes: the node's and the operator's.
pub const SUBJECT_PREFIXES: [&str; 2] = ["kd240-", "tool-"];

/// The rule ids the rig adds. Named in both policies, so that both the
/// node and the operator hold them.
pub const RIG_RULES: [&str; 2] = ["mw-wsgw-rig-ingress", "mw-wsgw-rig-egress"];

/// The key expressions the added rules cover — the ones a page may be
/// configured with through `MW_WSGW_ALLOW_TELEMETRY`.
///
/// Both are prefixes, which is the only shape `KeyFilter::Prefix` and a
/// router rule agree on (`docs/wsgw.md` §5). `app/telemetry/**` is already
/// in the shipped rules for *egress*; repeating it here is what gives the
/// subject ingress `put` on it, which is what a publishing page needs.
pub const RIG_KEYS: [&str; 2] = ["app/robot/**", "app/telemetry/**"];

/// The `MW_WSGW_ALLOW_TELEMETRY` value that matches [`RIG_KEYS`].
///
/// Spelled as prefixes without the `/**`, because that is the form the
/// endpoint's own allowlist documents; `app/robot/**` and `app/robot/` are
/// accepted as spellings of the same prefix, and giving the plain form
/// here keeps the test's intent legible.
pub const ALLOW_TELEMETRY: &str = "app/robot,app/telemetry";

/// Where [`derive`] expects to find the two policies' rule lists.
const POLICY_ANCHORS: [&str; 2] = ["rules: [\"kd-announce\"", "rules: [\"tool-query\""];

/// Where the added rules are inserted: the opening of the `rules:` array.
const RULES_ANCHOR: &str = "rules: [\n";

/// What went wrong deriving the configuration, as a sentence an operator
/// can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drift(pub String);

impl std::fmt::Display for Drift {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Replaces the quoted value after `cert_common_names: ["` + `prefix`
/// with `cn`.
fn substitute_cn(text: &str, prefix: &str, cn: &str) -> Result<String, Drift> {
    let needle = format!("cert_common_names: [\"{prefix}");
    let at = text.find(&needle).ok_or_else(|| {
        Drift(format!(
            "no `{needle}…` subject in {CONFIG}: the ACL no longer pins a {prefix}* common \
             name, so substituting this rig's CN would silently miss and the router would \
             deny every key after a successful handshake"
        ))
    })?;
    let value_start = at + "cert_common_names: [\"".len();
    let rest = text.get(value_start..).unwrap_or_default();
    let value_len = rest
        .find('"')
        .ok_or_else(|| Drift(format!("unterminated {prefix}* common name in {CONFIG}")))?;
    let mut out = String::with_capacity(text.len() + cn.len());
    out.push_str(text.get(..value_start).unwrap_or_default());
    out.push_str(cn);
    out.push_str(rest.get(value_len..).unwrap_or_default());
    Ok(out)
}

/// The rules the rig adds, as JSON5 objects ready to be spliced into the
/// `rules:` array.
fn rig_rules() -> String {
    let keys = RIG_KEYS
        .iter()
        .map(|k| format!("\"{k}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "\
      // Added by mw-wsgw's integration rig (wsgw/tests/support/router.rs).\n\
      // The shipped ACL lets a tool subject *receive* telemetry (tool-receive is\n\
      // egress put) but never publish, and docs/wsgw.md §5 has a page publishing\n\
      // exactly where it may read. Scoped to the keys the rig configures the\n\
      // endpoint with; @mw/node/** is left exactly as the file has it.\n\
      {{ id: \"{ingress}\", permission: \"allow\", flows: [\"ingress\"],\n\
        messages: [\"put\", \"declare_subscriber\"], key_exprs: [{keys}] }},\n\
      {{ id: \"{egress}\", permission: \"allow\", flows: [\"egress\"],\n\
        messages: [\"put\", \"declare_subscriber\"], key_exprs: [{keys}] }},\n\
",
        ingress = RIG_RULES[0],
        egress = RIG_RULES[1],
    )
}

/// This repository's router config with the rig's CNs and telemetry rules.
///
/// `source` is the text of [`CONFIG`]. Pure: no filesystem, no container,
/// so the derivation is testable on its own.
///
/// # Errors
///
/// [`Drift`] naming the anchor that is no longer in the file.
pub fn derive(source: &str, node_cn: &str, tool_cn: &str) -> Result<String, Drift> {
    // The shipped file must be what this rig thinks it is before anything
    // is substituted into it.
    for required in [
        "enable_mtls: true",
        "default_permission: \"deny\"",
        "/etc/mesh/tls/ca",
        "tls/0.0.0.0:7447",
    ] {
        if !source.contains(required) {
            return Err(Drift(format!(
                "{CONFIG} no longer contains {required:?}; the mw-wsgw rig's assumptions \
                 about this repository's own mesh router no longer hold"
            )));
        }
    }
    let mut out = substitute_cn(source, SUBJECT_PREFIXES[0], node_cn)?;
    out = substitute_cn(&out, SUBJECT_PREFIXES[1], tool_cn)?;

    let at = out.find(RULES_ANCHOR).ok_or_else(|| {
        Drift(format!(
            "no {RULES_ANCHOR:?} in {CONFIG}, so the rig's telemetry rules cannot be added; \
             without them the endpoint's certificate may not publish and every publish \
             test would be denied silently"
        ))
    })? + RULES_ANCHOR.len();
    let mut text = String::with_capacity(out.len() + 640);
    text.push_str(out.get(..at).unwrap_or_default());
    text.push_str(&rig_rules());
    text.push_str(out.get(at..).unwrap_or_default());

    // A rule no policy names has no effect, so both policies must name
    // the new rules.
    for anchor in POLICY_ANCHORS {
        if !text.contains(anchor) {
            return Err(Drift(format!(
                "no policy starting {anchor:?} in {CONFIG}, so the rig's telemetry rules \
                 cannot be granted to a subject; a rule no policy names has no effect"
            )));
        }
        let named = format!(
            "rules: [\"{}\", \"{}\", {}",
            RIG_RULES[0],
            RIG_RULES[1],
            anchor.trim_start_matches("rules: [")
        );
        text = text.replace(anchor, &named);
    }
    Ok(text)
}

/// Makes sure [`IMAGE`] is in the daemon's store, at most once per test
/// process, and before any `docker run` names it.
///
/// # Why `docker run` must never be the one to pull
///
/// `docker run` of an absent image is not one request. The CLI asks the
/// daemon to create the container, is told the image is not there, pulls
/// it, and asks for the *same create again under the same name*. A test
/// binary's rigs start on parallel threads, so on a machine without the
/// image six `docker run`s each pulled it, the six pulls ended together,
/// and six second creates reached the daemon in one instant. That is the
/// run in which one rig was refused with `Conflict. The container name
/// "/mw-wsgw-rig-…" is already in use`.
///
/// The pull is not what took the name. In the docker that ran (29.4.2) a
/// create refused for want of an image fails before it reserves anything,
/// so a name in use had been given to two creates: two rigs had drawn one
/// name, which `unique_name` now rules out. What the pull did was line
/// every rig's create up on the same instant and turn each `docker run`
/// into two creates. With the image present, and `--pull never` on the
/// `docker run` below, there is exactly one create per rig and no herd.
///
/// # Once, and everyone else waits
///
/// `OnceLock::get_or_init` runs one initialiser and blocks every other
/// caller until it has finished, which is exactly the property needed:
/// the first rig inspects and, if it must, pulls; the rigs on the other
/// threads wait for that answer instead of racing it. The answer is kept
/// for the life of the process, the failure included — a registry that
/// refused once is reported by every rig with the same sentence rather
/// than retried six times in parallel. One answer per process is right
/// because [`super::docker`] settles on the same daemon every time it is
/// called in one process.
///
/// # Errors
///
/// A string saying that the image is absent and could not be pulled, with
/// `docker pull`'s own stderr: a registry or network failure, named as
/// one.
pub fn ensure_image(docker: &Docker) -> Result<(), String> {
    static PRESENT: OnceLock<Result<(), String>> = OnceLock::new();
    PRESENT.get_or_init(|| pull_if_absent(docker)).clone()
}

/// `docker image inspect`, and `docker pull` when that finds nothing.
///
/// A failed inspect is not told apart from an absent image: either way
/// the pull is what happens next, and its error is the one worth reading.
fn pull_if_absent(docker: &Docker) -> Result<(), String> {
    let present = docker
        .cmd()
        .args(["image", "inspect", "--format", "{{.Id}}", IMAGE])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("docker image inspect {IMAGE}: {e}"))?;
    if present.success() {
        return Ok(());
    }
    let pull = docker
        .cmd()
        .args(["pull", "--quiet", IMAGE])
        .output()
        .map_err(|e| format!("docker pull {IMAGE}: {e}"))?;
    if !pull.status.success() {
        return Err(format!(
            "the router image {IMAGE} is not in the docker daemon's store and `docker pull` \
             could not fetch it ({}). That is a registry or network failure, not a defect \
             in mw-wsgw:\n{}",
            pull.status,
            String::from_utf8_lossy(&pull.stderr)
        ));
    }
    Ok(())
}

/// A running router container, removed on drop.
pub struct Router {
    /// `tls/127.0.0.1:<port>` — the locator every party uses, and the
    /// value of `MW_ZENOH_ROUTER`.
    pub endpoint: String,
    /// The host port the container's 7447 is published on.
    pub port: u16,
    /// The derived config, kept on disk for a failing test to read.
    pub config_path: PathBuf,
    container: String,
    docker: Docker,
}

impl Router {
    /// Brings the router up with `pki`'s router certificate and an ACL
    /// naming `acl_tool_cn` as the operator subject.
    ///
    /// `acl_tool_cn` is separate from `pki.tool.cn` on purpose: passing a
    /// different string is how the "enrolled by the right CA, named by
    /// nothing in the ACL" case is built, where the handshake succeeds and
    /// then every key is denied.
    ///
    /// # Errors
    ///
    /// A string naming the step that failed. When the container started
    /// but its port never opened, `docker logs` is appended — a config
    /// zenohd rejects is otherwise completely silent from out here.
    pub fn up(
        docker: &Docker,
        pki: &Pki,
        dir: &Path,
        source_path: &Path,
        acl_tool_cn: &str,
    ) -> Result<Self, String> {
        Self::up_named(
            docker,
            pki,
            dir,
            source_path,
            acl_tool_cn,
            &unique_name(CONTAINER_PREFIX),
        )
    }

    /// [`Router::up`] with the container's name supplied.
    ///
    /// `up` is the only caller a rig has. This exists so that a test can
    /// hand in a name that is already taken and watch what the error path
    /// does with it (`rig.rs`,
    /// `a_name_conflict_on_docker_run_leaves_no_container_behind`).
    ///
    /// # Errors
    ///
    /// As [`Router::up`].
    pub fn up_named(
        docker: &Docker,
        pki: &Pki,
        dir: &Path,
        source_path: &Path,
        acl_tool_cn: &str,
        container: &str,
    ) -> Result<Self, String> {
        // Before anything is created: `docker run` must find the image
        // there and never pull it itself. See `ensure_image`.
        ensure_image(docker)?;

        let source = std::fs::read_to_string(source_path).map_err(|e| {
            format!(
                "{}: {e} — the mw-wsgw rig derives its router config from this \
                 repository's own",
                source_path.display()
            )
        })?;
        let config = derive(&source, &pki.node.cn, acl_tool_cn)
            .map_err(|d| format!("{}: {d}", source_path.display()))?;
        let config_path = dir.join("zenohd.json5");
        std::fs::write(&config_path, &config)
            .map_err(|e| format!("{}: {e}", config_path.display()))?;

        let port = free_port()?;
        // Exactly `scripts/zenoh-e2e.sh`'s arguments: the derived config
        // at the path the image is told to read, the router's credentials
        // directory as /etc/mesh/tls, and 7447 published on loopback only.
        // Plus `--pull never`: `ensure_image` has already answered, so an
        // image that is somehow absent now is an error to report, never a
        // reason for the CLI to pull and create a second time.
        let run = docker
            .cmd()
            .args([
                "run",
                "-d",
                "--pull",
                "never",
                "--name",
                container,
                "-p",
                &format!("127.0.0.1:{port}:7447"),
                "-v",
                &format!("{}:/etc/mesh/conf/zenohd.json5:ro", config_path.display()),
                "-v",
                &format!("{}:/etc/mesh/tls:ro", pki.router.dir.display()),
                IMAGE,
                "-c",
                "/etc/mesh/conf/zenohd.json5",
            ])
            .output()
            .map_err(|e| format!("docker run: {e}"))?;
        // The handle is built before the status is checked, so that a
        // container which started and then failed is still removed — and
        // so is one that was only *created*. That covers the name-conflict
        // case too: when `docker run` is refused because the name is
        // taken, this handle's `docker rm -f <name>` removes whatever is
        // registered under it as the error below propagates, and `rig.rs`
        // pins that with a real daemon. It is only right because the name
        // is this call's alone (`unique_name`): while two rigs could draw
        // one name, this same line would have removed the other rig's
        // router. What it cannot reach is a create still in flight inside
        // the daemon, which holds its name before the container is
        // registered — `docker rm -f` answers "no such container" for it
        // and exits 0. Nothing can be in that state under a name that was
        // handed out once.
        let router = Router {
            endpoint: format!("tls/127.0.0.1:{port}"),
            port,
            config_path,
            container: container.to_owned(),
            docker: docker.clone(),
        };
        if !run.status.success() {
            return Err(format!(
                "docker run {IMAGE} failed ({}):\n{}",
                run.status,
                String::from_utf8_lossy(&run.stderr)
            ));
        }
        wait_until(
            || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok(),
            PORT_BUDGET,
            &format!("the router's TLS port 127.0.0.1:{port} to accept a connection"),
        )
        .map_err(|e| format!("{e}\n--- router log ---\n{}", router.logs()))?;
        Ok(router)
    }

    /// The container's name, so a test can assert the rig left none
    /// behind.
    pub fn container(&self) -> &str {
        &self.container
    }

    /// The container's log, stdout and stderr together.
    ///
    /// Attached to every failure that could be a router refusal, because
    /// an ACL denial and a rejected config are both invisible from the
    /// client side.
    pub fn logs(&self) -> String {
        self.docker
            .cmd()
            .args(["logs", "--tail", "60", &self.container])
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

    /// Writes the router's log to stderr (for a failing test).
    pub fn dump(&self) {
        let mut err = std::io::stderr();
        let _ = writeln!(
            err,
            "--- router log ({}) ---\n{}",
            self.container,
            self.logs()
        );
    }
}

impl Drop for Router {
    /// `docker rm -f`, by name — which removes whatever is registered
    /// under the name, running, exited or only created, and is therefore
    /// also what clears the holder after a refused `docker run`. A `Drop`
    /// that leaks a container is a bug: the next run would collide on
    /// nothing (no name is ever handed out twice) but the machine would
    /// accumulate stopped containers and a published port, and `/home` on
    /// the development host is already at 89%.
    fn drop(&mut self) {
        let removed = self
            .docker
            .cmd()
            .args(["rm", "-f", &self.container])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !removed.is_ok_and(|s| s.success()) {
            // Not a panic: a panic in `drop` during unwinding aborts, and
            // would replace a useful test failure with nothing.
            eprintln!(
                "WARNING: `docker rm -f {}` failed; remove it by hand",
                self.container
            );
        }
    }
}
