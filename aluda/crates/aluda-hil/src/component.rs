//! Deploying a component written in equations: its image, signed, to one
//! node.
//!
//! ```text
//! [1/3] node      it answers, on this ABI
//! [2/3] trust     over a cable: claim it if it is unclaimed
//!                 over the mesh: it has to be claimed already
//! [3/3] payload   bind, upload, start; the node reports the same digest
//! ```
//!
//! The steps are those of the reference robot's deploys
//! ([`crate::board::deploy_steps`], [`crate::deploy_remote`]), on the same
//! `mwctl` and with the same signer rules. What is not here is a scenario
//! run against the node: the component is compared with its simulation
//! before this, in the device runtime (`aluda_sil::component`), and a
//! closed loop over a link in real time has been measured for the
//! reference robot only.

use std::path::PathBuf;

use crate::board::{chip_of, next_version, reach, settle_trust, unix_time};
use crate::ctl::{Ctl, ImagePlan, NodeInfo, NodeTrust, Signer, signer_facts, start_image};
use crate::link::CtlLink;
use crate::rig::MiddlewareTools;
use crate::{HilError, mesh};

/// How many steps a component deploy reports.
pub const STEPS: u8 = 3;

/// The node to deploy to.
#[derive(Debug, Clone)]
pub enum Target {
    /// A board on a serial cable.
    Port(PathBuf),
    /// A node behind the mesh router.
    Mesh {
        node_id: String,
        /// A `tls/host:port` locator.
        router: String,
        /// The mesh identity directory.
        creds: PathBuf,
    },
}

/// What to deploy, where, and who signs.
#[derive(Debug, Clone)]
pub struct ComponentDeploy {
    pub target: Target,
    pub signer: Signer,
    /// The image file.
    pub wasm: PathBuf,
    /// Its digest, lowercase hex.
    pub sha256: String,
    /// `(channel, key)` of every channel.
    pub keys: Vec<(String, String)>,
}

/// A node running the component.
#[derive(Debug, Clone)]
pub struct ComponentDeployed {
    pub info: NodeInfo,
    pub trust: NodeTrust,
    /// The version signed into the binding and the upload.
    pub version: u64,
}

fn step(n: u8, text: &str) -> String {
    format!("[{n}/{STEPS}] {text}")
}

/// Deploys a component (module docs), one `progress` line per step.
///
/// # Errors
///
/// Any [`HilError`] of the two reference deploys.
pub fn deploy_component(
    opts: &ComponentDeploy,
    progress: &mut dyn FnMut(&str),
) -> Result<ComponentDeployed, HilError> {
    let tools = MiddlewareTools::resolve()?;
    match &opts.target {
        Target::Port(port) => {
            tools.ensure_built()?;
            let ctl = Ctl::new(tools.mwctl, CtlLink::serial(port), None);
            deploy_over_cable(&ctl, port, opts, progress)
        }
        Target::Mesh {
            node_id,
            router,
            creds,
        } => {
            mesh::check_node_id(node_id)?;
            tools.ensure_zenoh_built()?;
            let creds = mesh::Creds::validate(creds)?;
            let cert = mesh::read_operator_cert(&creds.cert)?;
            let ctl = Ctl::new(tools.mwctl, mesh::mesh_link(router, &creds, node_id), None);
            signer_facts(&ctl, &opts.signer)?;
            let node = mesh::reach(&ctl, &creds, &cert)?;
            progress(&step(
                1,
                &format!("node: {} through {router}", node.info.node_id),
            ));
            if !node.trust.claimed {
                return Err(HilError::Unclaimed(node_id.clone()));
            }
            progress(&step(2, "trust: the node is claimed"));
            finish(&ctl, opts, &node.info, node.trust, None, progress)
        }
    }
}

/// The cable form, on a given `mwctl`.
///
/// # Errors
///
/// Any [`HilError`], as [`deploy_component`].
pub fn deploy_over_cable(
    ctl: &Ctl,
    port: &std::path::Path,
    opts: &ComponentDeploy,
    progress: &mut dyn FnMut(&str),
) -> Result<ComponentDeployed, HilError> {
    // With nothing to sign with, stop before the board is asked anything.
    let resolved = match opts.signer {
        Signer::MwctlDefault => Some(signer_facts(ctl, &opts.signer)?),
        _ => None,
    };
    let info = reach(ctl, port)?;
    progress(&step(
        1,
        &format!(
            "node: {} ({}) ABI v{} on {}",
            info.node_id,
            chip_of(&info.raw),
            info.abi_version,
            port.display()
        ),
    ));
    let (trust, what, last, signer) = settle_trust(ctl, port, &opts.signer, resolved)?;
    progress(&step(2, &format!("trust: {what} ({})", signer.shown())));
    finish(ctl, opts, &info, trust, last, progress)
}

/// Step 3, and the check that the node runs what was sent.
fn finish(
    ctl: &Ctl,
    opts: &ComponentDeploy,
    before: &NodeInfo,
    trust: NodeTrust,
    last: Option<u64>,
    progress: &mut dyn FnMut(&str),
) -> Result<ComponentDeployed, HilError> {
    let version = next_version(unix_time(), last);
    let specs: Vec<String> = opts
        .keys
        .iter()
        .map(|(channel, key)| format!("{channel}=key:{key}"))
        .collect();
    let plan = ImagePlan {
        wasm: &opts.wasm,
        specs: &specs,
        signer: &opts.signer,
        binding_version: version,
        upload_version: version,
    };
    let info = start_image(ctl, &plan, &mut || None)?;
    if info.node_id != before.node_id {
        return Err(HilError::NodeIdMismatch {
            asked: before.node_id.clone(),
            answered: info.node_id,
        });
    }
    let bound = mesh::read_binding(ctl)?.image_sha256;
    if !bound.eq_ignore_ascii_case(&opts.sha256) {
        return Err(HilError::Deploy(format!(
            "the node is bound to image {bound}, not to the {} that was sent",
            opts.sha256
        )));
    }
    progress(&step(
        3,
        &format!(
            "payload: sha256 {} bound, uploaded and running, signed version {version}",
            opts.sha256
        ),
    ));
    Ok(ComponentDeployed {
        info,
        trust,
        version,
    })
}
