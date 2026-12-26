//! Source-level payload generation: emit a tiny `no_std` cargo crate that
//! reuses [`aluda_robot_core::controller_step`] and compiles to a
//! `wasm32-unknown-unknown` middleware payload (ABI 10, pinned in
//! `docs/middleware-pin.md`).
//!
//! This is the M2a plan of record for the robot (RL-009 fallback clause).
//! Instead of translating the IR to wire-core ops (blocked on upstream
//! `Op::Atan2`/`Op::Tanh`, middleware GAP-12 — PR in flight), the generated crate
//! links the *same* `aluda-robot-core` crate the simulator executes, so
//! rung C3 bit-identity between the payload and the reference holds by
//! construction: both sides run the same Rust, the same `libm` kernels, in
//! the same order.
//!
//! The generated crate is **detached** — it carries its own empty
//! `[workspace]` table so the enclosing aluda workspace never claims it —
//! and declares three ABI 8 channels, all required, all
//! `DataKind::Bytes` (the machine kinds would quantize `f64` and are
//! rejected by design):
//!
//! | channel  | direction | message                                   |
//! | -------- | --------- | ----------------------------------------- |
//! | `pose`   | in        | 24 bytes: `[x, y, theta]` as `f64` LE     |
//! | `goal`   | in        | 16 bytes: `[xg, yg]` as `f64` LE          |
//! | `wheels` | out       | 16 bytes: `[w_r, w_l]` as `f64` LE        |
//!
//! The payload is message-driven with **no** `set_tick`: the ABI schedules
//! the first tick at `now + period`, which would miss the `k = 0`
//! controller sample at `t = 0`; driving the controller from each `pose`
//! message keeps the SIL harness in lock-step with the reference loop.
//! A `pose` arriving before any `goal` commands `(0.0, 0.0)` (RL-011
//! zero-before-goal). Parameters are baked into the crate as a `const`
//! [`aluda_robot_core::CtrlParams`] whose every field is written as an
//! exact `f64::from_bits(..)` pattern, so no decimal-literal round trip
//! can perturb them.

use std::io;
use std::path::Path;

use aluda_payload_image::{PARAM_NAMES, TEMPLATE_PARAMS, TEMPLATE_SET_NAME, param_values};
use aluda_robot_core::CtrlParams;

/// Package name of every generated crate (identical across parameter sets
/// so one `Cargo.lock` template and one artifact name serve all three).
pub const CRATE_NAME: &str = "aluda-payload";

/// File name of the built artifact under
/// `target/wasm32-unknown-unknown/release/`.
pub const WASM_FILE: &str = "aluda_payload.wasm";

/// The channel names and the middleware keys the standard binding maps
/// them to (used by the build driver's `binding.bin`, by the in-page
/// Deploy pane and by `mwctl bind` on real hardware).
///
/// Defined once, in the crate that encodes the record.
pub use aluda_payload_image::CHANNEL_KEYS;

/// One named parameter set to bake into a payload image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamSet {
    /// Set name (doubles as the output subdirectory name).
    pub name: &'static str,
    /// The controller/geometry parameters baked into the image.
    pub params: CtrlParams,
}

/// The three reference parameter sets, matching
/// `aluda_sim::robot::reference_scenarios()`:
///
/// * `default` — shared by TC-1 and TC-2 (the goal is a runtime input,
///   RL-011, so one image serves both scenarios),
/// * `wmax4` — TC-3 (`controller.wmax = 4.0`),
/// * `kw1` — TC-4 (`controller.kw = 1.0`).
#[must_use]
pub fn parameter_sets() -> [ParamSet; 3] {
    [
        ParamSet {
            name: "default",
            params: CtrlParams::DEFAULT,
        },
        ParamSet {
            name: "wmax4",
            params: CtrlParams {
                wmax: 4.0,
                ..CtrlParams::DEFAULT
            },
        },
        ParamSet {
            name: "kw1",
            params: CtrlParams {
                kw: 1.0,
                ..CtrlParams::DEFAULT
            },
        },
    ]
}

/// The parameter set the *template* image is compiled with — the one
/// image a native build actually compiles, from which every deployable
/// image is produced by rewriting its parameter block
/// (`aluda_payload_image::patch`).
#[must_use]
pub fn template_set() -> ParamSet {
    ParamSet {
        name: TEMPLATE_SET_NAME,
        params: TEMPLATE_PARAMS,
    }
}

/// Where the generated crate's path dependencies live, and the `libm`
/// version to pin.
#[derive(Debug, Clone, Copy)]
pub struct GenerateCfg<'a> {
    /// The `../middleware` checkout (`mw-payload` lives at
    /// `payloads/sdk` under it).
    pub middleware_root: &'a Path,
    /// The aluda checkout (`aluda-robot-core` lives at
    /// `crates/aluda-robot-core` under it).
    pub aluda_root: &'a Path,
    /// The exact `libm` version to pin (`=x.y.z`), which the build driver
    /// asserts equals the aluda workspace lockfile's resolution so the
    /// payload and the reference share one set of kernels (rule K).
    pub libm_version: &'a str,
}

/// Writes the detached payload crate for `set` into `dir` (created if
/// absent): `Cargo.toml` and `src/lib.rs`.
///
/// # Errors
///
/// Any I/O error creating the directories or writing the two files.
pub fn generate(set: &ParamSet, dir: &Path, cfg: &GenerateCfg<'_>) -> io::Result<()> {
    std::fs::create_dir_all(dir.join("src"))?;
    std::fs::write(dir.join("Cargo.toml"), manifest_source(cfg))?;
    std::fs::write(dir.join("src").join("lib.rs"), lib_source(set))?;
    Ok(())
}

/// The generated `Cargo.toml`.
fn manifest_source(cfg: &GenerateCfg<'_>) -> String {
    let mw = cfg.middleware_root.join("payloads").join("sdk");
    let core = cfg.aluda_root.join("crates").join("aluda-robot-core");
    format!(
        r#"# Generated by aluda-lower payload_gen — do not edit.
[package]
name = "{CRATE_NAME}"
version = "0.1.0"
edition = "2024"
publish = false

# Detached from any enclosing cargo workspace.
[workspace]

[lib]
crate-type = ["cdylib"]

[dependencies]
mw-payload = {{ path = "{mw}" }}
aluda-robot-core = {{ path = "{core}" }}
# Pinned to the aluda workspace's resolution so the payload runs the same
# kernel bits as the reference simulator (determinism rule K); the build
# driver asserts the versions agree.
libm = "={libm}"

# Mirrors ../middleware/payloads/Cargo.toml (the proven-reproducible
# release recipe for 64 KiB payload images).
[profile.release]
opt-level = "z"
lto = true
panic = "abort"
strip = true
codegen-units = 1
"#,
        mw = mw.display(),
        core = core.display(),
        libm = cfg.libm_version,
    )
}

/// One parameter-block element as an exact bit pattern with a
/// human-readable decimal comment.
fn field(name: &str, v: f64) -> String {
    format!("    0x{bits:016X}, // {name} = {v:?}\n", bits = v.to_bits())
}

/// The generated `src/lib.rs`.
fn lib_source(set: &ParamSet) -> String {
    let mut params = String::new();
    for (name, v) in PARAM_NAMES.into_iter().zip(param_values(&set.params)) {
        params.push_str(&field(name, v));
    }
    format!(
        r#"//! Generated by aluda-lower payload_gen — do not edit.
//!
//! Go-to-goal controller payload, parameter set `{name}`. Message-driven
//! (no `set_tick`: the ABI's first tick lands at `now + period` and would
//! miss the `k = 0` sample): each 24-byte `pose` message `[x, y, theta]`
//! (f64 LE) evaluates `aluda_robot_core::controller_step` against the last
//! 16-byte `goal` message `[xg, yg]` and publishes 16 bytes `[w_r, w_l]`
//! on `wheels`. Before any goal arrives, a pose commands `(0.0, 0.0)`
//! (RL-011 zero-before-goal). Wrong-length messages are ignored (logged
//! once).
//!
//! The seven controller parameters live in one 56-byte block of the
//! image's own data, read once at `init` through `core::hint::black_box`
//! so the optimizer cannot fold them into the controller's arithmetic.
//! That is what makes a built image *patchable*: `aluda-payload-image`
//! produces the image for any parameter set by rewriting those 56 bytes,
//! which is how a browser builds a payload with no compiler. See
//! `docs/payload-image.md`.
#![no_std]
#![forbid(unsafe_code)]

use aluda_robot_core::{{controller_step, CtrlParams}};
use mw_payload::channel::{{Channel, Output}};
use mw_payload::{{Payload, Slot}};

mw_payload::channels! {{
    pose: in bytes,
    goal: in bytes,
    wheels: out bytes,
}}

/// Parameter set `{name}`: the seven fields as exact bit patterns, so no
/// decimal round trip can perturb the baked values, laid out as one
/// contiguous 56-byte block of image data.
///
/// `static`, not `const`, and read through `black_box` below, so the
/// block survives into the built image as data a patcher can rewrite.
static PARAM_BITS: [u64; 7] = [
{params}];

/// The baked parameters, read out of the image's own data block.
///
/// `black_box` is the optimization barrier that keeps the read a real
/// load: without it the optimizer folds all seven values into the
/// controller's arithmetic (measured: it also folds `-wmax`, and for
/// `kw = 1.0` it deletes the multiply outright), and a patched image
/// would silently keep running the parameters it was compiled with.
/// `aluda-payload-image`'s `patched_image_runs_the_patched_parameters`
/// and the SIL rung C3 gate are what prove the barrier holds.
fn baked_params() -> CtrlParams {{
    let bits = core::hint::black_box(&PARAM_BITS);
    CtrlParams {{
        r: f64::from_bits(bits[0]),
        track: f64::from_bits(bits[1]),
        kv: f64::from_bits(bits[2]),
        kw: f64::from_bits(bits[3]),
        vmax: f64::from_bits(bits[4]),
        wmax: f64::from_bits(bits[5]),
        rho_gate: f64::from_bits(bits[6]),
    }}
}}

/// Reads `N` little-endian `f64`s; `None` unless `data` is exactly
/// `8 * N` bytes.
fn read_f64s<const N: usize>(data: &[u8]) -> Option<[f64; N]> {{
    if data.len() != 8 * N {{
        return None;
    }}
    let mut out = [0.0f64; N];
    let mut rest = data;
    for v in &mut out {{
        let (chunk, tail) = rest.split_first_chunk::<8>()?;
        *v = f64::from_le_bytes(*chunk);
        rest = tail;
    }}
    Some(out)
}}

/// Payload state: the opened channels, the last goal, and whether the
/// one-shot wrong-length warning has fired.
struct Robot {{
    pose: Option<Channel>,
    goal: Option<Channel>,
    wheels: Option<Channel>,
    goal_xy: Option<[f64; 2]>,
    params: CtrlParams,
    warned: bool,
}}

impl Robot {{
    fn warn_once(&mut self) {{
        if !self.warned {{
            self.warned = true;
            mw_payload::log("aluda: wrong-length message ignored");
        }}
    }}
}}

impl Payload for Robot {{
    fn init() -> Self {{
        // All three channels are required, so a load with a complete
        // binding cannot leave any of them unbound.
        Robot {{
            pose: Channel::open("pose").ok(),
            goal: Channel::open("goal").ok(),
            wheels: Channel::open("wheels").ok(),
            goal_xy: None,
            // Read once, so the controller path costs no extra loads.
            params: baked_params(),
            warned: false,
        }}
    }}

    fn on_message(&mut self, slot: Slot, data: &[u8]) {{
        if self.goal.is_some_and(|c| c.is(slot)) {{
            match read_f64s::<2>(data) {{
                Some(g) => self.goal_xy = Some(g),
                None => self.warn_once(),
            }}
        }} else if self.pose.is_some_and(|c| c.is(slot)) {{
            let Some(pose) = read_f64s::<3>(data) else {{
                self.warn_once();
                return;
            }};
            // RL-011: zero wheel commands until the first goal arrives.
            let (w_r, w_l) = match self.goal_xy {{
                Some(goal) => {{
                    let out = controller_step(pose, goal, &self.params);
                    (out.w_r, out.w_l)
                }}
                None => (0.0, 0.0),
            }};
            let mut msg = [0u8; 16];
            msg[..8].copy_from_slice(&w_r.to_le_bytes());
            msg[8..].copy_from_slice(&w_l.to_le_bytes());
            if let Some(ch) = self.wheels.as_mut() {{
                let _ = ch.publish(&msg);
            }}
        }}
    }}
}}

mw_payload::payload!(Robot);
"#,
        name = set.name,
        params = params,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_sets_match_the_reference_scenarios() {
        let sets = parameter_sets();
        assert_eq!(sets[0].name, "default");
        assert_eq!(sets[0].params, CtrlParams::DEFAULT);
        assert_eq!(sets[1].name, "wmax4");
        assert_eq!(sets[1].params.wmax.to_bits(), 4.0f64.to_bits());
        assert_eq!(
            sets[1].params.kw.to_bits(),
            CtrlParams::DEFAULT.kw.to_bits()
        );
        assert_eq!(sets[2].name, "kw1");
        assert_eq!(sets[2].params.kw.to_bits(), 1.0f64.to_bits());
    }

    #[test]
    fn generated_source_bakes_exact_bits() {
        let sets = parameter_sets();
        let src = lib_source(&sets[0]);
        // 0.05 == 0x3FA999999999999A; 0.8 == 0x3FE999999999999A.
        assert!(src.contains("0x3FA999999999999A, // r = 0.05"));
        assert!(src.contains("0x3FE999999999999A, // kv = 0.8"));
        // The block is read through the optimization barrier, not folded.
        assert!(src.contains("static PARAM_BITS: [u64; 7]"));
        assert!(src.contains("core::hint::black_box(&PARAM_BITS)"));
        assert!(src.contains("#![no_std]"));
        assert!(src.contains("#![forbid(unsafe_code)]"));
        // Message-driven by design: no set_tick *call* (the docs may
        // mention the name while explaining why).
        assert!(!src.contains("set_tick("));
    }

    /// The generator must emit the parameter block in exactly
    /// `aluda_payload_image::PARAM_NAMES` order, because that order is
    /// what `patch` writes back. If the two ever disagree, a patched
    /// image runs its parameters permuted — this is the test that stops
    /// it.
    #[test]
    fn generated_block_order_matches_the_patcher() {
        let src = lib_source(&ParamSet {
            name: "t",
            params: CtrlParams::DEFAULT,
        });
        let emitted: Vec<&str> = src
            .lines()
            .filter_map(|l| l.trim().strip_prefix("0x"))
            .filter_map(|l| l.split("// ").nth(1))
            .filter_map(|l| l.split(" = ").next())
            .collect();
        assert_eq!(emitted, PARAM_NAMES.to_vec());
    }

    #[test]
    fn the_template_set_carries_the_patchers_sentinels() {
        let t = template_set();
        assert_eq!(t.name, TEMPLATE_SET_NAME);
        assert_eq!(t.params, TEMPLATE_PARAMS);
        // The template is not one of the deployable sets.
        for set in parameter_sets() {
            assert_ne!(set.params, TEMPLATE_PARAMS);
            assert_ne!(set.name, TEMPLATE_SET_NAME);
        }
    }
}
