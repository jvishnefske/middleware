//! The `wasm-host` half of an in-process rung: one loaded payload image,
//! driven message by message.
//!
//! **This file is compiled by two crates.** `aluda-sil` owns it as
//! `aluda_sil::session` and `aluda-pil` includes it with
//! `#[path = "../../aluda-sil/src/session.rs"] mod session;`. The two
//! builds differ in one thing and nothing else: which interpreter
//! `wasm-host` was built on (`wasm_host::BACKEND` is `"wasmi"` for C3 and
//! `"micro"` for C4). Sharing the source is the same move as
//! `aluda-robot-core` being one controller compiled into both the
//! simulator and the payload — if the harness were written twice, a rung
//! comparison would be comparing two harnesses.
//!
//! Nothing here names an interpreter, and nothing here may: the only
//! `wasm-host` items used are the ones both backends export.

use std::path::Path;

use aluda_rung::physical::TargetFacts;
use aluda_rung::{ControllerImage, Fuel, RungError};
use middleware::Key;
use middleware::loader::binding::Binding;
use wasm_host::{AbiError, Compiled, Device, Limits, Payload, Pull};

/// Capture device for the plant side: records every publish, serves a
/// settable millisecond clock, and refuses peripherals (`gpio` and
/// everything defaulted in [`Device`]) — the reference payload must not
/// touch any.
#[derive(Debug, Default)]
pub struct PlantDevice {
    /// The clock [`Device::now_ms`] serves; the harness sets it to `t_k`
    /// before each delivery.
    pub now_ms: u32,
    /// Every publish since the last clear, as `(key, bytes)`.
    pub published: Vec<(String, Vec<u8>)>,
}

impl Device for PlantDevice {
    fn log(&mut self, _line: &str) {}

    fn publish(&mut self, key: Key<'_>, data: &[u8]) -> Result<(), AbiError> {
        self.published
            .push((key.as_str().to_string(), data.to_vec()));
        Ok(())
    }

    fn now_ms(&mut self) -> u32 {
        self.now_ms
    }

    fn gpio_output(&mut self, _pin: u8) -> Result<(), AbiError> {
        Err(AbiError::Unsupported)
    }

    fn gpio_input(&mut self, _pin: u8, _pull: Pull) -> Result<(), AbiError> {
        Err(AbiError::Unsupported)
    }

    fn gpio_write(&mut self, _pin: u8, _high: bool) -> Result<(), AbiError> {
        Err(AbiError::Unsupported)
    }

    fn gpio_read(&mut self, _pin: u8) -> Result<bool, AbiError> {
        Err(AbiError::Unsupported)
    }
}

/// `f64` slice to little-endian bytes (the channel wire format).
fn le_f64s(values: &[f64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// `f64` from 8 little-endian bytes at `at` (caller checks the length).
fn f64_at(bytes: &[u8], at: usize) -> f64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&bytes[at..at + 8]);
    f64::from_le_bytes(b)
}

/// One loaded payload image plus its capture device: the in-process
/// counterpart of the embedded runtime, driven message by message.
pub struct Session {
    payload: Payload<PlantDevice>,
    image_bytes: u32,
    heap_needed_bytes: u32,
    memory_reach_bytes: u32,
}

impl Session {
    /// Loads `payload.wasm` + `binding.bin` from an image directory (the
    /// `aluda build` per-set layout) under the host's default limits.
    ///
    /// # Errors
    ///
    /// As [`Session::open_for`].
    pub fn open(image_dir: &Path) -> Result<Self, RungError> {
        Session::open_for(image_dir, None)
    }

    /// Loads the image under a **target's** linear-memory cap, through
    /// [`Payload::instantiate_bound`].
    ///
    /// `max_memory_bytes` is a physical model's
    /// [`aluda_rung::physical::PhysicalModel::max_memory_bytes`]: the cap
    /// that target's firmware enforces. `None` is
    /// [`Limits::default`] — a host's two pages, which is what rung C3 has
    /// always used.
    ///
    /// Passing the target's cap is what makes a PIL run more than a second
    /// SIL run: the image is loaded by the product's own runtime under the
    /// limits the real chip gives it, so a module that would not fit fails
    /// here with the runtime's own `LoadError` rather than with arithmetic
    /// this repository invented.
    ///
    /// # Errors
    ///
    /// [`RungError::Io`] reading the artifacts, [`RungError::Binding`] on
    /// a bad binding record, [`RungError::Load`] from `wasm-host` — whose
    /// wording is the backend's own.
    pub fn open_for(image_dir: &Path, max_memory_bytes: Option<u32>) -> Result<Self, RungError> {
        let read = |name: &str| -> Result<Vec<u8>, RungError> {
            let path = image_dir.join(name);
            std::fs::read(&path).map_err(|e| RungError::Io(path, e))
        };
        let wasm = read("payload.wasm")?;
        let binding_bytes = read("binding.bin")?;
        let binding =
            Binding::decode(&binding_bytes).map_err(|e| RungError::Binding(format!("{e:?}")))?;
        let limits = match max_memory_bytes {
            Some(bytes) => Limits::bytes(bytes),
            None => Limits::default(),
        };
        // Measured before the image buffer is handed over, under the
        // limits it is actually loaded with.
        let image_bytes = u32::try_from(wasm.len()).unwrap_or(u32::MAX);
        let heap_needed_bytes = limits.heap_needed(&wasm);
        let memory_reach_bytes = wasm_host::abi::memory_reach(&wasm, limits.max_memory_bytes);
        let compiled = Compiled::new(&wasm, limits).map_err(|e| RungError::Load(e.to_string()))?;
        let payload = Payload::instantiate_bound(compiled, PlantDevice::default(), Some(&binding))
            .map_err(|e| RungError::Load(e.to_string()))?;
        Ok(Session {
            payload,
            image_bytes,
            heap_needed_bytes,
            memory_reach_bytes,
        })
    }

    /// The interpreter this session's `wasm-host` was built on
    /// (`"wasmi"` at C3, `"micro"` at C4).
    ///
    /// A property of the build, not of a flag a caller passes, which is
    /// the whole reason C4 is a separate cargo workspace.
    #[must_use]
    pub fn backend() -> &'static str {
        wasm_host::BACKEND
    }

    /// What this session measured about the loaded image, ready to hold
    /// against a physical model
    /// ([`aluda_rung::physical::judge_target`]).
    ///
    /// The fuel figure is whatever has been used so far, so a caller takes
    /// these **after** a run.
    #[must_use]
    pub fn target_facts(&self) -> TargetFacts {
        TargetFacts {
            backend: wasm_host::BACKEND,
            image_bytes: self.image_bytes,
            heap_needed_bytes: self.heap_needed_bytes,
            memory_reach_bytes: self.memory_reach_bytes,
            max_call_fuel: self.payload.fuel_stats().max_call,
        }
    }
}

impl ControllerImage for Session {
    fn deliver_goal(&mut self, goal: [f64; 2]) -> Result<(), RungError> {
        self.payload.device().published.clear();
        let delivered = self
            .payload
            .deliver(Key::from_static("robot/goal"), &le_f64s(&goal))
            .map_err(|e| RungError::Trap(e.to_string()))?;
        if !delivered {
            return Err(RungError::NotDelivered { key: "robot/goal" });
        }
        let published = self.payload.device().published.len();
        if published != 0 {
            return Err(RungError::GoalDrove { published });
        }
        Ok(())
    }

    fn step_pose(&mut self, t_ms: u32, pose: [f64; 3]) -> Result<[f64; 2], RungError> {
        {
            let dev = self.payload.device();
            dev.now_ms = t_ms;
            dev.published.clear();
        }
        let delivered = self
            .payload
            .deliver(Key::from_static("robot/pose"), &le_f64s(&pose))
            .map_err(|e| RungError::Trap(e.to_string()))?;
        if !delivered {
            return Err(RungError::NotDelivered { key: "robot/pose" });
        }
        let published = &self.payload.device().published;
        if published.len() != 1 {
            return Err(RungError::WheelsPublish {
                t_ms,
                got: published.len(),
            });
        }
        let (key, bytes) = &published[0];
        if key != "robot/wheels" || bytes.len() != 16 {
            return Err(RungError::WheelsMessage {
                t_ms,
                key: key.clone(),
                len: bytes.len(),
            });
        }
        Ok([f64_at(bytes, 0), f64_at(bytes, 8)])
    }

    fn fuel(&self) -> Fuel {
        let s = self.payload.fuel_stats();
        Fuel {
            calls: s.calls,
            max_call: s.max_call,
            total: s.total,
        }
    }
}

/// These tests are compiled by **both** rung crates, like the rest of
/// this file, so each one runs twice: once against wasmi (rung C3) and
/// once against `wasm-micro` (rung C4). That is deliberate for the load
/// failures below — the two interpreters word their `LoadError`
/// differently, and the harness must classify them the same way either
/// way, so nothing here asserts on a backend's wording.
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// A device must refuse every peripheral: the reference payload
    /// touches none, so a run that started driving a pin would be running
    /// something other than the controller under test.
    #[test]
    fn the_plant_device_refuses_every_peripheral() {
        let mut dev = PlantDevice::default();
        assert!(matches!(dev.gpio_output(3), Err(AbiError::Unsupported)));
        assert!(matches!(
            dev.gpio_input(3, Pull::None),
            Err(AbiError::Unsupported)
        ));
        assert!(matches!(
            dev.gpio_write(3, true),
            Err(AbiError::Unsupported)
        ));
        assert!(matches!(dev.gpio_read(3), Err(AbiError::Unsupported)));
        // Logging is accepted and dropped; publishing is recorded.
        dev.log("ignored");
        dev.publish(Key::from_static("robot/wheels"), &[1, 2, 3])
            .unwrap();
        assert_eq!(dev.published.len(), 1);
        assert_eq!(dev.published[0].0, "robot/wheels");
        assert_eq!(dev.published[0].1, vec![1, 2, 3]);
        // The clock is whatever the harness set.
        dev.now_ms = 70;
        assert_eq!(dev.now_ms(), 70);
    }

    /// The wire format both directions: little-endian `f64`s, which is
    /// what the channel carries and what `step_pose` reads back.
    #[test]
    fn the_channel_wire_format_round_trips() {
        let values = [1.5_f64, -0.0, f64::MAX];
        let bytes = le_f64s(&values);
        assert_eq!(bytes.len(), 24);
        for (i, want) in values.iter().enumerate() {
            let got = f64_at(&bytes, i * 8);
            assert_eq!(
                got.to_bits(),
                want.to_bits(),
                "bit patterns, not values: a signed zero must survive"
            );
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aluda-session-{}-{}-{name}",
            wasm_host::BACKEND,
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A missing artifact is an [`RungError::Io`] naming the path it
    /// looked for, not a panic and not a bare "not found".
    #[test]
    fn a_missing_artifact_is_an_io_error_naming_the_path() {
        let dir = scratch("empty");
        let _ = std::fs::remove_file(dir.join("payload.wasm"));
        match Session::open(&dir) {
            Err(RungError::Io(path, _)) => assert!(path.ends_with("payload.wasm")),
            Err(other) => panic!("expected Io, got {other}"),
            Ok(_) => panic!("an empty directory must not open"),
        }
        // With an image but no binding record, the binding is what is
        // missing — the order matters, because a reader needs to know
        // which file to go and look at.
        std::fs::write(dir.join("payload.wasm"), b"\0asm").unwrap();
        match Session::open(&dir) {
            Err(RungError::Io(path, _)) => assert!(path.ends_with("binding.bin")),
            Err(other) => panic!("expected Io, got {other}"),
            Ok(_) => panic!("a missing binding record must not open"),
        }
    }

    /// A `binding.bin` that does not decode is a [`RungError::Binding`],
    /// distinct from a load failure: the record is this repository's
    /// output, and conflating the two would send a reader to the wrong
    /// file.
    #[test]
    fn an_undecodable_binding_record_is_its_own_error() {
        let dir = scratch("bad-binding");
        std::fs::write(dir.join("payload.wasm"), b"\0asm\x01\0\0\0").unwrap();
        std::fs::write(dir.join("binding.bin"), b"not a binding record").unwrap();
        match Session::open(&dir) {
            Err(RungError::Binding(msg)) => assert!(!msg.is_empty()),
            Err(other) => panic!("expected Binding, got {other}"),
            Ok(_) => panic!("an undecodable binding record must not open"),
        }
    }

    /// An image the runtime will not take is a [`RungError::Load`]
    /// carrying the backend's own wording.
    ///
    /// Nothing here asserts *what* that wording is: wasmi validates and
    /// `wasm-micro` does not, so the two refuse different things in
    /// different words. What both rungs must do is classify it as a load
    /// failure rather than crash, and that is what this asserts — in both
    /// crates, because this file is compiled by both.
    #[test]
    fn an_image_the_runtime_refuses_is_a_load_error() {
        let dir = scratch("bad-image");
        // A valid, empty binding record, so the image is the only
        // problem.
        let binding = Binding::new([0u8; 32], middleware::loader::trust::Version(1));
        let mut buf = [0u8; 512];
        let len = binding.encode(&mut buf).expect("an empty binding encodes");
        std::fs::write(dir.join("binding.bin"), &buf[..len]).unwrap();
        // Not a WebAssembly module at all: no magic, no version.
        std::fs::write(dir.join("payload.wasm"), b"this is not wasm").unwrap();
        match Session::open(&dir) {
            Err(RungError::Load(msg)) => assert!(!msg.is_empty(), "the backend's own wording"),
            Err(other) => panic!("expected Load, got {other}"),
            Ok(_) => panic!("a non-wasm image must not open"),
        }
    }
}
