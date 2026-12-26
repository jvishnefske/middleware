//! Processor-in-the-loop (PIL) harness, **rung C4**: the real
//! `payload.wasm` in the loop against the simulated `aluda-sim` plant,
//! lock-step, at bit-identity — on the interpreter a small target's
//! firmware actually links, under the limits that target's firmware
//! actually enforces.
//!
//! # What rung C4 is
//!
//! The ladder's rungs differ in realism:
//!
//! | rung | what closes the loop | what is real |
//! | --- | --- | --- |
//! | C1 | `aluda-sim` reference kernel, in process | nothing but the arithmetic |
//! | C3 | the real image under `wasm-host`/wasmi | the image |
//! | **C4** | the real image under `wasm-host`/`wasm-micro`, at a target's limits | the image **and the target's runtime and budgets** |
//! | C5 | a signed payload on a local `mw-posix-node` over a PTY | the node, the link, the clock |
//! | C6 | the same, on a remote node through an mTLS mesh | and the mesh |
//!
//! C4 sits between SIL and HIL because it makes one thing real that SIL
//! leaves generic and HIL can only offer for the one board you own: **the
//! processor's own code path**. The plant stays simulated — that is the
//! "in-the-loop" half — and the generic model
//! (`aluda_sim::robot::reference_scenarios` plus `golden/robot.toml`)
//! stays the plant/controller contract, unchanged from C1. What a
//! **physical model** adds ([`aluda_rung::physical`]) is the target:
//! which interpreter, how much heap, how large an image, how much linear
//! memory.
//!
//! Two things make that more than a label:
//!
//! 1. **The interpreter is not the same program.** `wasmi` validates and
//!    translates each module; `wasm-micro` interprets the image in place
//!    with no validator, and it is what a chip without CAS atomics must
//!    use — an RP2040 or an ESP32-C3 has no wasmi build at all
//!    (`middleware/wasm-host/Cargo.toml`). So the backlog item "additional
//!    middleware node targets beyond `mw-posix-node` up the same
//!    determinism ladder" rested on a premise nobody had run: that the
//!    payload computes *the same bits* under the other interpreter. C4 is
//!    that measurement.
//! 2. **The limits are the target's.** [`run_scenario_pil_for`] loads the
//!    image under `Limits::bytes(model.max_memory_bytes)` — the cap that
//!    target's firmware enforces — so an image that would not fit fails
//!    here with the runtime's own `LoadError`, not with arithmetic this
//!    repository invented.
//!
//! # What rung C4 is not
//!
//! * **Not an MCU.** It runs the interpreter a Cortex-M node would run,
//!   on a host, in process. It says the arithmetic travels and the budgets
//!   fit. It says nothing about interrupt latency, flash wait states or a
//!   real plant. Carrying C5's wall-clock verdict onto such a target is
//!   still the backlog item it was.
//! * **Not a claim about `wasm-micro` in general.** The rung exercises the
//!   instructions this payload emits. `wasm-micro` has no validator by
//!   design, so "C4 passes" is a statement about this image — which is the
//!   only statement a rung ever makes.
//! * **Not a timing verdict.** No physical model declares an
//!   `ns_per_fuel_unit`, because nobody has run this payload on those
//!   boards, so the `worst_call_us` row comes back as an unknown naming
//!   what would give it. A clock rate is not a substitute.
//!
//! # The method, identical to C3
//!
//! Everything except the interpreter and the limits is
//! [`aluda_rung`]: the goal delivered once before the first pose, one
//! `robot/wheels` publish per pose, per-tick `w_r`/`w_l` bit-identity
//! against `aluda_robot_core::controller_step` from k = 0, and the RL-019
//! per-call fuel budget. The `wasm-host` session is one source file
//! compiled by both rung crates
//! (`crates/aluda-sil/src/session.rs`), so a C3/C4 comparison is a
//! comparison of interpreters and not of harnesses.
//!
//! Fuel is a **per-interpreter** count: `wasm-micro` meters the module's
//! own instructions and wasmi meters its translated bytecode, so the same
//! work costs different amounts. A reported figure therefore always names
//! its rung, and C4 measures its own rather than inheriting C3's.

use std::path::{Path, PathBuf};

use aluda_rung::physical::{PhysicalModel, TargetFacts, TargetVerdict};
use aluda_rung::{RungError, RungRun};
use aluda_sim::Scenario;

pub mod cli;

// One source file, two crates: the `wasm-host` session, written once
// where rung C3 keeps it (see the module's own docs for why).
#[path = "../../aluda-sil/src/session.rs"]
pub mod session;

pub use session::{PlantDevice, Session as PilSession};

/// The rung this crate closes the loop at.
pub const RUNG: &str = "C4";

/// The interpreter rung C4 is defined over: the one a firmware without
/// CAS atomics must link, so that C4's bit-identity claim is about the
/// runtime an RP2040 or ESP32-C3 would actually run.
pub const BACKEND: &str = "micro";

/// The controller period the reference scenarios run at, milliseconds.
/// `aluda_sim::robot::CONTROL_PERIOD_STEPS` plant steps of exactly 1 ms.
pub const TS_MS: u32 = aluda_sim::robot::CONTROL_PERIOD_STEPS as u32;

/// Everything one PIL run produced: the rung run, and the physical
/// model's verdict on it.
#[derive(Debug)]
pub struct PilRun {
    /// The lock-step run: metrics, traces and fuel, exactly as rung C3
    /// reports them.
    pub run: RungRun,
    /// The physical model the image was loaded under.
    pub target: PhysicalModel,
    /// What the run measured, for the verdict's rows.
    pub facts: TargetFacts,
    /// The physical model's verdict: per-characteristic rows, with
    /// unknowns listed rather than assumed.
    pub verdict: TargetVerdict,
}

impl PilRun {
    /// Whether this run both held bit-identity (it returned `Ok`) and fits
    /// the target it was judged against.
    #[must_use]
    pub fn pass(&self) -> bool {
        self.verdict.pass
    }
}

/// Runs one scenario at rung C4 under the host's default limits, with no
/// physical model.
///
/// This is the plain interpreter comparison: same bytes, same engine,
/// same goldens as C3, on `wasm-micro`. Use
/// [`run_scenario_pil_for`] to also hold the run against a target.
///
/// # Errors
///
/// Any [`RungError`]; notably [`RungError::Divergence`] naming the first
/// sample whose `w_r`/`w_l` bits differ from the host reference's.
pub fn run_scenario_pil(s: &Scenario, image_dir: &Path) -> Result<RungRun, RungError> {
    let mut session = PilSession::open(image_dir)?;
    aluda_rung::run_scenario_on(s, &mut session, RUNG)
}

/// Runs one scenario at rung C4 **parameterised by a physical model**:
/// the image is loaded under that target's linear-memory cap, and the run
/// is then held against the target's other characteristics.
///
/// The verdict's `interpreter` row is what keeps the result honest: a
/// model whose target links wasmi fails it here, because this build is
/// `micro` and a measurement taken on another interpreter is not a
/// measurement of that target.
///
/// # Errors
///
/// Any [`RungError`]. An image that does not fit the target's cap fails
/// as [`RungError::Load`] with the runtime's own wording, before a single
/// sample runs.
pub fn run_scenario_pil_for(
    s: &Scenario,
    image_dir: &Path,
    target: &PhysicalModel,
) -> Result<PilRun, RungError> {
    let mut session = PilSession::open_for(image_dir, target.max_memory_bytes)?;
    let run = aluda_rung::run_scenario_on(s, &mut session, RUNG)?;
    let facts = session.target_facts();
    let verdict =
        aluda_rung::physical::judge_target(target, &facts, TS_MS, aluda_rung::FUEL_BUDGET);
    Ok(PilRun {
        run,
        target: target.clone(),
        facts,
        verdict,
    })
}

/// The payload image root for a PIL run.
///
/// `ALUDA_SIL_WASM=<dir>` (the published name both rungs read) when set;
/// otherwise `target/aluda-payloads` in this checkout, which is where
/// `aluda build` and the rung C3 tests put the reference images.
///
/// **This crate never builds images**, and that is deliberate rather than
/// a limitation: building one means driving `cargo`, and the crate that
/// drives it (`aluda-codegen-wasm`) reaches `wasm-host` in its tests. A
/// build that resolved it here would risk the one thing this workspace
/// exists to prevent. The images are the same bytes either way — the
/// image is built once and run by every rung, which is the property
/// `aluda_rung::image_dir_for` keeps.
///
/// # Errors
///
/// [`RungError::MissingImage`] when no image root can be found, naming
/// how to produce one.
pub fn images_root() -> Result<PathBuf, RungError> {
    if let Some(dir) = std::env::var_os("ALUDA_SIL_WASM")
        && !dir.is_empty()
    {
        return Ok(PathBuf::from(dir));
    }
    let default = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/aluda-payloads");
    if default.join("default/payload.wasm").is_file() {
        return Ok(default);
    }
    Err(RungError::MissingImage(default))
}
