//! The interpreter-independent half of an in-process rung.
//!
//! Rungs C3 (SIL, `aluda-sil`) and C4 (PIL, `aluda-pil`) ask the same
//! question of the same `payload.wasm` bytes and differ in exactly one
//! thing: which WebAssembly interpreter executes the image — `wasmi`,
//! which `mw-posix-node` links, or `wasm-micro`, which a firmware build
//! must use on a chip without CAS atomics. Everything else is here, once:
//!
//! * [`ControllerImage`] — the seam. A loaded image that can be handed a
//!   goal and then one pose per controller sample, and that can report
//!   its fuel. Each rung crate implements it over its own `wasm-host`
//!   build; neither this crate nor this file names an interpreter.
//! * [`run_scenario_on`] — the lock-step engine and the bit-identity
//!   check, shared with the pure simulator through
//!   [`aluda_sim::robot::run_scenario_with`].
//! * [`FUEL_BUDGET`] / [`FUEL_WARN`] — the RL-019 per-call rule.
//! * [`param_set_for`], [`image_dir_for`], [`ensure_images`] — image
//!   resolution, so both rungs run the bytes `aluda build` produces and
//!   there is no second build to drift.
//!
//! This crate deliberately has **no** `wasm-host` dependency. `wasm-host`
//! chooses its interpreter with `#[cfg]` and wasmi wins when both
//! features are on, so a crate that names it fixes the backend for
//! everything cargo resolves beside it. Keeping the shared half
//! interpreter-free is what lets C4 be a different interpreter rather
//! than a second run of C3 — see `docs/fleet-rung.md` §12.4.
//!
//! # The lock-step method (identical at C3 and C4)
//!
//! 1. the goal is delivered ONCE on `robot/goal` before the first pose
//!    (the goal is a scenario input, RL-011);
//! 2. at each controller sample `t_k = k * Ts` the plant pose goes in on
//!    `robot/pose` and the payload must answer with EXACTLY one
//!    `robot/wheels` publish (zero or more than one is an error);
//! 3. the same sample is also evaluated host-side with
//!    [`aluda_robot_core::controller_step`], and the `w_r`/`w_l` bit
//!    patterns are compared payload-vs-host **per tick from tick 0** —
//!    the equality check, which localizes any divergence to the first
//!    differing sample.
//!
//! The recorder and metrics use the host reference
//! [`aluda_robot_core::CtrlOutput`] for `v`, `omega` and the `saturated`
//! flag (`n_lim`): the payload publishes only `w_r`/`w_l`, and the
//! per-tick bit-identity assertion is what makes that substitution sound
//! — if the payload ever disagreed, the run would have failed before the
//! substituted values could matter. The wheel commands that drive the
//! plant are the payload's own bytes.
//!
//! # Fuel (RL-019)
//!
//! Every call into the payload is metered and a run reports [`Fuel`]: a
//! run whose most expensive single call exceeds [`FUEL_BUDGET`] fails;
//! one above [`FUEL_WARN`] warns on stderr. **Fuel is a per-interpreter
//! count** — `wasm-micro` meters the module's own instructions and wasmi
//! meters its translated bytecode, so the same work costs different
//! amounts — which is why a reported figure always names its rung, and
//! why C4 measures its own instead of inheriting C3's
//! (`docs/fleet-rung.md` §12.3).

pub mod physical;

use std::fmt;
use std::path::{Path, PathBuf};

use aluda_codegen_wasm::BuildError;
use aluda_lower::payload_gen::{ParamSet, parameter_sets};
use aluda_robot_core::CtrlParams;
use aluda_sim::robot::{
    CONTROL_PERIOD_STEPS, DEFAULT_GOAL, GoToGoalController, default_params, run_scenario_with,
};
use aluda_sim::{DiscreteBlock, Params, Recorder, RunReport, Scenario};

/// Per-call fuel budget (RL-019): a run whose most expensive single call
/// exceeds this fails. Equals the host's per-call metering budget
/// (`middleware::wasm_abi::FUEL_PER_CALL`).
pub const FUEL_BUDGET: u64 = 1_000_000;

/// Warning threshold: half of [`FUEL_BUDGET`]. A run above this (but
/// within budget) warns on stderr.
pub const FUEL_WARN: u64 = 500_000;

/// Controller period in milliseconds (`Ts`): [`CONTROL_PERIOD_STEPS`]
/// plant steps of exactly 1 ms each.
const TS_MS: u32 = CONTROL_PERIOD_STEPS as u32;

/// Fuel accounting over every call made into a payload, as the runtime
/// reports it (`wasm_host::FuelStats`, mirrored here so the shared half
/// names no interpreter).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fuel {
    /// Number of export calls made.
    pub calls: u64,
    /// The most fuel any single call used — the figure [`FUEL_BUDGET`]
    /// bounds.
    pub max_call: u64,
    /// Fuel used by all calls together.
    pub total: u64,
}

/// Why an in-process rung run failed.
#[derive(Debug)]
pub enum RungError {
    /// An I/O error, with the path involved.
    Io(PathBuf, std::io::Error),
    /// The image's `binding.bin` did not decode.
    Binding(String),
    /// The runtime refused to compile or instantiate the image. The text
    /// is the backend's own `LoadError`, whose wording differs between
    /// interpreters.
    Load(String),
    /// The payload trapped during a delivery (the backend's own `Trap`).
    Trap(String),
    /// A delivery was not routed to the payload (missing subscription:
    /// the image/binding does not serve the named key).
    NotDelivered {
        /// The middleware key that found no subscriber.
        key: &'static str,
    },
    /// The goal delivery alone drove the wheels (it must not).
    GoalDrove {
        /// How many publishes the goal delivery produced.
        published: usize,
    },
    /// A pose did not produce exactly one publish.
    WheelsPublish {
        /// Controller-sample time of the pose (ms).
        t_ms: u32,
        /// How many publishes the pose produced.
        got: usize,
    },
    /// The pose's single publish was not a 16-byte `robot/wheels` message.
    WheelsMessage {
        /// Controller-sample time of the pose (ms).
        t_ms: u32,
        /// The key actually published on.
        key: String,
        /// The published message length in bytes.
        len: usize,
    },
    /// Bit-identity violation: a wheel command's bit pattern differed
    /// from the host reference at one controller sample.
    Divergence {
        /// Controller sample index `k` (the first differing sample).
        k: u32,
        /// Its sample time `t_k` in milliseconds.
        t_ms: u32,
        /// Which wheel diverged (`"w_r"` or `"w_l"`).
        wheel: &'static str,
        /// The payload's `f64` bit pattern.
        payload_bits: u64,
        /// The host reference's `f64` bit pattern.
        host_bits: u64,
    },
    /// A single call into the payload used more than [`FUEL_BUDGET`].
    FuelExceeded {
        /// The most fuel any single call used.
        max_call: u64,
    },
    /// No reference image bakes the scenario's resolved parameters.
    NoParamSet {
        /// The scenario name.
        scenario: String,
    },
    /// The resolved image directory has no `payload.wasm`.
    MissingImage(PathBuf),
    /// Building the images with `aluda-codegen-wasm` failed.
    Build(BuildError),
}

impl fmt::Display for RungError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RungError::Io(path, e) => write!(f, "{}: {e}", path.display()),
            RungError::Binding(msg) => write!(f, "binding.bin: {msg}"),
            RungError::Load(e) => write!(f, "payload load: {e}"),
            RungError::Trap(e) => write!(f, "payload trap: {e}"),
            RungError::NotDelivered { key } => {
                write!(f, "delivery on {key} found no subscriber in the payload")
            }
            RungError::GoalDrove { published } => write!(
                f,
                "goal delivery alone produced {published} publish(es); it must produce none"
            ),
            RungError::WheelsPublish { t_ms, got } => write!(
                f,
                "pose at t={t_ms} ms produced {got} publishes; exactly one robot/wheels required"
            ),
            RungError::WheelsMessage { t_ms, key, len } => write!(
                f,
                "pose at t={t_ms} ms published {len} bytes on {key}; \
                 expected 16 bytes on robot/wheels"
            ),
            RungError::Divergence {
                k,
                t_ms,
                wheel,
                payload_bits,
                host_bits,
            } => write!(
                f,
                "bit-identity divergence at sample k={k} (t={t_ms} ms): {wheel} payload bits \
                 0x{payload_bits:016x} != host bits 0x{host_bits:016x}"
            ),
            RungError::FuelExceeded { max_call } => write!(
                f,
                "fuel budget exceeded: max_call {max_call} > {FUEL_BUDGET} (RL-019)"
            ),
            RungError::NoParamSet { scenario } => write!(
                f,
                "scenario {scenario}: no reference image bakes its resolved parameters"
            ),
            RungError::MissingImage(dir) => write!(
                f,
                "{}: no payload.wasm (build images or point ALUDA_SIL_WASM at a build)",
                dir.display()
            ),
            RungError::Build(e) => write!(f, "image build: {e}"),
        }
    }
}

impl std::error::Error for RungError {}

/// A loaded payload image an in-process rung can drive message by
/// message. One implementation per interpreter
/// (`aluda_sil::SilSession`, `aluda_pil::PilSession`); both are the same
/// source file compiled against a different `wasm-host` build.
pub trait ControllerImage {
    /// Delivers the goal on `robot/goal` (once, before the first pose).
    /// The goal alone must not drive the wheels.
    ///
    /// # Errors
    ///
    /// [`RungError::Trap`], [`RungError::NotDelivered`], or
    /// [`RungError::GoalDrove`] if the goal produced any publish.
    fn deliver_goal(&mut self, goal: [f64; 2]) -> Result<(), RungError>;

    /// Delivers one pose on `robot/pose` at clock `t_ms` and returns the
    /// commanded `[w_r, w_l]` from the EXACTLY one `robot/wheels`
    /// publish the payload must answer with.
    ///
    /// # Errors
    ///
    /// [`RungError::Trap`], [`RungError::NotDelivered`],
    /// [`RungError::WheelsPublish`] on zero or more than one publish, and
    /// [`RungError::WheelsMessage`] on a wrong key or length.
    fn step_pose(&mut self, t_ms: u32, pose: [f64; 3]) -> Result<[f64; 2], RungError>;

    /// Fuel accounting over every call made into the payload so far.
    fn fuel(&self) -> Fuel;
}

/// [`DiscreteBlock`] adapter that serves each controller sample from the
/// image while checking bit-identity against the host reference.
///
/// [`DiscreteBlock::step`] cannot fail, so the first error is latched in
/// `error` and later samples fall back to the host reference outputs
/// (which keeps the engine well-defined until [`run_scenario_on`]
/// surfaces the error).
struct RungBlock<'a, I: ControllerImage + ?Sized> {
    image: &'a mut I,
    host: GoToGoalController,
    /// Controller sample counter `k` (`t_k = k * Ts`).
    k: u32,
    error: Option<RungError>,
}

impl<I: ControllerImage + ?Sized> DiscreteBlock for RungBlock<'_, I> {
    fn step(&mut self, t: f64, inputs: &[f64], outputs: &mut [f64], p: &Params) {
        // Host reference first: `[v, omega, w_r, w_l, saturated]`. The
        // recorder/metrics take v/omega/saturated from here (see the
        // crate docs for why the bit-identity check makes that sound).
        self.host.step(t, inputs, outputs, p);
        let k = self.k;
        self.k += 1;
        if self.error.is_some() {
            return;
        }
        let t_ms = k * TS_MS;
        let pose = [inputs[0], inputs[1], inputs[2]];
        match self.image.step_pose(t_ms, pose) {
            Ok(wheels) => {
                // Per tick from tick 0: the payload's wheel command bit
                // patterns must equal the host reference's.
                for (wheel, got, want) in [
                    ("w_r", wheels[0], outputs[2]),
                    ("w_l", wheels[1], outputs[3]),
                ] {
                    if got.to_bits() != want.to_bits() {
                        self.error = Some(RungError::Divergence {
                            k,
                            t_ms,
                            wheel,
                            payload_bits: got.to_bits(),
                            host_bits: want.to_bits(),
                        });
                        return;
                    }
                }
                // The payload's own commands drive the plant.
                outputs[2] = wheels[0];
                outputs[3] = wheels[1];
            }
            Err(e) => self.error = Some(e),
        }
    }
}

/// Everything one in-process rung run produced.
#[derive(Debug)]
pub struct RungRun {
    /// The metric report, computed identically to
    /// [`aluda_sim::robot::run_scenario`].
    pub report: RunReport,
    /// The full-rate traces.
    pub recorder: Recorder,
    /// Fuel accounting over every call into the payload (RL-019), in the
    /// units of the interpreter that ran it.
    pub fuel: Fuel,
}

/// Runs one scenario with `image` in the loop, at rung `rung` (`"C3"` or
/// `"C4"`, used only in the fuel warning so a figure names its rung).
///
/// Same engine as [`aluda_sim::robot::run_scenario`] (shared via
/// [`run_scenario_with`]): RK4 plant at `dt_p = 1 ms`, ZOH controller at
/// `t_k = k * Ts` for `k = 0..`, integer step counter. The goal is
/// delivered once before the first pose; every controller sample is
/// bit-compared payload-vs-host — see the crate docs.
///
/// # Errors
///
/// Any [`RungError`]; notably [`RungError::Divergence`] naming the first
/// differing sample, and [`RungError::FuelExceeded`] when a single call
/// used more than [`FUEL_BUDGET`].
pub fn run_scenario_on<I: ControllerImage + ?Sized>(
    s: &Scenario,
    image: &mut I,
    rung: &str,
) -> Result<RungRun, RungError> {
    let (xg, yg) = s.goal.unwrap_or(DEFAULT_GOAL);
    image.deliver_goal([xg, yg])?;

    let mut block = RungBlock {
        image,
        host: GoToGoalController,
        k: 0,
        error: None,
    };
    let (report, recorder) = run_scenario_with(s, &mut block);
    let error = block.error.take();
    let fuel = block.image.fuel();
    drop(block);
    if let Some(e) = error {
        return Err(e);
    }

    if fuel.max_call > FUEL_BUDGET {
        return Err(RungError::FuelExceeded {
            max_call: fuel.max_call,
        });
    }
    if fuel.max_call > FUEL_WARN {
        eprintln!(
            "warning: rung {rung} {}: payload max_call fuel {} exceeds {} (budget {}; RL-019)",
            s.name, fuel.max_call, FUEL_WARN, FUEL_BUDGET
        );
    }
    Ok(RungRun {
        report,
        recorder,
        fuel,
    })
}

/// The scenario's resolved [`CtrlParams`] (base parameters plus
/// overrides, same path resolution as [`GoToGoalController`]).
fn ctrl_params_for(s: &Scenario) -> Option<CtrlParams> {
    let mut p = default_params();
    for (path, value) in &s.overrides {
        p.set(path, *value);
    }
    Some(CtrlParams {
        r: p.get("plant.r")?,
        track: p.get("plant.track")?,
        kv: p.get("controller.kv")?,
        kw: p.get("controller.kw")?,
        vmax: p.get("controller.vmax")?,
        wmax: p.get("controller.wmax")?,
        rho_gate: p.get("controller.rho_gate")?,
    })
}

/// The reference parameter set whose baked parameters equal the
/// scenario's resolved ones: TC-1/TC-2 → `default`, TC-3 → `wmax4`,
/// TC-4 → `kw1`. `None` when no image matches (e.g. an unknown override).
#[must_use]
pub fn param_set_for(s: &Scenario) -> Option<ParamSet> {
    let cp = ctrl_params_for(s)?;
    parameter_sets().into_iter().find(|set| set.params == cp)
}

/// The image directory under `root` serving `s` (see [`param_set_for`]).
///
/// # Errors
///
/// [`RungError::NoParamSet`] when no reference set matches, or
/// [`RungError::MissingImage`] when the directory has no `payload.wasm`.
pub fn image_dir_for(root: &Path, s: &Scenario) -> Result<PathBuf, RungError> {
    let set = param_set_for(s).ok_or_else(|| RungError::NoParamSet {
        scenario: s.name.clone(),
    })?;
    let dir = root.join(set.name);
    if dir.join("payload.wasm").is_file() {
        Ok(dir)
    } else {
        Err(RungError::MissingImage(dir))
    }
}

/// Resolves the payload image root: `ALUDA_SIL_WASM=<dir>` (a prebuilt
/// `aluda build -o` output root) when set; otherwise builds all three
/// reference sets into `out_default` via
/// [`aluda_codegen_wasm::build_all`] and returns it.
///
/// The variable keeps its `ALUDA_SIL_WASM` name although both rungs read
/// it: it is the published name `aluda-hil` and CI already set, and a
/// second spelling for the same directory would be one more thing to get
/// wrong.
///
/// # Errors
///
/// [`RungError::Build`] when the build fails.
pub fn ensure_images(out_default: &Path) -> Result<PathBuf, RungError> {
    if let Some(dir) = std::env::var_os("ALUDA_SIL_WASM")
        && !dir.is_empty()
    {
        return Ok(PathBuf::from(dir));
    }
    aluda_codegen_wasm::build_all(out_default).map_err(RungError::Build)?;
    Ok(out_default.to_path_buf())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use aluda_sim::robot::reference_scenarios;

    #[test]
    fn param_set_resolution_matches_the_reference_images() {
        let want = [
            ("tc1_nominal", "default"),
            ("tc2_goal_behind", "default"),
            ("tc3_weak_motors", "wmax4"),
            ("tc4_low_turn_gain", "kw1"),
        ];
        for (scenario, set) in want {
            let s = reference_scenarios()
                .into_iter()
                .find(|s| s.name == scenario)
                .unwrap();
            assert_eq!(param_set_for(&s).unwrap().name, set, "{scenario}");
        }
        // An override no image bakes resolves to no set.
        let odd = Scenario {
            name: "odd".into(),
            t_end_s: 1.0,
            goal: None,
            overrides: vec![("controller.kv".into(), 0.123)],
        };
        assert!(param_set_for(&odd).is_none());
    }

    /// A fake image whose wheels are the host reference's: the engine
    /// must accept it and report the fuel the image reported.
    struct Agreeing {
        goal: [f64; 2],
        fuel: Fuel,
    }

    impl ControllerImage for Agreeing {
        fn deliver_goal(&mut self, goal: [f64; 2]) -> Result<(), RungError> {
            self.goal = goal;
            Ok(())
        }

        fn step_pose(&mut self, _t_ms: u32, pose: [f64; 3]) -> Result<[f64; 2], RungError> {
            self.fuel.calls += 1;
            let out = aluda_robot_core::controller_step(pose, self.goal, &CtrlParams::DEFAULT);
            Ok([out.w_r, out.w_l])
        }

        fn fuel(&self) -> Fuel {
            self.fuel
        }
    }

    /// AL-PIL-02 (shared half): the engine is what rejects a divergence,
    /// and it names the first differing sample rather than the last.
    /// `Disagreeing` flips one bit of `w_l` at sample `at`, which is the
    /// smallest possible disagreement an interpreter could produce.
    struct Disagreeing {
        inner: Agreeing,
        at: u32,
        k: u32,
    }

    impl ControllerImage for Disagreeing {
        fn deliver_goal(&mut self, goal: [f64; 2]) -> Result<(), RungError> {
            self.inner.deliver_goal(goal)
        }

        fn step_pose(&mut self, t_ms: u32, pose: [f64; 3]) -> Result<[f64; 2], RungError> {
            let mut w = self.inner.step_pose(t_ms, pose)?;
            let k = self.k;
            self.k += 1;
            if k >= self.at {
                w[1] = f64::from_bits(w[1].to_bits() ^ 1);
            }
            Ok(w)
        }

        fn fuel(&self) -> Fuel {
            self.inner.fuel()
        }
    }

    fn tc1() -> Scenario {
        reference_scenarios()
            .into_iter()
            .find(|s| s.name == "tc1_nominal")
            .unwrap()
    }

    #[test]
    fn the_engine_matches_the_pure_simulator_when_the_image_agrees() {
        let mut image = Agreeing {
            goal: [0.0, 0.0],
            fuel: Fuel::default(),
        };
        let s = tc1();
        let run = run_scenario_on(&s, &mut image, "test").unwrap();
        let (pure_report, pure_rec) = aluda_sim::robot::run_scenario(&s);
        assert_eq!(run.recorder.digest(), pure_rec.digest());
        assert_eq!(run.report, pure_report);
        assert_eq!(run.fuel.calls, 1500);
    }

    #[test]
    fn one_flipped_bit_fails_at_the_first_differing_sample() {
        let mut image = Disagreeing {
            inner: Agreeing {
                goal: [0.0, 0.0],
                fuel: Fuel::default(),
            },
            at: 7,
            k: 0,
        };
        let err = run_scenario_on(&tc1(), &mut image, "test").unwrap_err();
        match err {
            RungError::Divergence {
                k,
                t_ms,
                wheel,
                payload_bits,
                host_bits,
            } => {
                assert_eq!(k, 7, "the first differing sample, not a later one");
                assert_eq!(t_ms, 70);
                assert_eq!(wheel, "w_l");
                assert_eq!(payload_bits ^ host_bits, 1);
            }
            other => panic!("expected a divergence, got {other}"),
        }
    }

    /// Every error this crate can report says what it is about.
    ///
    /// The same discipline as `aluda-hil`'s "every error says what to do
    /// about it": an in-process rung's failure is read by whoever is
    /// bisecting a divergence, so a `Divergence` has to name the sample
    /// and the bits, a `WheelsPublish` the time and the count, and a
    /// `FuelExceeded` the figure and the budget. A variant whose message
    /// omitted its own subject would be a worse diagnostic than a
    /// backtrace.
    #[test]
    fn every_rung_error_names_its_subject() {
        let cases: Vec<(RungError, Vec<&str>)> = vec![
            (
                RungError::Io(
                    PathBuf::from("/images/payload.wasm"),
                    std::io::Error::other("nope"),
                ),
                vec!["/images/payload.wasm", "nope"],
            ),
            (
                RungError::Binding("short record".into()),
                vec!["binding.bin", "short record"],
            ),
            (
                RungError::Load("not a module".into()),
                vec!["load", "not a module"],
            ),
            (
                RungError::Trap("out of fuel".into()),
                vec!["trap", "out of fuel"],
            ),
            (
                RungError::NotDelivered { key: "robot/pose" },
                vec!["robot/pose", "no subscriber"],
            ),
            (
                RungError::GoalDrove { published: 2 },
                vec!["2", "must produce none"],
            ),
            (
                RungError::WheelsPublish { t_ms: 70, got: 0 },
                vec!["70", "0", "exactly one"],
            ),
            (
                RungError::WheelsMessage {
                    t_ms: 120,
                    key: "robot/other".into(),
                    len: 8,
                },
                vec!["120", "robot/other", "8", "16 bytes"],
            ),
            (
                RungError::Divergence {
                    k: 7,
                    t_ms: 70,
                    wheel: "w_l",
                    payload_bits: 0x1234,
                    host_bits: 0x1235,
                },
                vec![
                    "k=7",
                    "t=70",
                    "w_l",
                    "0x0000000000001234",
                    "0x0000000000001235",
                ],
            ),
            (
                RungError::FuelExceeded {
                    max_call: FUEL_BUDGET + 5,
                },
                vec!["1000005", "1000000", "RL-019"],
            ),
            (
                RungError::NoParamSet {
                    scenario: "odd".into(),
                },
                vec!["odd", "no reference image"],
            ),
            (
                RungError::MissingImage(PathBuf::from("/images/default")),
                vec!["/images/default", "payload.wasm", "ALUDA_SIL_WASM"],
            ),
        ];
        for (err, wants) in cases {
            let text = err.to_string();
            assert!(!text.is_empty(), "{err:?} has an empty message");
            for want in wants {
                assert!(
                    text.contains(want),
                    "{err:?}: message {text:?} does not name {want:?}"
                );
            }
            // It is an Error, so a caller can chain it.
            let as_error: &dyn std::error::Error = &err;
            assert_eq!(as_error.to_string(), text);
        }
    }

    #[test]
    fn a_single_call_over_the_budget_fails_the_run() {
        let mut image = Agreeing {
            goal: [0.0, 0.0],
            fuel: Fuel {
                calls: 0,
                max_call: FUEL_BUDGET + 1,
                total: FUEL_BUDGET + 1,
            },
        };
        match run_scenario_on(&tc1(), &mut image, "test").unwrap_err() {
            RungError::FuelExceeded { max_call } => assert_eq!(max_call, FUEL_BUDGET + 1),
            other => panic!("expected FuelExceeded, got {other}"),
        }
    }
}
