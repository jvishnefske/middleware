//! Rung C6: a signed payload on a **remote** `mw-posix-node` through a
//! mutual-TLS Zenoh router.
//!
//! What is remote and what is local is tabulated in
//! `docs/fleet-rung.md` §4. In one line: the payload is generated and
//! signed here, `bind`/`upload`/`start`/`info` go over the mesh, the plant
//! loop publishes and subscribes over the mesh, and the verdict and
//! evidence are computed here.
//!
//! # The three identities this module touches
//!
//! * the **mesh TLS identity** ([`Creds`]): a P-256 key and a certificate
//!   chain. It authenticates the transport to the *router* and signs
//!   nothing the node sees;
//! * the **payload signing key** (`mwctl`'s signer — `MW_SIGNER`, or a
//!   `--key`/`--pkcs11` override passed through): what the node verifies
//!   every deploy against, pinned by a claim;
//! * the OIDC session: not touched here at all. `mwctl enroll` used it to
//!   get the certificate; this module only reads files.
//!
//! # Claiming is out of band
//!
//! [`crate::deploy_remote`] never claims. `mwctl` refuses `trust claim` over Zenoh
//! and the router ACL denies `@mw/node/*/sys/trust/claim`, so a C6 deploy
//! *checks* the node's own record ([`crate::ctl::NODE_STATUS_KEY`], which
//! is what a posix node serves over the mesh) and, for an unclaimed node,
//! reports [`HilError::Unclaimed`] naming the propose/accept remedy.
//!
//! # What a client-side failure can and cannot tell you
//!
//! Zenoh 1.10 drops an ACL-denied message silently: a query the router
//! refuses and a query no node answers both look like "no reply". So "my
//! certificate's CN is not a subject in the router's ACL" and "the node is
//! not there" are **not** distinguishable on the deploy's own keys. They
//! are distinguishable with one extra observation, and [`classify_reach`]
//! makes it: an **echo probe** over the operator's own session pair. The
//! probe publishes a nonce on a key under the plant's own key space and
//! receives it on a second session with the same credentials. It uses
//! exactly the publish and subscribe rights the plant loop needs, so:
//!
//! | router session opens | echo returns | node answers `info` | verdict |
//! | --- | --- | --- | --- |
//! | no | — | — | [`HilError::RouterUnreachable`] — wrong CA, wrong port, router down |
//! | yes | no | — | [`HilError::OperatorDenied`] — the ACL does not list this CN |
//! | yes | yes | no | [`HilError::NodeSilent`] — the node is offline or on another router |
//!
//! The probe is honest about its own limits: a router that admits the
//! operator's queries but not its publications would be reported as a
//! denial, which is correct in the sense that matters — the plant loop
//! could not have run either.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use middleware::Key;
use middleware::transport::{Publisher, Subscriber};
use middleware::zenoh::{ClientTls, SessionConfig, ZenohTransport};

use crate::HilError;
use crate::ctl::{Ctl, NODE_STATUS_KEY, NodeBinding, NodeTrust, parse_binding, parse_node_status};
use crate::link::{CtlLink, PlantTransport, WheelsMsg};

/// The three files a mesh identity is: the root CA to trust, this
/// holder's certificate **chain** (leaf then issuing CA) and its private
/// key, PEM, named exactly `ca`, `cert` and `key` in one directory.
///
/// That layout is not ours: `mwctl::zlink::tls_from_dir` and the node's
/// `MW_ZENOH_TLS_DIR` both want exactly it. Note that `mwctl enroll` writes
/// `cert`, `ca` and `serial` and *never* a `key` — the key comes from
/// `mwctl key new --p256` and has to be placed beside them
/// (`docs/fleet-rung.md` §6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Creds {
    /// The directory itself.
    pub dir: PathBuf,
    /// `<dir>/ca` — the root the router's certificate must chain to.
    pub ca: PathBuf,
    /// `<dir>/cert` — leaf then issuing CA, concatenated.
    pub cert: PathBuf,
    /// `<dir>/key` — the leaf's private key.
    pub key: PathBuf,
}

/// The PEM header of a certificate block.
const PEM_CERT: &str = "-----BEGIN CERTIFICATE-----";

impl Creds {
    /// Validates `dir` **before any connection is attempted**: the three
    /// files exist, are readable, and hold what they claim to.
    ///
    /// Checked here rather than left to the TLS handshake because the
    /// handshake's diagnosis is poor: a missing `key` surfaces as a Zenoh
    /// configuration error and a `cert` holding only the leaf surfaces as
    /// the router's `UnknownIssuer`, pages away from the cause. Two checks
    /// in particular earn their place:
    ///
    /// * `cert` must hold **at least two** certificate blocks. Clients
    ///   trust the root alone, so every holder presents a chain; a leaf
    ///   without its issuing CA is refused by the router
    ///   (`docs/fleet-rung.md` §6, "TLS `UnknownIssuer`").
    /// * no path may contain `#`, `;`, `=`, `|`, `"` or `\`, because
    ///   `middleware::zenoh`'s `tls_path` refuses those — TLS parameters
    ///   ride in the endpoint string (`tls/host:port#key=value;…`), so
    ///   those characters would be read as syntax.
    ///
    /// # Errors
    ///
    /// [`HilError::Creds`] naming the file and what is wrong with it.
    pub fn validate(dir: &Path) -> Result<Creds, HilError> {
        let bad = |what: String| HilError::Creds(dir.to_path_buf(), what);
        let one = |name: &str| -> Result<PathBuf, HilError> {
            let p = dir.join(name);
            if !p.is_file() {
                return Err(bad(format!(
                    "no {name} file (ca, cert and key are needed; `mwctl enroll` writes \
                     cert, ca and serial — the key comes from `mwctl key new --p256`)"
                )));
            }
            match p.to_str() {
                Some(s) if s.contains(['#', ';', '=', '|', '"', '\\']) => Err(bad(format!(
                    "{name}: the path holds one of # ; = | \" \\, which a Zenoh TLS endpoint \
                     parameter cannot carry"
                ))),
                None => Err(bad(format!("{name}: the path is not UTF-8"))),
                Some(_) => Ok(p),
            }
        };
        let (ca, cert, key) = (one("ca")?, one("cert")?, one("key")?);
        let read = |p: &Path, name: &str| -> Result<String, HilError> {
            std::fs::read_to_string(p).map_err(|e| bad(format!("{name}: {e}")))
        };
        if !read(&ca, "ca")?.contains(PEM_CERT) {
            return Err(bad("ca: no PEM certificate block".to_owned()));
        }
        let chain = read(&cert, "cert")?;
        let depth = chain.matches(PEM_CERT).count();
        if depth < 2 {
            return Err(bad(format!(
                "cert: {depth} certificate block(s); a holder presents a chain — the leaf \
                 then its issuing CA, concatenated — because clients trust the root alone. \
                 A leaf on its own is refused by the router as UnknownIssuer"
            )));
        }
        if !read(&key, "key")?.contains("-----BEGIN") {
            return Err(bad("key: no PEM block".to_owned()));
        }
        Ok(Creds {
            dir: dir.to_path_buf(),
            ca,
            cert,
            key,
        })
    }

    /// These credentials as middleware's TLS client configuration.
    #[must_use]
    pub fn client_tls(&self) -> ClientTls {
        ClientTls {
            ca: self.ca.clone(),
            cert: self.cert.clone(),
            key: self.key.clone(),
        }
    }
}

/// What the tool can say about the certificate it presented.
///
/// # Why `cn_asserted` and not `cn`
///
/// The node **cannot learn** the operator's CN. `mwctl` hands rustls three
/// file paths and never parses the certificate; the CN is not in the query
/// attachment; and `middleware/src/zenoh/responder.rs` builds its
/// `RequestMeta` from `RequestMeta::NONE`, so the responder authenticates
/// nothing. The CN here is read from the file this tool is about to
/// present — a **self-assertion by the tool**, checked by the router and by
/// nobody else in the chain of custody of this record. Writing it down as
/// though the node had authenticated it would be a lie in an evidence
/// record, so the field is named for what it is. The attributable identity
/// is the payload signing key the node pinned
/// ([`NodeTrust::pinned_key`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorCert {
    /// The CN of the leaf certificate this tool presents.
    pub cn_asserted: String,
    /// SHA-256 of the leaf certificate's DER, lowercase hex.
    pub cert_sha256: String,
    /// How many certificates the presented chain holds.
    pub chain_depth: usize,
}

/// Reads the leaf of a PEM chain: its CN and the SHA-256 of its DER.
///
/// # Errors
///
/// [`HilError::Creds`] when the file is not a PEM chain, the leaf does not
/// parse as X.509, or it carries no common name.
pub fn read_operator_cert(cert: &Path) -> Result<OperatorCert, HilError> {
    let bad = |what: String| HilError::Creds(cert.to_path_buf(), what);
    let pem = std::fs::read(cert).map_err(|e| bad(e.to_string()))?;
    let depth = String::from_utf8_lossy(&pem).matches(PEM_CERT).count();
    let (_, block) =
        x509_parser::pem::parse_x509_pem(&pem).map_err(|e| bad(format!("not PEM: {e}")))?;
    use x509_parser::prelude::FromDer as _;
    let (_, leaf) = x509_parser::prelude::X509Certificate::from_der(&block.contents)
        .map_err(|e| bad(format!("leaf is not X.509: {e}")))?;
    let cn = leaf
        .subject()
        .iter_common_name()
        .next()
        .and_then(|a| a.as_str().ok())
        .ok_or_else(|| bad("the leaf certificate carries no common name".to_owned()))?;
    Ok(OperatorCert {
        cn_asserted: cn.to_owned(),
        cert_sha256: crate::hex(&middleware::loader::sha256::ImageHash::digest(
            &block.contents,
        )),
        chain_depth: depth,
    })
}

/// The exact message a `mwctl` built without the Zenoh feature prints when
/// a `--zenoh` command is run (`middleware/tools/mwctl/src/main.rs`).
///
/// Pinned against the middleware checkout by
/// `fleet_requires_a_zenoh_capable_mwctl`, so an upstream reword cannot
/// turn this probe into a silent pass.
pub const NO_ZENOH_MESSAGE: &str = "this mwctl was built without Zenoh";

/// Checks that `mwctl` was built with `--features zenoh`, **without
/// attempting any connection**.
///
/// `mwctl`'s `zenoh` feature is off by default, and
/// `MiddlewareTools::ensure_built` only checks that the binary *exists*, so
/// a zenoh-less `mwctl` is easy to end up with and fails at the point of
/// use — after the rig has already declared the target reachable
/// (`docs/fleet-rung.md` §5.1). The probe runs a `--zenoh` command with a
/// credentials directory that cannot exist: with the feature, `mwctl`
/// resolves `--zenoh-tls-dir` *before* opening the session and fails on the
/// missing `ca`; without it, `run_zenoh` is the stub that prints
/// [`NO_ZENOH_MESSAGE`] and returns. Either way nothing is dialled.
///
/// # Errors
///
/// [`HilError::NoZenoh`] when the binary is the zenoh-less build, or
/// [`HilError::Spawn`] when it cannot be run at all.
pub fn probe_zenoh_feature(mwctl: &Path) -> Result<(), HilError> {
    // A locator that is syntactically fine and never dialled, and a
    // credentials directory under a path component that cannot be a
    // directory, so the check cannot be defeated by a stray file.
    let out = std::process::Command::new(mwctl)
        .args([
            "--zenoh",
            "tls/127.0.0.1:1",
            "--zenoh-tls-dir",
            "/dev/null/aluda-zenoh-probe",
            "--node",
            "0000000000000000",
            "info",
        ])
        .output()
        .map_err(|e| HilError::Spawn("mwctl", e.to_string()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if text.contains(NO_ZENOH_MESSAGE) {
        Err(HilError::NoZenoh(mwctl.to_path_buf()))
    } else {
        Ok(())
    }
}

/// A Zenoh **client** session with the operator's credentials.
///
/// Client, not peer, and not by accident: Zenoh 1.10 does not relay
/// between two peers of one router, and the node is a peer, so a peer-mode
/// operator session cannot reach it (`docs/fleet-rung.md` §2). A client
/// also fails `open` when it cannot reach its endpoint, which is what makes
/// [`HilError::RouterUnreachable`] a real diagnosis rather than a timeout.
pub struct MeshSession {
    rt: tokio::runtime::Runtime,
    /// Declares subscribers.
    transport: ZenohTransport,
    /// Publishes.
    ///
    /// One transport value behind a lock rather than a clone per
    /// publication: cloning a `ZenohTransport` shares the session but
    /// *starts fresh publication streams* (its own origin and sequence
    /// counters), so publishing from a new clone each tick would number
    /// every pose its own one-sample stream and make a subscriber's gap
    /// detection meaningless. The plant loop publishes from one thread, so
    /// the lock is never contended.
    publisher: std::sync::Mutex<ZenohTransport>,
}

impl MeshSession {
    /// Opens a client session to `endpoint` with `creds`.
    ///
    /// # Errors
    ///
    /// [`HilError::RouterUnreachable`] when the session cannot be opened:
    /// the router is down, the port is wrong, or the credentials do not
    /// satisfy it (wrong CA, expired, missing chain).
    pub fn open(endpoint: &str, creds: &Creds) -> Result<Self, HilError> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| HilError::Zenoh(format!("tokio: {e}")))?;
        let config = SessionConfig::new()
            .client()
            .connect(endpoint.to_owned())
            .client_tls(creds.client_tls())
            .build()
            .map_err(|e| HilError::Zenoh(format!("config: {e}")))?;
        let transport =
            rt.block_on(ZenohTransport::open(config))
                .map_err(|e| HilError::RouterUnreachable {
                    endpoint: endpoint.to_owned(),
                    detail: e.to_string(),
                })?;
        Ok(MeshSession {
            rt,
            publisher: std::sync::Mutex::new(transport.clone()),
            transport,
        })
    }

    /// Publishes little-endian `f64`s on `key`.
    ///
    /// # Errors
    ///
    /// [`HilError::Deploy`] for an invalid key, [`HilError::Zenoh`] when
    /// the put fails or the publisher's lock was poisoned by a panic on
    /// another thread.
    pub fn publish_f64s(&self, key: &str, values: &[f64]) -> Result<(), HilError> {
        let k = Key::new(key).map_err(|e| HilError::Deploy(format!("key {key:?}: {e:?}")))?;
        let payload: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut tx = self
            .publisher
            .lock()
            .map_err(|_| HilError::Zenoh("the publisher's lock is poisoned".to_owned()))?;
        self.rt
            .block_on(tx.publish(k, &payload))
            .map_err(|e| HilError::Zenoh(format!("publish {key}: {e}")))
    }

    /// Subscribes to `key`, forwarding every 16-byte sample to the returned
    /// channel as a [`WheelsMsg`] and counting the rest.
    ///
    /// The forwarding task mirrors [`crate::serial::PlantLink`]'s reader
    /// thread: the plant loop's single wait primitive stays
    /// `recv_timeout`, with no async in the control path.
    ///
    /// # Errors
    ///
    /// [`HilError::Zenoh`] when the subscriber cannot be declared.
    fn wheels_channel(
        &self,
        key: &str,
    ) -> Result<(mpsc::Receiver<WheelsMsg>, std::sync::Arc<Malformed>), HilError> {
        let k = Key::new(key).map_err(|e| HilError::Deploy(format!("key {key:?}: {e:?}")))?;
        let mut sub = self
            .rt
            .block_on(self.transport.subscriber(k))
            .map_err(|e| HilError::Zenoh(format!("subscribe {key}: {e}")))?;
        let (tx, rx) = mpsc::channel();
        let malformed = std::sync::Arc::new(Malformed::default());
        let counter = std::sync::Arc::clone(&malformed);
        self.rt.spawn(async move {
            let mut buf = [0u8; 1024];
            loop {
                match sub.recv(&mut buf).await {
                    Err(_) => return,
                    Ok(sample) => {
                        let at = Instant::now();
                        let payload = sample.payload;
                        if payload.len() == 16 {
                            let f = |i: usize| {
                                let mut b = [0u8; 8];
                                b.copy_from_slice(payload.get(i..i + 8).unwrap_or(&[0u8; 8]));
                                f64::from_le_bytes(b)
                            };
                            if tx
                                .send(WheelsMsg {
                                    at,
                                    wheels: [f(0), f(8)],
                                })
                                .is_err()
                            {
                                return;
                            }
                        } else {
                            counter.bump();
                        }
                    }
                }
            }
        });
        Ok((rx, malformed))
    }

    /// The echo probe of the module docs: can this identity publish and
    /// subscribe through the router at all?
    ///
    /// Two sessions with the same credentials: one subscribes, the other
    /// publishes a nonce. A subscriber declared with Zenoh's remote-only
    /// origin does not hear its own session, so an echo that arrives
    /// travelled the router.
    ///
    /// # Errors
    ///
    /// [`HilError::Zenoh`] on a declaration failure.
    fn echo_once(&self, key: &str, publisher: &MeshSession, within: Duration) -> bool {
        let Ok((rx, _)) = self.wheels_channel(key) else {
            return false;
        };
        // 16 bytes so the wheels decoder accepts it; the values are a
        // nonce, never applied to anything.
        let nonce = [f64::from(std::process::id()), 1.0];
        let deadline = Instant::now() + within;
        loop {
            let left = match deadline.checked_duration_since(Instant::now()) {
                Some(d) if !d.is_zero() => d,
                _ => return false,
            };
            if publisher.publish_f64s(key, &nonce).is_err() {
                return false;
            }
            match rx.recv_timeout(left.min(Duration::from_millis(250))) {
                Ok(_) => return true,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return false,
            }
        }
    }
}

/// A count of wheels samples with the wrong length, shared with the
/// forwarding task.
#[derive(Debug, Default)]
pub struct Malformed(std::sync::atomic::AtomicU32);

impl Malformed {
    fn bump(&self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// The count so far.
    #[must_use]
    pub fn get(&self) -> u32 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// The plant's end of the loop over the mesh: the C6 counterpart of
/// [`crate::serial::PlantLink`].
///
/// `PlantLink` cannot serve here — it is a `File` plus a blocking reader
/// thread on a file descriptor — but the *shape* is the same, so
/// `crate::plant::run_plant` drives either through
/// [`PlantTransport`].
pub struct MeshPlantLink {
    session: MeshSession,
    rx: mpsc::Receiver<WheelsMsg>,
    malformed: std::sync::Arc<Malformed>,
    closed: bool,
}

impl MeshPlantLink {
    /// Opens a client session on `endpoint` and subscribes to
    /// `wheels_key`.
    ///
    /// # Errors
    ///
    /// [`HilError::RouterUnreachable`] or [`HilError::Zenoh`].
    pub fn open(endpoint: &str, creds: &Creds, wheels_key: &str) -> Result<Self, HilError> {
        let session = MeshSession::open(endpoint, creds)?;
        let (rx, malformed) = session.wheels_channel(wheels_key)?;
        Ok(MeshPlantLink {
            session,
            rx,
            malformed,
            closed: false,
        })
    }
}

impl PlantTransport for MeshPlantLink {
    fn publish_f64s(&mut self, key: &str, values: &[f64]) -> Result<(), HilError> {
        self.session.publish_f64s(key, values)
    }

    fn wheels_until(&mut self, deadline: Instant) -> Result<Vec<WheelsMsg>, HilError> {
        let mut got = Vec::new();
        loop {
            let Some(left) = deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
            else {
                return Ok(got);
            };
            match self.rx.recv_timeout(left) {
                Ok(msg) => got.push(msg),
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(got),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if self.closed {
                        return Err(HilError::LinkClosed);
                    }
                    self.closed = true;
                }
            }
        }
    }

    fn malformed_wheels(&self) -> u32 {
        self.malformed.get()
    }
}

/// Where the probe's nonce goes: under the plant's own key space, so it
/// needs no right the plant loop does not already need.
const ECHO_KEY: &str = "app/robot/aluda-echo";

/// How long the echo probe waits before calling the operator denied.
const ECHO_BUDGET: Duration = Duration::from_secs(5);

/// Decides which of the three mesh failures happened (module docs) and
/// returns it as the error to report.
///
/// Call this only after the deploy's own calls have failed; it is a
/// diagnosis, not a precondition. It returns a [`HilError`] rather than a
/// `Result` because there is no success case: something has already gone
/// wrong, and this says what.
#[must_use]
pub fn classify_reach(endpoint: &str, creds: &Creds, node_id: &str, cn: &str) -> HilError {
    let sessions = MeshSession::open(endpoint, creds).and_then(|subscriber| {
        MeshSession::open(endpoint, creds).map(|publisher| (subscriber, publisher))
    });
    let (subscriber, publisher) = match sessions {
        Ok(pair) => pair,
        // The session will not open at all: the router is not there, or it
        // refuses these credentials.
        Err(e) => return e,
    };
    if subscriber.echo_once(ECHO_KEY, &publisher, ECHO_BUDGET) {
        HilError::NodeSilent {
            node_id: node_id.to_owned(),
            endpoint: endpoint.to_owned(),
        }
    } else {
        HilError::OperatorDenied {
            cn: cn.to_owned(),
            endpoint: endpoint.to_owned(),
        }
    }
}

/// What the node told us about itself before the deploy.
#[derive(Debug, Clone)]
pub struct RemoteNode {
    /// `mwctl info` facts.
    pub info: crate::ctl::NodeInfo,
    /// `mwctl trust info` facts.
    pub trust: NodeTrust,
}

/// Reaches `node_id` through `endpoint` and reports what it is: ABI, the
/// node id *it* reported, and its root of trust.
///
/// This is the step that makes "reachable" mean something. It runs after
/// [`probe_zenoh_feature`] and after [`Creds::validate`], so by the time a
/// query is sent the tool is known to be able to send one.
///
/// # Errors
///
/// [`HilError::RouterUnreachable`], [`HilError::OperatorDenied`] or
/// [`HilError::NodeSilent`] as [`classify_reach`] decides;
/// [`HilError::Deploy`] when the node answers something unparseable;
/// [`HilError::NodeIdMismatch`] when another node answered.
pub fn reach(ctl: &Ctl, creds: &Creds, cert: &OperatorCert) -> Result<RemoteNode, HilError> {
    let (Some(endpoint), Some(node_id)) = (ctl.link().router_endpoint(), ctl.link().node_id())
    else {
        return Err(HilError::Deploy(
            "reach() needs a mesh link (--zenoh and --node)".to_owned(),
        ));
    };
    let text = match ctl.run(&["info"]) {
        Ok(text) => text,
        Err(_) => return Err(classify_reach(endpoint, creds, node_id, &cert.cn_asserted)),
    };
    let info = crate::ctl::parse_info(&text)?;
    if info.node_id != node_id {
        return Err(HilError::NodeIdMismatch {
            asked: node_id.to_owned(),
            answered: info.node_id,
        });
    }
    // The node's own record, not `trust info`: see
    // `crate::ctl::NODE_STATUS_KEY` for why that key is not served over
    // the mesh.
    let status = ctl.run(&["request", NODE_STATUS_KEY])?;
    let trust = parse_node_status(&status).ok_or_else(|| {
        HilError::Deploy(format!("unparseable {NODE_STATUS_KEY} record:\n{status}"))
    })?;
    Ok(RemoteNode { info, trust })
}

/// Reads back the binding record the node holds (`mwctl binding`).
///
/// # Errors
///
/// [`HilError::Mwctl`] when the query fails, [`HilError::Deploy`] when the
/// answer does not parse.
pub fn read_binding(ctl: &Ctl) -> Result<NodeBinding, HilError> {
    let text = ctl.run(&["binding"])?;
    parse_binding(&text).ok_or_else(|| HilError::Deploy(format!("unparseable binding:\n{text}")))
}

/// The C6 link for `target`.
#[must_use]
pub fn mesh_link(endpoint: &str, creds: &Creds, node_id: &str) -> CtlLink {
    CtlLink::mesh(endpoint, &creds.dir, node_id)
}

/// A node id is 16 lowercase hex digits. Checked rather than assumed: on
/// the mesh an id is a routing key, and a wrong one reaches nothing or, if
/// it collides, the wrong board.
///
/// # Errors
///
/// [`HilError::BadNodeId`] with what was wrong.
pub fn check_node_id(id: &str) -> Result<(), HilError> {
    let ok = id.len() == 16
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if ok {
        Ok(())
    } else {
        Err(HilError::BadNodeId(id.to_owned()))
    }
}
