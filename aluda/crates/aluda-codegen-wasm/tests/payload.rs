//! End-to-end tests of the payload build driver: generate + build the
//! `default` set with the real cargo (these tests run under
//! `nix develop -c cargo test`, so cargo is on PATH), then load the image
//! through `wasm-host` with the emitted `binding.bin` and check rung C3
//! bit-identity against the host-side `aluda_robot_core::controller_step`,
//! the `mw.channels` section, and cross-directory reproducibility.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use aluda_codegen_wasm::{BuiltSet, build_baked, build_set};
use aluda_lower::payload_gen::{ParamSet, parameter_sets};
use middleware::Key;
use middleware::loader::binding::Binding;
use middleware::wasm_abi::channels::{DataKind, Direction};
use wasm_host::{AbiError, Compiled, Device, Limits, Payload, Pull};

/// A scratch directory under the workspace target dir (fresh per name).
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/aluda-test-payloads")
        .join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    dir
}

fn default_set() -> ParamSet {
    parameter_sets()[0]
}

/// The `default` image, built once and shared by the loading tests.
fn built_default() -> &'static BuiltSet {
    static BUILT: OnceLock<BuiltSet> = OnceLock::new();
    BUILT.get_or_init(|| build_set(&default_set(), &scratch("shared")).unwrap())
}

/// The compiled template, built once and shared by every test that only
/// needs to patch it.
///
/// One build, not one per test: each `build_template` call compiles the
/// whole `wasm32-unknown-unknown` dependency tree into its output root,
/// and a tree per test is how the CI coverage job ran out of disk. The
/// tests below are about `patch`, which is pure — they do not each need
/// their own compiler run to be independent.
fn shared_template() -> &'static aluda_codegen_wasm::BuiltTemplate {
    static TEMPLATE: OnceLock<aluda_codegen_wasm::BuiltTemplate> = OnceLock::new();
    TEMPLATE.get_or_init(|| aluda_codegen_wasm::build_template(&scratch("template")).unwrap())
}

/// Capture-only device: records every publish.
#[derive(Default)]
struct Board {
    published: Vec<(String, Vec<u8>)>,
}

impl Device for Board {
    fn log(&mut self, _: &str) {}
    fn publish(&mut self, key: Key<'_>, data: &[u8]) -> Result<(), AbiError> {
        self.published
            .push((key.as_str().to_string(), data.to_vec()));
        Ok(())
    }
    fn now_ms(&mut self) -> u32 {
        0
    }
    fn gpio_output(&mut self, _: u8) -> Result<(), AbiError> {
        Ok(())
    }
    fn gpio_input(&mut self, _: u8, _: Pull) -> Result<(), AbiError> {
        Ok(())
    }
    fn gpio_write(&mut self, _: u8, _: bool) -> Result<(), AbiError> {
        Ok(())
    }
    fn gpio_read(&mut self, _: u8) -> Result<bool, AbiError> {
        Ok(false)
    }
}

fn load(built: &BuiltSet) -> Payload<Board> {
    let wasm = std::fs::read(&built.wasm).unwrap();
    let binding_bytes = std::fs::read(&built.binding).unwrap();
    let binding = Binding::decode(&binding_bytes).unwrap();
    let compiled = Compiled::new(&wasm, Limits::default()).unwrap();
    Payload::instantiate_bound(compiled, Board::default(), Some(&binding)).unwrap()
}

fn le_f64s(values: &[f64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

#[test]
fn payload_builds_and_loads() {
    let built = built_default();
    let mut p = load(built);

    // goal(2.0, 1.5) then pose(0, 0, pi/2): exactly one wheels publish,
    // bit-equal to the host-side controller_step (rung C3).
    let goal = [2.0f64, 1.5];
    let pose = [0.0f64, 0.0, std::f64::consts::FRAC_PI_2];
    assert!(
        p.deliver(Key::from_static("robot/goal"), &le_f64s(&goal))
            .unwrap()
    );
    assert!(p.device().published.is_empty(), "goal alone must not drive");
    assert!(
        p.deliver(Key::from_static("robot/pose"), &le_f64s(&pose))
            .unwrap()
    );
    let published = p.device().published.clone();
    assert_eq!(published.len(), 1, "exactly one wheels publish per pose");
    let (key, bytes) = &published[0];
    assert_eq!(key, "robot/wheels");
    let want = aluda_robot_core::controller_step(pose, goal, &default_set().params);
    assert_eq!(bytes, &le_f64s(&[want.w_r, want.w_l]), "C3 bit-identity");

    // RL-011 zero-before-goal: a fresh instance commands (0.0, 0.0) bits
    // for a pose that arrives before any goal.
    let mut fresh = load(built);
    assert!(
        fresh
            .deliver(Key::from_static("robot/pose"), &le_f64s(&pose))
            .unwrap()
    );
    let published = fresh.device().published.clone();
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].0, "robot/wheels");
    assert_eq!(published[0].1, le_f64s(&[0.0, 0.0]));

    // Wrong-length messages are ignored: no new publish.
    assert!(
        fresh
            .deliver(Key::from_static("robot/pose"), b"short")
            .unwrap()
    );
    assert_eq!(fresh.device().published.len(), 1);
}

#[test]
fn payload_mw_channels_section() {
    let built = built_default();
    let wasm = std::fs::read(&built.wasm).unwrap();
    // `Compiled::new` decodes the image's `mw.channels` custom section
    // (middleware's `wasm_abi::channels::SECTION`).
    let compiled = Compiled::new(&wasm, Limits::default()).unwrap();
    let decls = compiled.channels();
    let got: Vec<_> = decls
        .iter()
        .map(|c| (c.name.as_str(), c.dir, c.kind, c.required()))
        .collect();
    assert_eq!(
        got,
        [
            ("pose", Direction::In, DataKind::Bytes, true),
            ("goal", Direction::In, DataKind::Bytes, true),
            ("wheels", Direction::Out, DataKind::Bytes, true),
        ]
    );
}

/// AL-WEB-03. The load-bearing claim of the browser deploy path:
/// patching the template's 56-byte parameter block produces exactly the
/// image a compiler produces from a crate with those parameters in its
/// source. Both are built here and compared byte for byte, for every
/// reference parameter set — including `kw1`, whose `kw = 1.0` is the
/// value that defeats the alternative design (rewriting the image's
/// folded parameter *constants*, which for `kw = 1.0` has no multiply
/// left to rewrite).
///
/// This is the check that catches a toolchain upgrade silently changing
/// how the generated source compiles. It is the reason `build_baked`
/// exists at all.
#[test]
fn template_patching_equals_a_baked_build() {
    let template = shared_template();
    // One output root for all three oracles, so they share the nested
    // cargo target dir rather than building the dependency tree thrice.
    let oracles = scratch("baked");
    for set in parameter_sets() {
        let patched = aluda_payload_image::patch(&template.bytes, &set.params).unwrap();
        let baked = build_baked(&set, &oracles).unwrap();
        let baked_bytes = std::fs::read(&baked.wasm).unwrap();
        assert_eq!(
            patched.len(),
            baked_bytes.len(),
            "set {}: patched image is {} bytes, the baked build is {}",
            set.name,
            patched.len(),
            baked_bytes.len()
        );
        let diffs: Vec<usize> = patched
            .iter()
            .zip(baked_bytes.iter())
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, _)| i)
            .collect();
        assert!(
            diffs.is_empty(),
            "set {}: patching the template differs from compiling it at {} byte(s): {:?}",
            set.name,
            diffs.len(),
            &diffs[..diffs.len().min(16)]
        );
    }
}

/// The parameter block must be findable in the compiled template exactly
/// once, and nothing else in the image may move when it is rewritten.
#[test]
fn the_template_carries_one_locatable_parameter_block() {
    let template = shared_template();
    let at = aluda_payload_image::locate(&template.bytes).unwrap();
    assert_eq!(at, template.param_offset);
    assert_eq!(
        aluda_payload_image::params_at(&template.bytes, at),
        Some(aluda_payload_image::TEMPLATE_PARAMS)
    );
    for set in parameter_sets() {
        let patched = aluda_payload_image::patch(&template.bytes, &set.params).unwrap();
        assert_eq!(patched.len(), template.bytes.len());
        assert_eq!(&patched[..at], &template.bytes[..at]);
        let end = at + aluda_payload_image::PARAM_BLOCK_LEN;
        assert_eq!(&patched[end..], &template.bytes[end..]);
        assert_eq!(
            aluda_payload_image::params_at(&patched, at),
            Some(set.params)
        );
    }
}

/// The optimization barrier in the generated source actually holds: an
/// image patched to different parameters *runs* those parameters. Without
/// `black_box`, `PARAM_BITS` folds into the controller and this test
/// fails while every byte-level test still passes — which is why it is
/// here and not only in the SIL rung.
#[test]
fn patched_image_runs_the_patched_parameters() {
    let template = shared_template();
    let goal = [2.0f64, 1.5];
    let pose = [0.0f64, 0.0, std::f64::consts::FRAC_PI_2];
    let mut seen: Vec<(f64, f64)> = Vec::new();
    for set in parameter_sets() {
        let wasm = aluda_payload_image::patch(&template.bytes, &set.params).unwrap();
        let binding_bytes =
            aluda_payload_image::standard_binding(aluda_payload_image::image_sha256(&wasm))
                .unwrap();
        let binding = Binding::decode(&binding_bytes).unwrap();
        let compiled = Compiled::new(&wasm, Limits::default()).unwrap();
        let mut p = Payload::instantiate_bound(compiled, Board::default(), Some(&binding)).unwrap();
        assert!(
            p.deliver(Key::from_static("robot/goal"), &le_f64s(&goal))
                .unwrap()
        );
        assert!(
            p.deliver(Key::from_static("robot/pose"), &le_f64s(&pose))
                .unwrap()
        );
        let published = p.device().published.clone();
        assert_eq!(published.len(), 1);
        let want = aluda_robot_core::controller_step(pose, goal, &set.params);
        assert_eq!(
            published[0].1,
            le_f64s(&[want.w_r, want.w_l]),
            "set {}: the patched image must run the patched parameters",
            set.name
        );
        seen.push((want.w_r, want.w_l));
    }
    // Sanity on the test itself: the three sets must not all agree, or
    // the assertion above would pass for an image that ignored them.
    assert!(
        seen.iter().any(|w| w != &seen[0]),
        "the reference sets produce identical wheel commands for this \
         pose, so this test cannot detect a folded parameter block"
    );
}

#[test]
fn payload_build_is_reproducible() {
    // Two builds of the same set in two DIFFERENT scratch directories:
    // the metadata wrapper + remapping must make the images byte-equal.
    let a = build_set(&default_set(), &scratch("repro-a")).unwrap();
    let b = build_set(&default_set(), &scratch("repro-b")).unwrap();
    let wasm_a = std::fs::read(&a.wasm).unwrap();
    let wasm_b = std::fs::read(&b.wasm).unwrap();
    assert_eq!(a.wasm_sha256, b.wasm_sha256);
    assert_eq!(
        wasm_a,
        wasm_b,
        "payload.wasm differs between {} and {}",
        a.wasm.display(),
        b.wasm.display()
    );
}
