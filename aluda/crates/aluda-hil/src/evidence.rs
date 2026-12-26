//! The HIL-12 evidence record: one JSON report per run, written into the
//! run directory and mirrored at
//! `target/aluda-hil/evidence-<rung>-<tc>.json`.
//!
//! The record is rung-parameterised rather than rung-specific. [`RunFacts`]
//! is the set of facts a record needs about *how* a payload got onto a node
//! — the rung, the transport, the endpoint, the identities — and each rig
//! produces one. That indirection is what lets the C6 rig write a record
//! without [`crate::rig::Rig`]'s private fields becoming public: the Rig's
//! field order is its Drop order (node, then `socat`, then the Zenoh
//! session) and is load-bearing, so it stays private and hands out facts
//! instead.
//!
//! # What this record does and does not claim
//!
//! An evidence record is only worth the weakest claim in it. Two fields
//! are deliberately named for what they really are:
//!
//! * `operator.cn_asserted` — the CN of the certificate **this tool
//!   presented**, read from the file on this machine. The node cannot
//!   learn it (`crate::mesh::OperatorCert` says why), so it is a
//!   self-assertion, checked by the router and by nothing downstream of
//!   it. It is not `cn`, because `cn` would read as an authenticated
//!   identity.
//! * `node.payload_sha256_confirmed` — the digest the node reported for
//!   the image it is bound to, beside `image.payload_wasm_sha256`, which
//!   is the local file's. Equal is the expected case; the record keeps
//!   both so that an inequality is visible rather than collapsed.
//!
//! The attributable operator identity is `trust.pinned_key`: the payload
//! signing key the node itself pinned and verifies every deploy against.
//! Beside it, `signer` says how this deploy named its signer — an explicit
//! `--key` or `--pkcs11`, or mwctl's default signer (`MW_SIGNER` or its
//! config) — and the public key `mwctl` reported for it (`key pub`, or
//! `mwctl signer`). That is what the tool was told to sign with; whether
//! the node accepted it is `trust.pinned_key`'s to say.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::HilError;
use crate::binding::Binding;
use crate::mesh::OperatorCert;
use crate::plant::{HilStats, Summary};
use crate::rig::MiddlewareTools;
use crate::verdict::{Golden, Tolerances, Verdict};

/// The resolved payload image of a run.
#[derive(Debug, Clone)]
pub struct ImageFacts {
    /// Parameter-set name (`default` / `wmax4` / `kw1`).
    pub set: String,
    /// The image directory used.
    pub dir: PathBuf,
    /// SHA-256 of `payload.wasm` (hex), as hashed here, from the file the
    /// commit was signed over.
    pub sha256: String,
}

/// How a payload got onto a node, as the evidence record reports it.
#[derive(Debug, Clone)]
pub struct RunFacts {
    /// `"C5"` or `"C6"`.
    pub rung: &'static str,
    /// `"serial-pty"`, `"serial-tty"` (a real board on a cable) or
    /// `"zenoh-mtls"`.
    pub transport: &'static str,
    /// The mesh router, for the rungs that have one.
    pub router_endpoint: Option<String>,
    /// The node id **the node itself reported** in `sys/info`.
    pub node_id: String,
    /// The wasm ABI the node reported.
    pub abi_version: u32,
    /// The digest the node reported for the image it is bound to
    /// (`mwctl binding`), when it was read back.
    pub payload_sha256_confirmed: Option<String>,
    /// The node's root-of-trust state (`mwctl trust info`): whether it has
    /// pinned a payload signing key, and that key's fingerprint.
    pub trust: Option<crate::ctl::NodeTrust>,
    /// The binding version signed into `sys/payload/bind`.
    pub binding_version: u64,
    /// The signed upload version.
    pub upload_version: u64,
    /// The channel→key map that was bound.
    pub binding: Binding,
    /// The certificate this tool presented to the router, when there was
    /// one. Self-asserted; see the module docs.
    pub operator: Option<OperatorCert>,
    /// Who signed, and how that signer was named. `None` where the run
    /// does not record it (the C5 bench rig, which signs with its own
    /// throwaway key).
    pub signer: Option<crate::ctl::SignerFacts>,
    /// Tool paths and provenance.
    pub tools: MiddlewareTools,
}

fn summary_json(s: &Summary) -> Value {
    json!({
        "min_ms": s.min_ms,
        "mean_ms": s.mean_ms,
        "p95_ms": s.p95_ms,
        "max_ms": s.max_ms,
        "n": s.n,
    })
}

fn verdict_json(v: &Verdict) -> Value {
    let rows: Vec<Value> = v
        .rows
        .iter()
        .map(|r| {
            json!({
                "metric": r.name,
                "golden": r.golden,
                "measured": r.measured,
                "delta": r.delta,
                "tolerance": r.tolerance,
                "pass": r.pass,
            })
        })
        .collect();
    json!({ "overall": if v.pass { "pass" } else { "fail" }, "metrics": rows })
}

fn command_line(cmd: &str, args: &[&str]) -> Option<String> {
    Command::new(cmd)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// The JSON key the tolerance block takes for `rung`: `tolerances_c5` /
/// `tolerances_c6`.
///
/// Parameterised rather than hardcoded so a reader cannot mistake a C6
/// record's tolerances for the normative §7.5 row; the `rung` field says
/// the same thing in one place and the block name repeats it where the
/// numbers are.
#[must_use]
pub fn tolerance_key(rung: &str) -> String {
    format!("tolerances_{}", rung.to_ascii_lowercase())
}

/// The evidence file name for `rung` and `test_case`.
///
/// Per-rung, because the file is process-global: `target/aluda-hil` is
/// shared by every run in this checkout, so a C5 record and a C6 record of
/// the same test case must not be the same path.
#[must_use]
pub fn file_name(rung: &str, test_case: &str) -> String {
    format!("evidence-{}-{test_case}.json", rung.to_ascii_lowercase())
}

/// [`file_name`] with an optional tag, for runs that would otherwise
/// share a path.
///
/// A fleet deploy tags each member's record with its node id: the file is
/// process-global, so twelve members of one fleet would otherwise leave
/// one record — the last one — and a report pointing twelve rows at it.
/// `None` is exactly [`file_name`], so the single-node C6 path keeps the
/// published name.
#[must_use]
pub fn tagged_file_name(rung: &str, test_case: &str, tag: Option<&str>) -> String {
    match tag {
        None => file_name(rung, test_case),
        Some(tag) => format!(
            "evidence-{}-{test_case}-{tag}.json",
            rung.to_ascii_lowercase()
        ),
    }
}

/// The evidence file name for a run with `facts`, tagged as
/// [`tagged_file_name`] does.
///
/// [`tagged_file_name`] for the rig rungs and the mesh. A deploy to a real
/// board on a serial cable is judged at C5 but is not the bench rig, so its
/// record gets its own name (`evidence-c5-board-<tc>.json`) and can never
/// overwrite the rig's.
#[must_use]
pub fn record_name(facts: &RunFacts, test_case: &str, tag: Option<&str>) -> String {
    if facts.transport == crate::board::BOARD_TRANSPORT {
        format!(
            "evidence-{}-board-{test_case}.json",
            facts.rung.to_ascii_lowercase()
        )
    } else {
        tagged_file_name(facts.rung, test_case, tag)
    }
}

/// Builds the evidence JSON (HIL-12, plus the C6 fields).
#[must_use]
pub fn build(
    test_case: &str,
    facts: &RunFacts,
    image: &ImageFacts,
    golden: &Golden,
    tolerances: &Tolerances,
    verdict: &Verdict,
    stats: &HilStats,
) -> Value {
    let channels: serde_json::Map<String, Value> = facts
        .binding
        .pairs()
        .iter()
        .map(|(channel, key)| ((*channel).to_string(), Value::String((*key).to_string())))
        .collect();
    let operator = facts.operator.as_ref().map(|o| {
        json!({
            // Named `cn_asserted`, not `cn`: see the module docs.
            "cn_asserted": o.cn_asserted,
            "cert_sha256": o.cert_sha256,
            "chain_depth": o.chain_depth,
            "asserted_by": "this tool, from the certificate file it presented",
            "authenticated_by_node": false,
            "why": "a Zenoh query carries no authenticated principal and mwctl never \
                    parses the certificate, so the node cannot learn the operator CN; \
                    the attributable identity is trust.pinned_key",
        })
    });
    let signer = facts.signer.as_ref().map(|s| {
        json!({
            "source": s.source,
            "named": s.named,
            "public_key": s.public_key,
            "attributable_identity": "trust.pinned_key: the key the node pinned and verified \
                                      this deploy against; this block is what mwctl was told \
                                      to sign with",
        })
    });
    let trust = facts.trust.as_ref().map(|t| {
        json!({
            "claimed": t.claimed,
            "pinned_key": t.pinned_key,
        })
    });
    let mut record = json!({
        "record": "aluda HIL-12 evidence",
        "rung": facts.rung,
        "transport": facts.transport,
        "router_endpoint": facts.router_endpoint,
        "test_case": test_case,
        "timestamp": command_line("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"])
            .unwrap_or_else(|| "unknown".into()),
        "image": {
            "set": image.set,
            "dir": image.dir.display().to_string(),
            "payload_wasm_sha256": image.sha256,
        },
        "binding": {
            "version": facts.binding_version,
            "channels": channels,
        },
        "upload": { "signed_version": facts.upload_version },
        "abi_version": facts.abi_version,
        "node_id": facts.node_id,
        "node": {
            "node_id_reported": facts.node_id,
            "payload_sha256_confirmed": facts.payload_sha256_confirmed,
        },
        "operator": operator,
        "trust": trust,
        "signer": signer,
        "middleware": {
            "git_describe": facts.tools.describe(),
            "git_commit": facts.tools.commit(),
            "repo": facts.tools.repo.display().to_string(),
            "mw_posix_node": facts.tools.node.display().to_string(),
            "mwctl": facts.tools.mwctl.display().to_string(),
        },
        "golden": {
            "final_error_m": golden.final_error_m,
            "time_to_within_2cm_s": golden.time_to_within_2cm_s,
            "path_length_m": golden.path_length_m,
            "n_lim": golden.n_lim,
            "wheel_limit_time_s": golden.wheel_limit_time_s,
            "final_heading_rad": golden.final_heading_rad,
            "min_distance_m": golden.min_distance_m,
        },
        "hil04": {
            "latency": summary_json(&stats.latency),
            "tick_lateness": summary_json(&stats.lateness),
            "tick_period": summary_json(&stats.period),
            "stale_ticks": stats.stale_ticks,
            "wheels_received": stats.wheels_received,
            "malformed_wheels": stats.malformed_wheels,
        },
        "verdict": verdict_json(verdict),
        "rustc": command_line("rustc", &["-V"]).unwrap_or_else(|| "unknown".into()),
    });
    if let Some(map) = record.as_object_mut() {
        map.insert(
            tolerance_key(facts.rung),
            json!({
                "final_error_m": tolerances.final_error_m,
                "time_to_within_2cm_s": tolerances.time_to_within_2cm_s,
                "path_length_m": tolerances.path_length_m,
                "n_lim": tolerances.n_lim,
                "wheel_limit_time_s": tolerances.wheel_limit_time_s,
                "final_heading_rad": tolerances.final_heading_rad,
            }),
        );
    }
    record
}

/// Writes `value` pretty-printed to `path` (directories created).
///
/// # Errors
///
/// [`HilError::Io`] on any filesystem failure.
pub fn write(path: &Path, value: &Value) -> Result<(), HilError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| HilError::Io(parent.to_path_buf(), e))?;
    }
    let text = format!("{value:#}\n");
    std::fs::write(path, text).map_err(|e| HilError::Io(path.to_path_buf(), e))
}
