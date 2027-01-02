//! Hardware-in-the-loop (HIL) harness on a `mw-posix-node`: the signed
//! payload image deployed through the product's own tools and the
//! `aluda-sim` plant closing the loop over a real link, judged against the
//! §4.2 goldens within a wall-clock tolerance profile.
//!
//! Two rungs share this crate, and almost all of it:
//!
//! ```text
//!  C5 (M5), a local node over a PTY
//!
//!  plant loop (this crate)          socat PTY pair         mw-posix-node
//!  aluda-sim RK4 @ 1 ms  ── robot/pose ──▶ host.pty ═════▶ node.pty ──▶ payload.wasm
//!  wall-clock Ts = 10 ms ◀─ robot/wheels ── host.pty ◀════ node.pty ◀── (wasm-host)
//!                                                             │
//!                 in-process Zenoh listener  ◀── MW_ZENOH_ROUTER (required by the node)
//!
//!  C6 (M7), a remote node through a mutual-TLS router
//!
//!  plant loop (this crate)        zenohd 1.10.1          mw-posix-node (peer)
//!  aluda-sim RK4 @ 1 ms  ─ app/robot/pose ─▶ mTLS ══▶ gateway downlink ──▶ payload.wasm
//!  wall-clock Ts = 10 ms ◀ app/robot/wheels ─ mTLS ◀══ gateway uplink  ◀── (wasm-host)
//!                      │
//!            mwctl --zenoh --zenoh-tls-dir --node  (bind, upload --start, info)
//! ```
//!
//! What differs between them is exactly three things, and each of them is
//! one module:
//!
//! * [`link`] — the `mwctl` argv prefix, and the trait the plant loop's end
//!   of the link implements;
//! * [`binding`] — the channel→key map, because the mesh only bridges
//!   `app/**`. The **image is byte-identical**: the binding record is
//!   separate from the image, so the same `payload.wasm` and the same
//!   golden serve both rungs;
//! * [`verdict`]'s tolerance profile — C5's normative §7.5 row, or C6's
//!   with the timing rows widened by measurement.
//!
//! A third way in shares all of C5's choices and none of its rig:
//! [`board`] deploys to a **real board on a USB serial cable** (`aluda
//! deploy --port`), where the node already exists and the trust record
//! outlives the run.
//!
//! Everything else — [`ctl`]'s deploy verb sequence, [`plant`]'s wall-clock
//! loop and HIL-04 statistics, [`verdict`]'s judging, [`evidence`]'s
//! record — is written once and serves both.
//!
//! Not measurable on either rig (documented, not faked): payload **fuel**
//! (RL-019 metering lives inside `wasm-host`; the node does not report it
//! over the serial protocol — SIL covers it) and the trace digest / rung
//! C3 bit-identity (SIL's job).

use std::fmt;
use std::path::{Path, PathBuf};

use middleware::loader::sha256::ImageHash;
use middleware::serial::frame::FrameError;

pub mod binding;
pub mod board;
pub mod component;
pub mod ctl;
pub mod evidence;
pub mod fleet;
pub mod link;
pub mod mesh;
pub mod plant;
pub mod rig;
pub mod serial;
pub mod verdict;

pub use binding::Binding;
pub use board::{SerialDeploy, deploy_serial};
pub use component::{ComponentDeploy, deploy_component};
pub use ctl::{Ctl, DeployPlan, NodeInfo, run_deploy};
pub use evidence::{ImageFacts, RunFacts};
pub use fleet::{Confirmation, FleetMember, FleetReport, RemoteFleet, Selection, deploy_fleet};
pub use link::{CtlLink, PlantTransport, WheelsMsg};
pub use plant::{HilMetrics, HilStats, PlantRun, run_plant};
pub use rig::{MiddlewareTools, Rig};
pub use verdict::{C5_HIL, C6_MESH, Golden, Tolerances, Verdict, judge, load_golden};

/// Why a HIL run failed.
#[derive(Debug)]
pub enum HilError {
    /// Filesystem error with the path involved.
    Io(PathBuf, std::io::Error),
    /// Read/write on the serial link failed.
    LinkIo(std::io::Error),
    /// The link closed (the PTY went away, or the mesh subscriber ended).
    LinkClosed,
    /// A frame could not be encoded.
    Frame(FrameError),
    /// A child process could not be spawned.
    Spawn(&'static str, String),
    /// An `mwctl` step failed; its full output is attached.
    Mwctl {
        /// The arguments of the failed invocation.
        args: String,
        /// The exit status.
        status: String,
        /// Captured stdout+stderr plus, when there is a local node, its
        /// log tail.
        output: String,
    },
    /// A deploy step did not reach its expected state.
    Deploy(String),
    /// A Zenoh session failed.
    Zenoh(String),
    /// Building the middleware binaries failed.
    Build(String),
    /// A required tool/checkout is missing.
    MissingTool(PathBuf, String),
    /// Resolving or building the payload images failed.
    Sil(aluda_sil::SilError),
    /// No reference scenario with that name.
    UnknownScenario(String),
    /// The goal publication alone drove the wheels (RL-011).
    GoalDrove(usize),
    /// The golden file could not be read.
    Golden(String),
    /// A mesh credentials directory is not usable (AL-FLT-09). Caught
    /// before any connection is attempted.
    Creds(PathBuf, String),
    /// This `mwctl` was built without `--features zenoh` (AL-FLT-10).
    NoZenoh(PathBuf),
    /// A node id is not 16 lowercase hex digits.
    BadNodeId(String),
    /// The Zenoh client session would not open (AL-FLT-06): the router is
    /// not there, or it refuses these credentials.
    RouterUnreachable {
        /// The endpoint that was dialled.
        endpoint: String,
        /// What Zenoh said.
        detail: String,
    },
    /// The router admits the link but not this identity (AL-FLT-07).
    OperatorDenied {
        /// The CN this tool presented.
        cn: String,
        /// The router.
        endpoint: String,
    },
    /// The mesh works for this identity but the node does not answer
    /// (AL-FLT-08).
    NodeSilent {
        /// The node id that was asked.
        node_id: String,
        /// The router.
        endpoint: String,
    },
    /// A node answered, but not the one that was asked for.
    NodeIdMismatch {
        /// The id `--node` named.
        asked: String,
        /// The id the answer carried.
        answered: String,
    },
    /// The node has pinned no payload signing key, so it would refuse the
    /// deploy. Claiming is out of band by design.
    Unclaimed(String),
    /// A fleet selection resolved to no nodes (AL-FLT-12). There is no
    /// enumeration to fall back on, so an empty selection is a mistake
    /// rather than "all of them".
    EmptySelection,
    /// A fleet deploy's confirmation did not name the selection's member
    /// count (AL-FLT-13).
    Unconfirmed {
        /// The count the operator confirmed.
        confirmed: usize,
        /// The count the selection actually holds.
        selected: usize,
    },
    /// Nothing answered `mwctl info` on a board's serial port.
    BoardSilent {
        /// The port that was asked.
        port: PathBuf,
        /// What `mwctl` (or the filesystem) said.
        detail: String,
    },
    /// The board has pinned a payload signing key that is not the one this
    /// deploy would sign with.
    PinnedElsewhere {
        /// The board's serial port.
        port: PathBuf,
        /// The pinned key as the board reported it.
        pinned: String,
        /// The signer this deploy would sign with, as shown to the
        /// operator (a key file, `pkcs11:<LABEL>`, or mwctl's default).
        signer: String,
    },
    /// No signer flag was given and `mwctl signer` says there is no
    /// default signer. Carries `mwctl`'s own words.
    NoSigner(String),
    /// No signer flag was given and this `mwctl` predates `mwctl signer`,
    /// so it cannot say what its default signer is.
    SignerUnsupported(PathBuf),
}

impl fmt::Display for HilError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HilError::Io(path, e) => write!(f, "{}: {e}", path.display()),
            HilError::LinkIo(e) => write!(f, "serial link: {e}"),
            HilError::LinkClosed => write!(f, "link closed"),
            HilError::Frame(e) => write!(f, "frame encode: {e:?}"),
            HilError::Spawn(name, e) => write!(f, "spawn {name}: {e}"),
            HilError::Mwctl {
                args,
                status,
                output,
            } => write!(f, "mwctl {args} failed ({status}):\n{output}"),
            HilError::Deploy(msg) => write!(f, "deploy: {msg}"),
            HilError::Zenoh(msg) => write!(f, "zenoh: {msg}"),
            HilError::Build(msg) => write!(f, "middleware build: {msg}"),
            HilError::MissingTool(path, what) => {
                write!(f, "{}: missing {what}", path.display())
            }
            HilError::Sil(e) => write!(f, "image: {e}"),
            HilError::UnknownScenario(name) => write!(f, "unknown scenario {name:?}"),
            HilError::GoalDrove(n) => write!(
                f,
                "the goal delivery alone produced {n} wheels publication(s); it must produce none"
            ),
            HilError::Golden(msg) => write!(f, "golden: {msg}"),
            HilError::Creds(dir, what) => write!(f, "mesh credentials {}: {what}", dir.display()),
            HilError::NoZenoh(path) => write!(
                f,
                "{} was built without Zenoh, so it cannot reach a mesh node: \
                 rebuild it with `cargo build -p mwctl --features zenoh`",
                path.display()
            ),
            HilError::BadNodeId(id) => write!(
                f,
                "node id {id:?} is not 16 lowercase hex digits; on a shared mesh the id is a \
                 routing key, so it is never defaulted — read it from `mwctl info` on the node \
                 or from its certificate CN (kd240-<id>)"
            ),
            HilError::RouterUnreachable { endpoint, detail } => write!(
                f,
                "the mesh router {endpoint} could not be reached: {detail}\n\
                 check MW_ZENOH_ROUTER, that the locator starts with `tls/` (TLS parameters are \
                 attached only to tls/ endpoints), and that --zenoh-tls-dir holds a `ca` that is \
                 the root this router's certificate chains to"
            ),
            HilError::OperatorDenied { cn, endpoint } => write!(
                f,
                "the router {endpoint} accepted the TLS connection and then denied every key: \
                 the certificate CN {cn:?} is not a subject in its access-control list. \
                 Enrol with a CN the list names (`mwctl enroll --profile tool --cn tool-<name>`) \
                 or add the subject to the router. This is not the node being offline: the \
                 operator's own publish/subscribe echo through the router did not come back."
            ),
            HilError::NodeSilent { node_id, endpoint } => write!(
                f,
                "node {node_id} did not answer through {endpoint} within the poll budget, \
                 although this identity can publish and subscribe through the router. \
                 The node is offline, is connected to another router, or has a different id: \
                 check its MW_ZENOH_ROUTER and run `mwctl scout` on its network."
            ),
            HilError::NodeIdMismatch { asked, answered } => write!(
                f,
                "asked for node {asked} and node {answered} answered; two nodes share an id, or \
                 the id is wrong"
            ),
            HilError::Unclaimed(node_id) => write!(
                f,
                "node {node_id} has pinned no payload signing key, so it would refuse this \
                 deploy. Claiming is out of band by design — `mwctl trust claim` is refused \
                 over the mesh and the router denies the key. Either claim over the node's \
                 local serial port, or use the two-step path: `mwctl --zenoh … trust propose`, \
                 then `mw-posix-node trust accept <fingerprint>` as root on the node."
            ),
            HilError::EmptySelection => write!(
                f,
                "no nodes selected: a fleet deploy takes an explicit list of node ids \
                 (--node <id>, repeated, or a comma-separated list). There is no enumeration \
                 to default to — no endpoint this tool can call lists the enrolled nodes \
                 (docs/fleet-rung.md §12.1), so an empty selection is never \"all of them\"."
            ),
            HilError::Unconfirmed {
                confirmed,
                selected,
            } => write!(
                f,
                "refusing to deploy: --confirm-nodes {confirmed} does not match the \
                 {selected} node(s) selected. The count is confirmed rather than a bare --yes \
                 so that an edited node list invalidates a stale confirmation instead of \
                 quietly deploying to a different fleet."
            ),
            HilError::BoardSilent { port, detail } => write!(
                f,
                "no board answered on {}: {detail}\n\
                 next: at the repository root run `just discover usb` — it lists every board on USB \
                 with its port and what it needs. A board that was just powered on may still be \
                 booting (run this again in a few seconds); a port another program has open \
                 (a terminal, a second mwctl) answers nobody; a port you may not open needs \
                 `just provision udev` there.",
                port.display()
            ),
            HilError::PinnedElsewhere {
                port,
                pinned,
                signer,
            } => write!(
                f,
                "the board on {} has already pinned a payload signing key that is not the one \
                 this deploy signs with ({signer}):\n\
                 \x20 pinned: {pinned}\n\
                 next: sign with the key it was claimed with (`--key <that file>`, `--pkcs11 \
                 <LABEL>`, or MW_SIGNER; `mwctl key pub <file>` and `mwctl signer` print a \
                 public key to compare). To pin a new key the old record has to go, which \
                 needs presence, not a signature: at the repository root `just provision erase \
                 <index>` where the board supports it, or on a Linux board stop mw-posix-node \
                 and delete the trust record in its state directory.",
                port.display()
            ),
            HilError::NoSigner(said) => {
                write!(
                    f,
                    "no payload signer: set MW_SIGNER=pkcs11:<LABEL> (or a key file), or pass \
                     --key/--pkcs11"
                )?;
                if said.is_empty() {
                    Ok(())
                } else {
                    write!(f, "\n  `mwctl signer` said: {said}")
                }
            }
            HilError::SignerUnsupported(mwctl) => write!(
                f,
                "no signer flag was given, and {} is too old to name a default signer: it has \
                 no `signer` command, so MW_SIGNER and its config file mean nothing to it. \
                 Pass --key <KEYFILE> or --pkcs11 <LABEL>, or update mwctl (at the repository root: \
                 `cargo build -p mwctl`).",
                mwctl.display()
            ),
        }
    }
}

impl std::error::Error for HilError {}

impl From<aluda_sil::SilError> for HilError {
    fn from(e: aluda_sil::SilError) -> Self {
        HilError::Sil(e)
    }
}

/// The workspace root (this crate lives at `crates/aluda-hil`).
#[must_use]
pub fn workspace_root() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    root.canonicalize().unwrap_or(root)
}

/// Everything one end-to-end run produced.
#[derive(Debug)]
pub struct HilOutcome {
    /// The rung judged at: `"C5"` or `"C6"`.
    pub rung: &'static str,
    /// The scenario run.
    pub scenario: String,
    /// The resolved image.
    pub image: ImageFacts,
    /// The plant run (metrics, HIL-04 stats, traces).
    pub run: PlantRun,
    /// Golden values judged against.
    pub golden: Golden,
    /// The tolerance profile applied.
    pub tolerances: Tolerances,
    /// The per-metric and overall verdict.
    pub verdict: Verdict,
    /// Where the evidence record was written (run dir copy, target copy).
    pub evidence_paths: [PathBuf; 2],
    /// The run directory (kept only when `keep` was set).
    pub run_dir: PathBuf,
    /// The node id **the node itself reported**, which is not always the
    /// one that was asked for (`HilError::NodeIdMismatch` is the case
    /// where it is not). A fleet report keeps both.
    pub node_reported_id: String,
    /// The wasm ABI the node reported.
    pub abi_version: u32,
    /// The digest the node reported for the image it is bound to, when it
    /// served the key at all.
    pub payload_sha256_confirmed: Option<String>,
}

/// Resolves (building if needed) the image for `scenario` and reads its
/// facts.
fn resolve_image(
    scenario: &str,
    images: Option<&Path>,
) -> Result<(aluda_sim::Scenario, ImageFacts), HilError> {
    let s = aluda_sim::robot::reference_scenarios()
        .into_iter()
        .find(|s| s.name == scenario)
        .ok_or_else(|| HilError::UnknownScenario(scenario.to_string()))?;
    let root = workspace_root();
    let images_root = match images {
        Some(dir) => dir.to_path_buf(),
        None => aluda_sil::ensure_images(&root.join("target/aluda-hil/images"))?,
    };
    let image_dir = aluda_sil::image_dir_for(&images_root, &s)?;
    let set = aluda_sil::param_set_for(&s)
        .map(|set| set.name.to_string())
        .unwrap_or_default();
    let wasm_path = image_dir.join("payload.wasm");
    let wasm = std::fs::read(&wasm_path).map_err(|e| HilError::Io(wasm_path.clone(), e))?;
    Ok((
        s,
        ImageFacts {
            set,
            dir: image_dir,
            sha256: hex(&ImageHash::digest(&wasm)),
        },
    ))
}

/// Judges `run` against the golden for `scenario` at `tolerances`, writes
/// the evidence record in both places, and assembles the outcome.
fn finish(
    scenario: &aluda_sim::Scenario,
    image: ImageFacts,
    run: PlantRun,
    facts: &RunFacts,
    tolerances: &Tolerances,
    run_dir: &Path,
    evidence_tag: Option<&str>,
) -> Result<HilOutcome, HilError> {
    let root = workspace_root();
    let golden = load_golden(&root.join("golden/robot.toml"), &scenario.name)?;
    let verdict = judge(&run.metrics, &golden, tolerances);
    let record = evidence::build(
        &scenario.name,
        facts,
        &image,
        &golden,
        tolerances,
        &verdict,
        &run.stats,
    );
    let name = evidence::record_name(facts, &scenario.name, evidence_tag);
    let in_run = run_dir.join(&name);
    let in_target = root.join("target/aluda-hil").join(&name);
    evidence::write(&in_run, &record)?;
    evidence::write(&in_target, &record)?;
    Ok(HilOutcome {
        rung: facts.rung,
        scenario: scenario.name.clone(),
        image,
        run,
        golden,
        tolerances: *tolerances,
        verdict,
        evidence_paths: [in_run, in_target],
        run_dir: run_dir.to_path_buf(),
        node_reported_id: facts.node_id.clone(),
        abi_version: facts.abi_version,
        payload_sha256_confirmed: facts.payload_sha256_confirmed.clone(),
    })
}

/// Runs one scenario end to end at **rung C5**: resolve/build the image,
/// deploy it on a fresh local rig over a PTY, run the wall-clock plant
/// loop, judge against [`C5_HIL`], and write the evidence record.
///
/// `images`: a prebuilt `aluda build -o` root; `None` resolves like
/// `aluda-sil` (`ALUDA_SIL_WASM`, else build into
/// `target/aluda-hil/images`). `keep` preserves the run directory.
///
/// # Errors
///
/// Any [`HilError`]. The rig is torn down (children killed, run dir
/// removed unless `keep`) on both paths.
pub fn run_hil(scenario: &str, images: Option<&Path>, keep: bool) -> Result<HilOutcome, HilError> {
    let (s, image) = resolve_image(scenario, images)?;
    let rig = Rig::deploy(&image.dir, keep)?;
    let mut link = serial::PlantLink::open(&rig.host_pty, rig.binding.wheels())?;
    let run = run_plant(&mut link, &rig.binding, &s)?;
    let facts = rig.facts();
    finish(&s, image, run, &facts, &C5_HIL, &rig.run_dir, None)
}

/// What a C6 deploy needs to know.
#[derive(Debug, Clone)]
pub struct RemoteDeploy {
    /// The node id (16 lowercase hex digits). Never defaulted.
    pub node_id: String,
    /// The router, a `tls/host:port` locator.
    pub router: String,
    /// The mesh identity directory (`ca`, `cert`, `key`).
    pub creds: PathBuf,
    /// Who signs the bind, commit and start: mwctl's default signer, or a
    /// `--key` / `--pkcs11` override (`ctl::Signer`).
    pub signer: ctl::Signer,
    /// The reference scenario to run.
    pub scenario: String,
    /// A prebuilt `aluda build -o` root, or `None` to build.
    pub images: Option<PathBuf>,
    /// Where to write a copy of the evidence record, beyond the two
    /// standard places.
    pub evidence_out: Option<PathBuf>,
    /// A tag appended to the evidence file name, so that several deploys
    /// of the same scenario at the same rung do not overwrite each
    /// other's records.
    ///
    /// `None` for a single-node deploy, which keeps the published
    /// `evidence-c6-<tc>.json` path. A fleet deploy sets the node id
    /// (`crate::fleet::RemoteFleet`), because twelve members must leave
    /// twelve records.
    pub evidence_tag: Option<String>,
}

/// Deploys to a **remote** node through a mutual-TLS mesh router and runs
/// one scenario against it at **rung C6** (`mesh` module docs).
///
/// The order of the preflight is deliberate, because each step makes the
/// next one's failure meaningful:
///
/// 1. the node id is 16 hex digits — never defaulted;
/// 2. `mwctl` has the Zenoh feature — probed, not assumed, and without
///    dialling anything (AL-FLT-10);
/// 3. the credentials directory is complete and the chain has its issuing
///    CA — before any connection (AL-FLT-09);
/// 4. the certificate's CN is read, so a later denial can name it;
/// 5. the signer is resolved — with no flag, `mwctl signer` must name
///    one, or the deploy stops here before the node is asked anything;
/// 6. the node is reached and *identifies itself*; a failure here is
///    classified into router / operator / node (AL-FLT-06/07/08);
/// 7. the node is already claimed — otherwise the remedy is named and
///    nothing is attempted over the mesh (`docs/fleet-rung.md` §4).
///
/// Only then does the shared deploy sequence run.
///
/// # Errors
///
/// Any [`HilError`]; the mesh ones are distinguishable by construction.
pub fn deploy_remote(opts: &RemoteDeploy) -> Result<HilOutcome, HilError> {
    let tools = MiddlewareTools::resolve()?;
    mesh::check_node_id(&opts.node_id)?;
    tools.ensure_zenoh_built()?;
    let creds = mesh::Creds::validate(&opts.creds)?;
    let cert = mesh::read_operator_cert(&creds.cert)?;

    let link = mesh::mesh_link(&opts.router, &creds, &opts.node_id);
    // No local node log: a remote node's log is not ours to read.
    let ctl = Ctl::new(tools.mwctl.clone(), link.clone(), None);
    let signer = ctl::signer_facts(&ctl, &opts.signer)?;
    let node = mesh::reach(&ctl, &creds, &cert)?;
    if !node.trust.claimed {
        return Err(HilError::Unclaimed(opts.node_id.clone()));
    }

    let (s, image) = resolve_image(&opts.scenario, opts.images.as_deref())?;
    let binding = Binding::mesh();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1);
    let plan = DeployPlan {
        image_dir: &image.dir,
        binding: &binding,
        signer: &opts.signer,
        binding_version: now,
        upload_version: now,
        // Never over the mesh: see DeployPlan::claim.
        claim: false,
    };
    let mut no_local_health = || None;
    let info = run_deploy(&ctl, &plan, &mut no_local_health)?;
    if info.node_id != opts.node_id {
        return Err(HilError::NodeIdMismatch {
            asked: opts.node_id.clone(),
            answered: info.node_id,
        });
    }
    // What the node itself says it is bound to, beside the local digest.
    let confirmed = mesh::read_binding(&ctl).ok();

    let mut plant = mesh::MeshPlantLink::open(&opts.router, &creds, binding.wheels())?;
    let run = run_plant(&mut plant, &binding, &s)?;

    let facts = RunFacts {
        rung: link.rung(),
        transport: link.transport(),
        router_endpoint: Some(opts.router.clone()),
        node_id: info.node_id.clone(),
        abi_version: info.abi_version,
        payload_sha256_confirmed: confirmed.as_ref().map(|b| b.image_sha256.clone()),
        trust: Some(node.trust.clone()),
        binding_version: now,
        upload_version: now,
        binding: binding.clone(),
        operator: Some(cert),
        signer: Some(signer),
        tools,
    };
    // A scratch directory for this run's copy of the record; the mirror
    // under `target/aluda-hil` is the one that survives.
    // Under `target/`, not the shared temporary directory (see
    // `board::deploy_serial`).
    let run_dir = workspace_root()
        .join("target/aluda-hil")
        .join(format!("run-c6-{}", std::process::id()));
    std::fs::create_dir_all(&run_dir).map_err(|e| HilError::Io(run_dir.clone(), e))?;
    let outcome = finish(
        &s,
        image,
        run,
        &facts,
        &C6_MESH,
        &run_dir,
        opts.evidence_tag.as_deref(),
    )?;
    if let Some(extra) = &opts.evidence_out {
        let text = std::fs::read(&outcome.evidence_paths[1])
            .map_err(|e| HilError::Io(outcome.evidence_paths[1].clone(), e))?;
        if let Some(parent) = extra.parent() {
            std::fs::create_dir_all(parent).map_err(|e| HilError::Io(parent.to_path_buf(), e))?;
        }
        std::fs::write(extra, text).map_err(|e| HilError::Io(extra.clone(), e))?;
    }
    Ok(outcome)
}

/// Lowercase hex of a digest.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
