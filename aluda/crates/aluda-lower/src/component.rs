//! A component written in equations as a payload image.
//!
//! # Channels
//!
//! A component talks in messages, one channel per component it reads and
//! one for its own outputs. A message holds *all* outputs of the component
//! that sends it, in port order, as little-endian `f64` (a condition is 1
//! or 0). So one message of a sensor is one consistent reading, and every
//! reader of a component takes the same message. An input that nothing is
//! connected to is a channel of its own with one number.
//!
//! The keys are `app/<model>/<component>`, and
//! `app/<model>/<component>/<input>` for an input that nothing is connected
//! to. They are under `app/` because that is what a node's gateway passes
//! between its own link and the mesh, so components on different nodes find
//! each other.
//!
//! # Time
//!
//! The payload runs at the component's `sample_ms` from its first tick on,
//! once every input channel has delivered a message. It holds what it got
//! last. Nothing here detects an input that has stopped arriving.

use core::fmt;

use aluda_ir::system::{System, Unit, Wire};
use aluda_math::lower::{starts, step};
use aluda_payload_image::{ImageError, binding_bytes, image_sha256};
use wire_core::real::{Op, Program};
use wire_core::wasm::{Node, NodeError, Port, compile_node};

/// The channel a payload publishes on.
pub const OUTPUT: &str = "out";

/// One number of a message: output `port` of the sending component, or the
/// component's own unconnected input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    /// The name in the image.
    pub name: String,
    /// The key it is bound to.
    pub key: String,
    /// What each number of a message is, as `component.port`.
    pub numbers: Vec<String>,
}

/// A component ready to deploy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub component: String,
    /// The WebAssembly module.
    pub wasm: Vec<u8>,
    pub sha256: [u8; 32],
    /// The record that binds the channels to their keys.
    pub binding: Vec<u8>,
    pub period_ms: u32,
    pub inputs: Vec<Channel>,
    pub output: Option<Channel>,
}

impl Image {
    /// `(channel, key)` of every channel, inputs first.
    #[must_use]
    pub fn keys(&self) -> Vec<(&str, &str)> {
        self.inputs
            .iter()
            .chain(&self.output)
            .map(|c| (c.name.as_str(), c.key.as_str()))
            .collect()
    }

    /// What is in the image, as JSON beside it: its digest, its period, and
    /// what every number of every message is.
    #[must_use]
    pub fn manifest(&self) -> String {
        let channel = |c: &Channel| serde_json::json!({ "channel": c.name, "key": c.key, "numbers": c.numbers });
        let manifest = serde_json::json!({
            "component": self.component,
            "payload_wasm_sha256": self.sha256_hex(),
            "period_ms": self.period_ms,
            "inputs": self.inputs.iter().map(channel).collect::<Vec<_>>(),
            "output": self.output.as_ref().map(channel),
        });
        format!("{manifest:#}\n")
    }

    /// The image's digest as people compare it.
    #[must_use]
    pub fn sha256_hex(&self) -> String {
        self.sha256.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// Why a component cannot be deployed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LowerError {
    /// No component of that name.
    Unknown(String),
    /// It has no sample time, so it is part of the world and not of a node.
    NotSampled(String),
    /// Values for another number of parameters.
    Parameters { wants: usize, got: usize },
    /// Outside what a payload can be.
    Node(NodeError),
    /// A name that cannot be part of a key, or a record too long.
    Binding(ImageError),
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(name) => write!(f, "the model has no component `{name}`"),
            Self::NotSampled(name) => write!(
                f,
                "`{name}` has no `sample_ms`, so it is not something a node runs"
            ),
            Self::Parameters { wants, got } => {
                write!(f, "{got} parameter values for {wants} parameters")
            }
            Self::Node(e) => e.fmt(f),
            Self::Binding(e) => e.fmt(f),
        }
    }
}

impl core::error::Error for LowerError {}

impl From<NodeError> for LowerError {
    fn from(e: NodeError) -> Self {
        Self::Node(e)
    }
}

impl From<ImageError> for LowerError {
    fn from(e: ImageError) -> Self {
        Self::Binding(e)
    }
}

/// Where an input finds its number.
struct Inbox {
    channel: Channel,
    /// The sending component, when there is one.
    from: Option<usize>,
}

/// Compiles component `name` with the given parameter values (the model's
/// own are [`Unit::param_values`]).
///
/// # Errors
///
/// A [`LowerError`] that says what stands in the way.
pub fn lower(system: &System, name: &str, params: &[f64]) -> Result<Image, LowerError> {
    let unit = system
        .unit(name)
        .ok_or_else(|| LowerError::Unknown(name.to_owned()))?;
    let (Some(block), Some(period_ms)) = (&unit.block, unit.every_ms) else {
        return Err(LowerError::NotSampled(name.to_owned()));
    };
    if params.len() != block.params.len() {
        return Err(LowerError::Parameters {
            wants: block.params.len(),
            got: params.len(),
        });
    }
    let boxes = inboxes(system, unit);
    let words = words(system, unit, &boxes);
    let received = boxes.iter().map(|b| b.channel.numbers.len()).sum::<usize>();
    let program = rewired(
        step(block, params),
        &words,
        received,
        &starts(block, params),
    );
    let outputs: Vec<String> = unit
        .outputs
        .iter()
        .map(|p| format!("{name}.{}", p.name))
        .collect();
    let output = (!outputs.is_empty()).then(|| Channel {
        name: OUTPUT.to_owned(),
        key: key(system, name),
        numbers: outputs,
    });
    let port = |c: &Channel| Port {
        name: c.name.clone(),
        len: c.numbers.len() as u32,
    };
    let wasm = compile_node(&Node {
        name: name.to_owned(),
        period_ms,
        inputs: boxes.iter().map(|b| port(&b.channel)).collect(),
        output: output.as_ref().map(port),
        program,
    })?;
    let mut image = Image {
        component: name.to_owned(),
        sha256: image_sha256(&wasm),
        wasm,
        binding: Vec::new(),
        period_ms,
        inputs: boxes.into_iter().map(|b| b.channel).collect(),
        output,
    };
    image.binding = binding_bytes(image.sha256, &image.keys())?;
    Ok(image)
}

/// The key of what `name` sends.
fn key(system: &System, name: &str) -> String {
    format!("app/{}/{name}", system.name)
}

/// The channels a component reads, in the order its inputs name them.
fn inboxes(system: &System, unit: &Unit) -> Vec<Inbox> {
    let mut out: Vec<Inbox> = Vec::new();
    for (input, wire) in unit.inputs.iter().zip(&unit.wires) {
        let (wanted, key, numbers, from) = match *wire {
            Wire::From { unit: u, .. } => {
                if out.iter().any(|b| b.from == Some(u)) {
                    continue;
                }
                let sender = &system.units[u];
                let port = |p: &aluda_model::Port| format!("{}.{}", sender.name, p.name);
                (
                    sender.name.clone(),
                    key(system, &sender.name),
                    sender.outputs.iter().map(port).collect(),
                    Some(u),
                )
            }
            Wire::Free => (
                input.name.clone(),
                key(system, &format!("{}/{}", unit.name, input.name)),
                vec![format!("{}.{}", unit.name, input.name)],
                None,
            ),
        };
        let taken = wanted == OUTPUT || out.iter().any(|b| b.channel.name == wanted);
        let name = if taken {
            format!("in{}", out.len())
        } else {
            wanted
        };
        out.push(Inbox {
            channel: Channel { name, key, numbers },
            from,
        });
    }
    out
}

/// The word each input is in, when the messages lie one after the other.
fn words(system: &System, unit: &Unit, boxes: &[Inbox]) -> Vec<u32> {
    let place = |number: &str| {
        boxes
            .iter()
            .flat_map(|b| &b.channel.numbers)
            .position(|n| n == number)
            .unwrap_or(0) as u32
    };
    unit.inputs
        .iter()
        .zip(&unit.wires)
        .map(|(input, wire)| match *wire {
            Wire::From { unit: u, port } => {
                let sender = &system.units[u];
                place(&format!("{}.{}", sender.name, sender.outputs[port].name))
            }
            Wire::Free => place(&format!("{}.{}", unit.name, input.name)),
        })
        .collect()
}

/// The step with its inputs read from the messages: word `k` of the block
/// moves to `words[k]`, and the states follow the `received` numbers.
fn rewired(mut p: Program, words: &[u32], received: usize, starts: &[f64]) -> Program {
    let inputs = words.len() as u32;
    let to = |k: u32| match words.get(k as usize) {
        Some(&word) => word,
        None => k - inputs + received as u32,
    };
    for op in &mut p.ops {
        if let Op::State(k) = op {
            *k = to(*k);
        }
    }
    for (k, _) in &mut p.stores {
        *k = to(*k);
    }
    p.init = vec![0.0; received];
    p.init.extend(starts);
    p
}
