//! Software-in-the-loop (SIL) harness, **rung C3**: the real
//! `payload.wasm` in the loop against the `aluda-sim` plant, lock-step,
//! at bit-identity — on the `wasmi` interpreter, the one
//! `mw-posix-node` links.
//!
//! Since M10 this crate is the C3 *binding* of a shared rung: the
//! lock-step engine, the per-tick bit comparison, the RL-019 fuel rule
//! and the image resolution are [`aluda_rung`], which names no
//! interpreter, and the `wasm-host` session is [`session`], which is one
//! source file compiled by this crate and by `aluda-pil` (rung C4). What
//! is left here is the C3 label and the backend assertion.
//!
//! [`run_scenario_sil`] runs the exact scenario engine of
//! [`aluda_sim::robot::run_scenario`] — the two share one loop,
//! [`aluda_sim::robot::run_scenario_with`] — but every controller sample
//! is served by a built payload image loaded through `wasm-host`:
//!
//! 1. the goal is delivered ONCE on `robot/goal` before the first pose
//!    (the goal is a scenario input, RL-011);
//! 2. at each controller sample `t_k = k * Ts` the plant pose goes in on
//!    `robot/pose` and the payload must answer with EXACTLY one
//!    `robot/wheels` publish (zero or more than one is an error);
//! 3. the same sample is also evaluated host-side with
//!    [`aluda_robot_core::controller_step`], and the `w_r`/`w_l` bit
//!    patterns are compared payload-vs-host **per tick from tick 0** —
//!    the rung C3 check, which localizes any divergence to the first
//!    differing sample.
//!
//! See the [`aluda_rung`] crate docs for the method and the fuel rule;
//! they are stated once, where the code is.
//!
//! [`component`] is the same rung for any component written in equations.
//!
//! # Image resolution
//!
//! Scenarios map to the parameter sets baked into the three reference
//! images ([`param_set_for`]): TC-1/TC-2 → `default`, TC-3 → `wmax4`,
//! TC-4 → `kw1`. [`ensure_images`] honours `ALUDA_SIL_WASM=<dir>` (a
//! prebuilt `aluda build -o` output root); when unset it builds all sets
//! via [`aluda_codegen_wasm::build_all`].

use std::path::Path;

use aluda_sim::Scenario;

pub mod component;
pub mod session;

pub use session::{PlantDevice, Session as SilSession};

/// The rung this crate closes the loop at.
pub const RUNG: &str = "C3";

/// The interpreter rung C3 is defined over: the one `mw-posix-node`
/// links, so that C3's bit-identity claim is about the runtime C5 and C6
/// then run the same image on.
pub const BACKEND: &str = "wasmi";

// The shared, interpreter-free half (`aluda-rung`), re-exported under the
// names this crate has always published so that `aluda-hil`, `aluda-cli`
// and the C3 tests are unchanged by the M10 split.
pub use aluda_rung::{
    FUEL_BUDGET, FUEL_WARN, Fuel as FuelStats, RungError as SilError, RungRun as SilRun,
    ensure_images, image_dir_for, param_set_for,
};

/// Runs one scenario at rung C3 with the payload image at `image_dir` in
/// the loop (see the crate docs and [`aluda_rung::run_scenario_on`]).
///
/// # Errors
///
/// Any [`SilError`]; notably [`SilError::Divergence`] naming the first
/// differing sample, and [`SilError::FuelExceeded`] when a single call
/// used more than [`FUEL_BUDGET`].
pub fn run_scenario_sil(s: &Scenario, image_dir: &Path) -> Result<SilRun, SilError> {
    let mut session = SilSession::open(image_dir)?;
    aluda_rung::run_scenario_on(s, &mut session, RUNG)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// AL-SIL-07. The rung's name is only worth the interpreter under it:
    /// C3 exists to say the payload's arithmetic equals the reference's
    /// *on the runtime a `mw-posix-node` links*, and that is wasmi. A
    /// build that resolved `wasm-host` onto another backend would still
    /// pass every other C3 test while measuring something else, so the
    /// backend is asserted unconditionally rather than assumed.
    #[test]
    fn sil_runs_on_the_wasmi_interpreter() {
        assert_eq!(
            SilSession::backend(),
            BACKEND,
            "rung C3 is defined over the interpreter mw-posix-node links"
        );
    }
}
