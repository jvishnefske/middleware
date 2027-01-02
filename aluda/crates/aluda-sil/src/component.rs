//! Rung C3 for a component written in equations: its payload image, in the
//! device runtime, beside the simulation of the whole model.
//!
//! The model is simulated as always. At every sample of the component the
//! payload is given the same messages and its clock moved on one period,
//! and what it publishes is compared with what the simulation computed,
//! bit for bit. The simulation itself never uses the payload's answer, so
//! a difference is found at its first sample and not as what it leads to.

use core::fmt;

use aluda_ir::system::{Case, System, Wire};
use aluda_lower::{Image, LowerError, lower};
use aluda_rung::FUEL_BUDGET;
use aluda_sim::system::{Sample, SystemRun, case_params, run_watched};
use middleware::Key;
use middleware::loader::binding::Binding;
use wasm_host::{Compiled, Limits, Payload};

use crate::PlantDevice;

/// A scenario in which the payload answered like the simulation at every
/// sample.
#[derive(Debug, Clone)]
pub struct ComponentRun {
    pub run: SystemRun,
    pub image: Image,
    /// Samples compared.
    pub samples: usize,
    /// The most fuel one call used.
    pub max_fuel: u64,
}

/// Why the payload did not pass.
#[derive(Debug, Clone, PartialEq)]
pub enum ComponentError {
    /// It could not be built.
    Lower(LowerError),
    /// The runtime refused the image, or stopped it.
    Runtime(String),
    /// It published something other than one message of its outputs.
    Message { sample: usize, got: usize },
    /// A number differs from the simulation's.
    Differs {
        sample: usize,
        output: String,
        payload: f64,
        simulated: f64,
    },
    /// One call used more than the runtime gives a payload here.
    Fuel { most: u64 },
}

impl fmt::Display for ComponentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lower(e) => e.fmt(f),
            Self::Runtime(why) => f.write_str(why),
            Self::Message { sample, got } => write!(
                f,
                "sample {sample}: the payload did not answer with one message of its \
                 outputs ({got} messages)"
            ),
            Self::Differs {
                sample,
                output,
                payload,
                simulated,
            } => write!(
                f,
                "sample {sample}: `{output}` is {payload:?} from the payload and {simulated:?} \
                 simulated"
            ),
            Self::Fuel { most } => write!(
                f,
                "one call used {most} fuel, more than the {FUEL_BUDGET} allowed"
            ),
        }
    }
}

impl core::error::Error for ComponentError {}

impl From<LowerError> for ComponentError {
    fn from(e: LowerError) -> Self {
        Self::Lower(e)
    }
}

fn runtime(e: impl fmt::Display) -> ComponentError {
    ComponentError::Runtime(e.to_string())
}

/// Simulates a scenario with the payload of component `name` beside it.
///
/// # Errors
///
/// The first thing that went wrong, see [`ComponentError`].
pub fn run_component(
    system: &System,
    case: &Case,
    name: &str,
) -> Result<ComponentRun, ComponentError> {
    let unit = system
        .units
        .iter()
        .position(|u| u.name == name)
        .ok_or_else(|| LowerError::Unknown(name.to_owned()))?;
    let image = lower(system, name, &case_params(system, case, unit))?;
    let binding = Binding::decode(&image.binding).map_err(|e| runtime(format!("{e:?}")))?;
    let compiled = Compiled::new(&image.wasm, Limits::default()).map_err(runtime)?;
    let mut payload = Payload::instantiate_bound(compiled, PlantDevice::default(), Some(&binding))
        .map_err(runtime)?;
    let mut samples = 0;
    let mut failed: Option<ComponentError> = None;
    let run = run_watched(system, case, &mut |s| {
        if s.unit == unit && failed.is_none() {
            samples += 1;
            failed = compare(system, &image, &mut payload, s).err();
        }
    });
    if let Some(e) = failed {
        return Err(e);
    }
    let max_fuel = payload.fuel_stats().max_call;
    if max_fuel > FUEL_BUDGET {
        return Err(ComponentError::Fuel { most: max_fuel });
    }
    Ok(ComponentRun {
        run,
        image,
        samples,
        max_fuel,
    })
}

fn compare(
    system: &System,
    image: &Image,
    payload: &mut Payload<PlantDevice>,
    s: &Sample<'_>,
) -> Result<(), ComponentError> {
    for channel in &image.inputs {
        let message: Vec<u8> = channel
            .numbers
            .iter()
            .flat_map(|n| number(system, s, n).to_le_bytes())
            .collect();
        let key = Key::new(&channel.key).map_err(|_| runtime("not a key"))?;
        if !payload.deliver(key, &message).map_err(runtime)? {
            return Err(runtime(format!("`{}` was not delivered", channel.key)));
        }
    }
    let now = (s.index as u32 + 1).wrapping_mul(image.period_ms);
    payload.device().now_ms = now;
    payload.device().published.clear();
    payload.tick(now).map_err(runtime)?;
    let Some(output) = &image.output else {
        return Ok(());
    };
    let published = &payload.device().published;
    let wanted = 8 * output.numbers.len();
    let [(key, bytes)] = published.as_slice() else {
        return Err(ComponentError::Message {
            sample: s.index,
            got: published.len(),
        });
    };
    if *key != output.key || bytes.len() != wanted {
        return Err(ComponentError::Message {
            sample: s.index,
            got: 1,
        });
    }
    for ((chunk, simulated), name) in bytes
        .chunks_exact(8)
        .zip(&s.outputs[s.unit])
        .zip(&output.numbers)
    {
        let mut word = [0u8; 8];
        word.copy_from_slice(chunk);
        if word != simulated.to_le_bytes() {
            return Err(ComponentError::Differs {
                sample: s.index,
                output: name.clone(),
                payload: f64::from_le_bytes(word),
                simulated: *simulated,
            });
        }
    }
    Ok(())
}

/// The value of `component.port` at a sample: an output of any component,
/// or an unconnected input of this one.
fn number(system: &System, s: &Sample<'_>, name: &str) -> f64 {
    let Some((component, port)) = name.split_once('.') else {
        return 0.0;
    };
    let own = &system.units[s.unit];
    let free = own.inputs.iter().zip(&own.wires).zip(s.inputs);
    let input = free
        .filter(|((p, w), _)| own.name == component && p.name == port && **w == Wire::Free)
        .map(|(_, v)| *v)
        .next();
    input.unwrap_or_else(|| {
        let unit = system.units.iter().position(|u| u.name == component);
        unit.and_then(|u| {
            let at = system.units[u]
                .outputs
                .iter()
                .position(|p| p.name == port)?;
            s.outputs[u].get(at).copied()
        })
        .unwrap_or(0.0)
    })
}
