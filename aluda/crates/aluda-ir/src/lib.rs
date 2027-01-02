//! Flattened, name-resolved intermediate representation of an aluda model.
//!
//! [`lower`] resolves component/port names to ids, builds the signal-name
//! preservation table (an explicit `signal` name wins, otherwise the signal
//! is auto-named from its SOURCE port), carries per-signal log flags, and
//! computes a stable topological order of blocks (ties broken by declaration
//! order). `"plant"`-kind blocks are treated as stateful and break cycles;
//! so does a component whose equations read an input only into a state. Any
//! remaining cycle is an `algebraic-loop` error.
//!
//! [`system`] is the other half: what the components compute, for a model
//! whose components carry equations. [`check`] runs both and is what the
//! CLI and the app call.

pub mod system;

use aluda_model::{Diag, Model, Severity};

/// Identifier of a signal; index into [`Ir::signals`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SignalId(pub u32);

/// Identifier of a block; index into [`Ir::blocks`] (topological position).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId(pub u32);

/// Dotted parameter path: `"component.param"` or `"model.param"`.
pub type ParamPath = String;

/// A resolved signal with its preserved source name and fan-out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalInfo {
    pub id: SignalId,
    /// Preserved source name: explicit `signal` name, else the source port name.
    pub name: String,
    /// Driving block and output port.
    pub source: (BlockId, String),
    /// Consuming blocks and input ports.
    pub sinks: Vec<(BlockId, String)>,
    /// Whether this signal is recorded (from the source port's log flag).
    pub log: bool,
    /// Optional unit of measure, propagated from the SOURCE port's declared
    /// `unit` (PDR 1a/3a) so downstream consumers can label plots and group
    /// axes by unit. `None` when the source port declares no unit.
    pub unit: Option<String>,
}

/// A resolved block in stable topological order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockInfo {
    pub id: BlockId,
    pub name: String,
    pub kind: String,
}

/// The flattened IR of a model.
#[derive(Debug, Clone, PartialEq)]
pub struct Ir {
    pub signals: Vec<SignalInfo>,
    /// Blocks in stable topological order; `blocks[i].id == BlockId(i)`.
    pub blocks: Vec<BlockInfo>,
    /// Flattened parameters: `model.<p>` first, then `<component>.<p>` in
    /// declaration order.
    pub params: Vec<(ParamPath, f64)>,
}

fn err(code: &str, msg: String) -> Diag {
    Diag {
        code: code.to_owned(),
        severity: Severity::Error,
        span: None,
        msg,
    }
}

struct ResolvedConn {
    src: usize,
    src_port: String,
    dst: usize,
    dst_port: String,
    name: String,
    log: bool,
    unit: Option<String>,
}

/// Resolve one connection to declaration indices, or the dangling-connection
/// diagnostic describing why it cannot be resolved.
fn resolve_connection(
    comps: &[aluda_model::Component],
    conn: &aluda_model::Connection,
) -> Result<ResolvedConn, Diag> {
    let decl_index = |name: &str| comps.iter().position(|c| c.name == name);
    let Some((sc, sp)) = conn.from.split_once('.') else {
        return Err(err(
            "dangling-connection",
            format!(
                "endpoint `{}` is not of the form `component.port`",
                conn.from
            ),
        ));
    };
    let Some((dc, dp)) = conn.to.split_once('.') else {
        return Err(err(
            "dangling-connection",
            format!("endpoint `{}` is not of the form `component.port`", conn.to),
        ));
    };
    let (Some(src), Some(dst)) = (decl_index(sc), decl_index(dc)) else {
        return Err(err(
            "dangling-connection",
            format!(
                "connection `{}` -> `{}` references an unknown component",
                conn.from, conn.to
            ),
        ));
    };
    let Some(src_port) = comps[src].outputs.iter().find(|p| p.name == sp) else {
        return Err(err(
            "dangling-connection",
            format!("`{}` is not an output port of `{sc}`", conn.from),
        ));
    };
    if !comps[dst].inputs.iter().any(|p| p.name == dp) {
        return Err(err(
            "dangling-connection",
            format!("`{}` is not an input port of `{dc}`", conn.to),
        ));
    }
    // Signal-name preservation: explicit name wins, else the source port.
    let name = conn.signal.clone().unwrap_or_else(|| src_port.name.clone());
    Ok(ResolvedConn {
        src,
        src_port: sp.to_owned(),
        dst,
        dst_port: dp.to_owned(),
        name,
        log: src_port.log,
        unit: src_port.unit.clone(),
    })
}

fn topo_order(
    comps: &[aluda_model::Component],
    rconns: &[ResolvedConn],
    waits: &dyn Fn(usize, &str) -> bool,
    diags: &mut Vec<Diag>,
) -> Vec<usize> {
    let n = comps.len();
    // Topological order over declaration indices. An edge src -> dst means
    // "src must run before dst". Edges into an input that a block does not
    // wait for are dropped: its outputs come from state within a step,
    // which is what lets a plant <-> controller cycle lower cleanly.
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg: Vec<usize> = vec![0; n];
    for rc in rconns {
        if rc.src == rc.dst || !waits(rc.dst, &rc.dst_port) {
            continue;
        }
        if !adj[rc.src].contains(&rc.dst) {
            adj[rc.src].push(rc.dst);
            indeg[rc.dst] += 1;
        }
    }
    // Kahn's algorithm, always taking the smallest ready declaration index:
    // deterministic, with ties broken by declaration order.
    let mut order: Vec<usize> = Vec::with_capacity(n);
    let mut placed = vec![false; n];
    while let Some(i) = (0..n).find(|&i| !placed[i] && indeg[i] == 0) {
        placed[i] = true;
        order.push(i);
        for &b in &adj[i] {
            indeg[b] = indeg[b].saturating_sub(1);
        }
    }
    if order.len() < n {
        let stuck: Vec<&str> = (0..n)
            .filter(|&i| !placed[i])
            .map(|i| comps[i].name.as_str())
            .collect();
        diags.push(err(
            "algebraic-loop",
            format!(
                "algebraic loop among non-stateful components: {}",
                stuck.join(", ")
            ),
        ));
    }
    order
}

fn build_signals(
    rconns: &[ResolvedConn],
    decl_to_block: &[BlockId],
    diags: &mut Vec<Diag>,
) -> Vec<SignalInfo> {
    // Signals: one per (source endpoint, name), in connection declaration
    // order; extra connections from the same source fan out as sinks.
    let mut signals: Vec<SignalInfo> = Vec::new();
    for rc in rconns {
        let source = (decl_to_block[rc.src], rc.src_port.clone());
        let sink = (decl_to_block[rc.dst], rc.dst_port.clone());
        if let Some(sig) = signals.iter_mut().find(|s| s.name == rc.name) {
            if sig.source == source {
                sig.sinks.push(sink);
            } else {
                diags.push(err(
                    "signal-collision",
                    format!("signal `{}` has multiple distinct sources", rc.name),
                ));
            }
        } else {
            signals.push(SignalInfo {
                id: SignalId(signals.len() as u32),
                name: rc.name.clone(),
                source,
                sinks: vec![sink],
                log: rc.log,
                unit: rc.unit.clone(),
            });
        }
    }
    signals
}

/// Everything known about a model after both lowerings.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Checked {
    /// The structure, when it is sound.
    pub ir: Option<Ir>,
    /// What the components compute: present when the model has equations
    /// and they are sound.
    pub system: Option<system::System>,
    /// Problems of both, errors and warnings.
    pub diags: Vec<Diag>,
}

/// Lowers the structure and the equations of a model, collecting every
/// problem of either.
#[must_use]
pub fn check(model: &Model) -> Checked {
    let (system, mut diags) = system::build(model);
    let ir = match lower(model) {
        Ok(ir) => Some(ir),
        Err(more) => {
            // A loop through equations is reported by both; the system's
            // message names the ports.
            let known = |d: &Diag| diags.iter().any(|e| e.code == d.code);
            let more: Vec<Diag> = more.into_iter().filter(|d| !known(d)).collect();
            diags.extend(more);
            None
        }
    };
    Checked { ir, system, diags }
}

/// Lower a parsed model into the flattened IR.
pub fn lower(model: &Model) -> Result<Ir, Vec<Diag>> {
    let mut diags: Vec<Diag> = Vec::new();
    let comps = &model.components;
    let n = comps.len();

    // Component name -> declaration index (duplicates are errors).
    for (i, c) in comps.iter().enumerate() {
        if comps.iter().take(i).any(|p| p.name == c.name) {
            diags.push(err(
                "duplicate-component",
                format!("duplicate component name `{}`", c.name),
            ));
        }
    }

    // Resolve connections to declaration indices + resolved signal names.
    let mut rconns: Vec<ResolvedConn> = Vec::new();
    for conn in &model.connections {
        match resolve_connection(comps, conn) {
            Ok(rc) => rconns.push(rc),
            Err(d) => diags.push(d),
        }
    }

    let reads = system::Feedthrough::of(model);
    let waits = |dst: usize, port: &str| match reads.waits(dst, port) {
        Some(waits) => waits,
        None => comps[dst].kind != "plant",
    };
    let order = topo_order(comps, &rconns, &waits, &mut diags);

    if !diags.is_empty() {
        return Err(diags);
    }

    // Blocks in topological order; BlockId is the topological position.
    let mut decl_to_block: Vec<BlockId> = vec![BlockId(0); n];
    let mut blocks: Vec<BlockInfo> = Vec::with_capacity(n);
    for (pos, &decl) in order.iter().enumerate() {
        let id = BlockId(pos as u32);
        decl_to_block[decl] = id;
        blocks.push(BlockInfo {
            id,
            name: comps[decl].name.clone(),
            kind: comps[decl].kind.clone(),
        });
    }

    let signals = build_signals(&rconns, &decl_to_block, &mut diags);

    // Flattened parameters: model-scoped first, then per component.
    let mut params: Vec<(ParamPath, f64)> = Vec::new();
    for p in &model.params {
        params.push((format!("model.{}", p.name), p.value));
    }
    for c in comps {
        for p in &c.params {
            params.push((format!("{}.{}", c.name, p.name), p.value));
        }
    }

    if diags.is_empty() {
        Ok(Ir {
            signals,
            blocks,
            params,
        })
    } else {
        Err(diags)
    }
}
