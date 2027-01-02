//! A **real board on a USB serial cable**: `aluda deploy --port <TTY>`.
//!
//! The C5 rig makes a node exist (a PTY pair, a scratch state directory, a
//! `mw-posix-node` process) and then deploys to it. Here the node already
//! exists — a board running `mw-posix-node` with its local serial link on
//! the cable — so nothing is started and nothing is torn down; what is left
//! is the five steps an operator would otherwise type by hand:
//!
//! ```text
//! [1/5] board     mwctl --port <tty> info          it answers, on this ABI
//! [2/5] trust     mwctl … trust info               unclaimed: key new (if a
//!                 mwctl key new / trust claim      --key file is missing), then claim
//! [3/5] payload   mwctl … bind, upload --start     signed with the pinned key
//! [4/5] scenario  the plant loop, over the port    wall clock, Ts = 10 ms
//! [5/5] verdict   judged against golden/robot.toml, evidence written
//! ```
//!
//! Each step reports one line through the caller's `progress` sink as it
//! completes, and each failure names the command that fixes it
//! ([`HilError::BoardSilent`], [`HilError::PinnedElsewhere`]).
//!
//! The signer is `mwctl`'s default unless `--key` or `--pkcs11` overrides
//! it ([`Signer`]). With the default, `mwctl signer` runs before step 1 —
//! once the port is known to exist — so a missing signer stops the deploy
//! before the board is asked anything ([`HilError::NoSigner`]). Only a
//! `--key` file is ever created: a token key or a default signer is the
//! operator's to provision.
//!
//! # What is shared with C5, and what is not
//!
//! The `mwctl` argv is the C5 argv ([`CtlLink::serial`]: `--port <tty>
//! --timeout 2000`), the channel→key map is the committed one
//! ([`Binding::local`]), the deploy verbs are [`crate::ctl::run_deploy`],
//! the plant loop is [`run_plant`], and the verdict is judged with the
//! normative §7.5 C5 profile ([`C5_HIL`]).
//!
//! Three things differ, all because the far end is hardware:
//!
//! * **the claim is conditional.** The rig's node is always fresh; a board
//!   keeps its trust record across runs. [`trust_step`] decides from what
//!   the board says — claim, go on, or stop with the remedy — and never
//!   overwrites an existing key file;
//! * **the port must be made raw**, and only once `mwctl` is done with it
//!   ([`crate::serial::PlantLink::open_tty`]);
//! * **the record says so.** The transport is [`BOARD_TRANSPORT`], not
//!   `serial-pty`, and the file is `evidence-c5-board-<tc>.json`, so a
//!   board run can never be mistaken for, or overwrite, a bench-rig record.
//!
//! # Not yet measured
//!
//! The C5 timing tolerances were set on a PTY, which has no baud rate. At
//! 115200 baud a pose frame and the wheels frame answering it each spend a
//! few milliseconds on the wire, against a 10 ms control interval. Whether
//! TC-1 holds the C5 timing rows over a real cable has **not been measured
//! on hardware**; this module applies the normative profile unchanged and
//! reports what it measures rather than inventing a wider one.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::binding::Binding;
use crate::ctl::{
    Ctl, DeployPlan, NodeInfo, NodeTrust, Signer, SignerFacts, parse_info, parse_trust, path_str,
    public_of, signer_facts,
};
use crate::evidence::{ImageFacts, RunFacts};
use crate::link::CtlLink;
use crate::plant::run_plant;
use crate::rig::MiddlewareTools;
use crate::verdict::C5_HIL;
use crate::{HilError, HilOutcome, finish, resolve_image, run_deploy, serial};

/// The transport name a board run's evidence record carries.
pub const BOARD_TRANSPORT: &str = "serial-tty";

/// The line rate of a board's local serial link: `mwctl`'s default
/// (`mwctl::cli::DEFAULT_BAUD`), which is what every `mwctl --port` step
/// of this deploy uses, so the plant loop must use it too.
pub const BOARD_BAUD: u32 = 115_200;

/// How many steps a board deploy reports.
pub const STEPS: u8 = 5;

/// What `aluda deploy --port` needs to know.
#[derive(Debug, Clone)]
pub struct SerialDeploy {
    /// The board's serial port (`/dev/ttyUSB1`, or a `/dev/serial/by-id`
    /// path). Never defaulted and never scanned for.
    pub port: PathBuf,
    /// Who signs: mwctl's default signer, or a `--key` / `--pkcs11`
    /// override. A `--key` file is created with `mwctl key new` when it
    /// does not exist **and** the board is unclaimed; never overwritten.
    pub signer: Signer,
    /// The reference scenario to run.
    pub scenario: String,
    /// A prebuilt `aluda build -o` root, or `None` to build.
    pub images: Option<PathBuf>,
    /// Where to write a copy of the evidence record, beyond the two
    /// standard places.
    pub evidence_out: Option<PathBuf>,
}

/// One progress line: `[n/5] text`.
#[must_use]
pub fn step_line(n: u8, text: &str) -> String {
    format!("[{n}/{STEPS}] {text}")
}

/// `chip:` out of `mwctl info` text, or `"unknown chip"`.
#[must_use]
pub fn chip_of(info: &str) -> &str {
    info.lines()
        .find_map(|l| l.strip_prefix("chip:"))
        .map_or("unknown chip", str::trim)
}

/// Whether `mwctl info` says the board is on another ABI than this
/// `mwctl`: the `ABI:` line then reads `vN (mwctl expects vM)`
/// (`mwctl::report::format_info`).
#[must_use]
pub fn abi_mismatch(info: &str) -> Option<&str> {
    info.lines()
        .find_map(|l| l.strip_prefix("ABI:"))
        .map(str::trim)
        .filter(|abi| abi.contains("expects"))
}

/// `last version:` out of `mwctl trust info` text: the highest signed
/// version the board has accepted. Absent for an unclaimed board.
#[must_use]
pub fn last_version(trust_info: &str) -> Option<u64> {
    trust_info
        .lines()
        .find_map(|l| l.strip_prefix("last version:"))
        .and_then(|v| v.trim().parse().ok())
}

/// What step 2 does about the board's root of trust.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustStep {
    /// The board is unclaimed: pin the key, creating the file first when
    /// `create_key`.
    Claim {
        /// The key file does not exist yet.
        create_key: bool,
    },
    /// The board has pinned exactly this key: nothing to do.
    AlreadyOurs,
    /// The board has pinned another key (or the key file is missing, so
    /// there is nothing to sign with). Stop: only presence re-keys a board.
    Elsewhere {
        /// What the board reported as pinned.
        pinned: String,
    },
}

/// Decides step 2 from what the board reported and the key file's public
/// key (`mwctl key pub`, lowercase hex; `None` when the file is missing).
///
/// A claimed board's `pinned key:` line is `<hex> (<kind>)`
/// (`mwctl::report::format_trust`), so "ours" is the pinned text starting
/// with our public key followed by a space or the end.
#[must_use]
pub fn trust_step(trust: &NodeTrust, our_public: Option<&str>) -> TrustStep {
    if !trust.claimed {
        return TrustStep::Claim {
            create_key: our_public.is_none(),
        };
    }
    let pinned = trust.pinned_key.clone().unwrap_or_default();
    let pinned_hex = pinned.split_whitespace().next().unwrap_or_default();
    match our_public.map(str::trim) {
        Some(ours) if !ours.is_empty() && pinned_hex.eq_ignore_ascii_case(ours) => {
            TrustStep::AlreadyOurs
        }
        _ => TrustStep::Elsewhere { pinned },
    }
}

/// The signed version for this deploy: the Unix time, or one more than the
/// board's last accepted version when the clock has not passed it (two
/// deploys in one second, or a board last deployed from a faster clock).
#[must_use]
pub fn next_version(now: u64, last: Option<u64>) -> u64 {
    match last {
        Some(last) if last >= now => last.saturating_add(1),
        _ => now,
    }
}

pub(crate) fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1)
}

/// The port is a device node that exists; nothing is run.
pub(crate) fn port_present(port: &Path) -> Result<(), HilError> {
    if port.exists() {
        Ok(())
    } else {
        Err(HilError::BoardSilent {
            port: port.to_path_buf(),
            detail: "no such device".to_owned(),
        })
    }
}

/// Step 1: the board answers `info`, on this ABI.
pub(crate) fn reach(ctl: &Ctl, port: &Path) -> Result<NodeInfo, HilError> {
    let silent = |detail: String| HilError::BoardSilent {
        port: port.to_path_buf(),
        detail,
    };
    port_present(port)?;
    // One board, already running: a poll budget would only delay the
    // remedy. A board still booting is the remedy's first line.
    let text = ctl.run(&["info"]).map_err(|e| silent(e.to_string()))?;
    if let Some(abi) = abi_mismatch(&text) {
        return Err(HilError::Deploy(format!(
            "the board on {} is on another ABI ({abi}): this checkout's payloads would not \
             load. Install the current firmware first — at the repository root: `just provision` \
             (a Linux board: write the current image to its card)",
            port.display()
        )));
    }
    parse_info(&text)
}

/// Step 2: the board ends up having pinned the signer's key. Returns the
/// trust state after the step, what was done (for the progress line), the
/// board's last accepted version and the signer's facts.
///
/// `resolved` is the default signer as `mwctl signer` already reported
/// it (before step 1); the explicit signers are read here, as before.
pub(crate) fn settle_trust(
    ctl: &Ctl,
    port: &Path,
    signer: &Signer,
    resolved: Option<SignerFacts>,
) -> Result<(NodeTrust, &'static str, Option<u64>, SignerFacts), HilError> {
    let read = || -> Result<(NodeTrust, Option<u64>), HilError> {
        let text = ctl.run(&["trust", "info"])?;
        let trust = parse_trust(&text)
            .ok_or_else(|| HilError::Deploy(format!("unparseable trust info:\n{text}")))?;
        Ok((trust, last_version(&text)))
    };
    let mut facts = match resolved {
        Some(facts) => facts,
        None => signer_facts(ctl, signer)?,
    };
    let (trust, last) = read()?;
    match trust_step(&trust, facts.public_key.as_deref()) {
        TrustStep::AlreadyOurs => Ok((trust, "already pinned to this key", last, facts)),
        TrustStep::Elsewhere { pinned } => Err(HilError::PinnedElsewhere {
            port: port.to_path_buf(),
            pinned,
            signer: facts.shown(),
        }),
        TrustStep::Claim { create_key } => {
            // Only a --key file is ever made (`create_key` is "no public
            // key was read"); a token key or the default signer is the
            // operator's to provision, so for those this only claims.
            let made = match signer {
                Signer::KeyFile(key) if create_key => {
                    if let Some(parent) = key.parent().filter(|p| !p.as_os_str().is_empty()) {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| HilError::Io(parent.to_path_buf(), e))?;
                    }
                    let out = ctl.run_global(&["key", "new", &path_str(key)])?;
                    facts.public_key = public_of(&out);
                    true
                }
                _ => false,
            };
            let flags = signer.flags();
            let mut claim = vec!["trust", "claim"];
            claim.extend(flags.iter().map(String::as_str));
            ctl.run(&claim)?;
            let (after, last) = read()?;
            if !after.claimed {
                return Err(HilError::Deploy(format!(
                    "the board on {} accepted `trust claim` and still reports unclaimed",
                    port.display()
                )));
            }
            let what = if made {
                "was unclaimed; made a new key and pinned it"
            } else {
                "was unclaimed; pinned this key"
            };
            Ok((after, what, last, facts))
        }
    }
}

/// What steps 1–3 leave behind: a board running the payload, and the
/// facts the rest of the run needs.
#[derive(Debug)]
pub struct Deployed {
    /// `mwctl info` once the payload was running.
    pub info: NodeInfo,
    /// The board's root of trust after step 2.
    pub trust: NodeTrust,
    /// The version signed into the binding and the upload.
    pub version: u64,
    /// The scenario to run.
    pub scenario: aluda_sim::Scenario,
    /// The image that was uploaded.
    pub image: ImageFacts,
    /// The channel→key map that was bound.
    pub binding: Binding,
    /// The image digest the board reported back (`mwctl binding`).
    pub confirmed_sha256: Option<String>,
    /// Who signed, and how the signer was named.
    pub signer: SignerFacts,
}

/// Steps 1–3, the ones that are `mwctl` and nothing else: reach the board,
/// settle its trust, bind + upload + start. Separate from
/// [`deploy_serial`] so the verb sequence can be pinned against a stand-in
/// `mwctl` without a port.
///
/// # Errors
///
/// Any [`HilError`]; [`HilError::BoardSilent`] and
/// [`HilError::PinnedElsewhere`] name their remedies.
pub fn deploy_steps(
    ctl: &Ctl,
    opts: &SerialDeploy,
    progress: &mut dyn FnMut(&str),
) -> Result<Deployed, HilError> {
    let port = opts.port.display();

    // With no signer flag, ask `mwctl signer` before the board: a deploy
    // with nothing to sign with stops here, having asked the board nothing.
    let resolved = match opts.signer {
        Signer::MwctlDefault => {
            port_present(&opts.port)?;
            Some(signer_facts(ctl, &opts.signer)?)
        }
        _ => None,
    };

    let info = reach(ctl, &opts.port)?;
    progress(&step_line(
        1,
        &format!(
            "board: {} node {} ABI v{} on {port}",
            chip_of(&info.raw),
            info.node_id,
            info.abi_version
        ),
    ));

    let (trust, what, last, signer) = settle_trust(ctl, &opts.port, &opts.signer, resolved)?;
    progress(&step_line(
        2,
        &format!("trust: {what} ({})", signer.shown()),
    ));

    let (scenario, image) = resolve_image(&opts.scenario, opts.images.as_deref())?;
    let binding = Binding::local();
    let version = next_version(unix_time(), last);
    let plan = DeployPlan {
        image_dir: &image.dir,
        binding: &binding,
        signer: &opts.signer,
        binding_version: version,
        upload_version: version,
        // Step 2 already settled it, conditionally.
        claim: false,
    };
    let mut no_local_health = || None;
    let running = run_deploy(ctl, &plan, &mut no_local_health)?;
    if running.node_id != info.node_id {
        return Err(HilError::NodeIdMismatch {
            asked: info.node_id,
            answered: running.node_id,
        });
    }
    // What the board itself says it is bound to, beside the local digest.
    let confirmed_sha256 = crate::mesh::read_binding(ctl).ok().map(|b| b.image_sha256);
    progress(&step_line(
        3,
        &format!(
            "payload: image set {} (sha256 {}) bound, uploaded and running, signed version {version}",
            image.set, image.sha256
        ),
    ));
    Ok(Deployed {
        info: running,
        trust,
        version,
        scenario,
        image,
        binding,
        confirmed_sha256,
        signer,
    })
}

/// Deploys to a board on a serial cable and runs one scenario against it
/// (module docs). `progress` receives one line per completed step.
///
/// # Errors
///
/// Any [`HilError`]; [`HilError::BoardSilent`] and
/// [`HilError::PinnedElsewhere`] name their remedies.
pub fn deploy_serial(
    opts: &SerialDeploy,
    progress: &mut dyn FnMut(&str),
) -> Result<HilOutcome, HilError> {
    let tools = MiddlewareTools::resolve()?;
    tools.ensure_built()?;
    let link = CtlLink::serial(&opts.port);
    // No local node log: the node is on the board.
    let ctl = Ctl::new(tools.mwctl.clone(), link.clone(), None);
    let port = opts.port.display();

    let d = deploy_steps(&ctl, opts, progress)?;

    // Only now: `mwctl` is done with the port, so the plant loop is its
    // one reader.
    let mut plant = serial::PlantLink::open_tty(&opts.port, BOARD_BAUD, d.binding.wheels())?;
    let run = run_plant(&mut plant, &d.binding, &d.scenario)?;
    drop(plant);
    progress(&step_line(
        4,
        &format!(
            "scenario: {} ran over {port} at {BOARD_BAUD} baud, {} wheels messages, {} stale ticks",
            d.scenario.name, run.stats.wheels_received, run.stats.stale_ticks
        ),
    ));

    let facts = RunFacts {
        rung: link.rung(),
        transport: BOARD_TRANSPORT,
        router_endpoint: None,
        node_id: d.info.node_id.clone(),
        abi_version: d.info.abi_version,
        payload_sha256_confirmed: d.confirmed_sha256,
        trust: Some(d.trust),
        binding_version: d.version,
        upload_version: d.version,
        binding: d.binding.clone(),
        operator: None,
        signer: Some(d.signer),
        tools,
    };
    // Under this workspace's own `target/`, not the shared temporary
    // directory: a name another user could predict there could be a link
    // of theirs, and the evidence record would be written through it.
    let run_dir = crate::workspace_root()
        .join("target/aluda-hil")
        .join(format!("run-board-{}", std::process::id()));
    std::fs::create_dir_all(&run_dir).map_err(|e| HilError::Io(run_dir.clone(), e))?;
    let outcome = finish(&d.scenario, d.image, run, &facts, &C5_HIL, &run_dir, None)?;
    if let Some(extra) = &opts.evidence_out {
        let text = std::fs::read(&outcome.evidence_paths[1])
            .map_err(|e| HilError::Io(outcome.evidence_paths[1].clone(), e))?;
        if let Some(parent) = extra.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| HilError::Io(parent.to_path_buf(), e))?;
        }
        std::fs::write(extra, text).map_err(|e| HilError::Io(extra.clone(), e))?;
    }
    progress(&step_line(
        5,
        &format!(
            "verdict: {} against golden/robot.toml (C5 tolerances); evidence {}",
            if outcome.verdict.pass { "PASS" } else { "FAIL" },
            outcome.evidence_paths[1].display()
        ),
    ));
    Ok(outcome)
}
