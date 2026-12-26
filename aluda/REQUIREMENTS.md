# Aluda System Requirements

Aluda is a Rust workspace (`crates/aluda-*`) that turns declarative TOML
models into deterministic simulations and signed WASM payloads for the
`../middleware` runtime. The Python/C++ generator these requirements
originally described is retired as of milestone M6 (see TODO.md and
`docs/python-parity.md`); requirement ids below are kept where the
requirement survived the rewrite, and retired ids are listed with their
disposition so the history stays auditable.

The authoritative, test-backed requirement list for the Rust workspace
is `design-rust.md`: every `AL-<AREA>-<NN>` line names the test that
demonstrates it, and the CI guard `trace_every_requirement_has_a_test`
(`crates/aluda-cli/tests/traceability.rs`) fails if any named test does
not exist. The simulation method and golden results are normative in the
use-case spec v0.3; the middleware ABI contract the payloads build
against is pinned in `docs/middleware-pin.md`.

## Functional Requirements (FR)

### FR-003: Component Definition (kept, recast)
The system SHALL allow users to define systems of components — their
ports, parameters, connections, and (where applicable) state machines —
in a TOML model file. Implemented by `aluda-model`
(`parse_with_diags`), with spanned diagnostics for unknown keys,
dangling connections, identifier-contract violations, and state-machine
defects (AL-MOD-01..06).

### FR-011: Deterministic Simulation
The system SHALL simulate a model deterministically: RK4 1 ms plant,
ZOH 10 ms controller, libm-only math, FNV-1a digests; two runs are
bit-identical and the reference scenarios round-trip the normative spec
goldens in `golden/robot.toml` (AL-SIM-01..07).

### FR-012: WASM Payload Generation
The system SHALL generate reproducible `payload.wasm` images (plus
`binding.bin` and `manifest.json`) from the model via
`aluda_lower::payload_gen` + `aluda-codegen-wasm`, built on the
`no_std` shared controller `aluda-robot-core` (AL-GEN-01..03). This is
the successor deliverable to the retired C++ codegen (RL-009).

### FR-013: Determinism Ladder (C1 → C3 → C5)
The system SHALL demonstrate payload correctness up the determinism
ladder from one scenario source and one golden file:
* **Rung C1 (sim):** the reference kernel matches the spec goldens
  (AL-SIM-*).
* **Rung C3 (SIL):** `aluda-sil` runs the real payload images lock-step
  under `wasm-host`, bit-identical to the host reference per tick, with
  the RL-019 fuel budget enforced (AL-SIL-01..06).
* **Rung C5 (HIL):** `aluda-hil` signs and deploys the image through
  `mwctl` onto a real `mw-posix-node` and closes the loop over a serial
  link at wall-clock Ts = 10 ms, within the §7.5 HIL tolerances, with
  an HIL-12 evidence record per run (AL-HIL-01..02).

### FR-014: State-Machine Modeling
The system SHALL support declarative state machines in the model,
lowered to `state_table::Machine` so the middleware crate's
`check()`/`step()` semantics are the reference; table issues mirror as
spanned diagnostics, and the ported thermostat dispatch matches the
Python-era reference tables captured in `docs/python-parity.md`
(AL-MOD-05..06, AL-TRC-02).

### FR-015: Editor Application
The system SHALL provide an editor app (`aluda-app`, eframe/egui,
native + wasm32) that loads a model, shows spanned diagnostics, and
runs the reference scenarios with visible metrics (AL-APP-01..03).

## Non-Functional Requirements (NFR)

### NFR-002: Automation and Repeatability (kept)
The entire pipeline from model to deployable payload SHALL be fully
automated and repeatable; payload builds are byte-for-byte reproducible
(AL-GEN-03).

### NFR-003: Low-Jitter Execution (kept, recast)
Generated payloads SHALL be suitable for low-jitter execution: the
shared controller is `no_std` with no dynamic allocation, loops are
bounded, and per-call WASM fuel stays within the RL-019 budget
(AL-SIL-06).

### NFR-004: Traceability
Every requirement SHALL name an existing test; the CI guard fails
otherwise (AL-TRC-01).

## Retired Requirements (Python/C++ stack, per RL-006 / RL-009)

C/C++ code generation is a v1 non-goal (spec §0.4, RL-006 disposition):
the C++17/CMake/GTest deliverable is **retired, not ported** — the
payload target is WASM on the middleware runtime (RL-009). Accordingly:

* **FR-001** (Pydantic message definition), **FR-004** (embedded
  `python_logic`), **FR-005** (Python→C++ transpilation): retired with
  the Python frontend; models are pure declarative TOML.
* **FR-002** (C++ message generation), **FR-006** (C++ component
  codegen), **FR-007** (CMake generation), **FR-008** (GTest
  generation), **FR-009** (generated C++ compiles), **FR-010**
  (generated GTests pass): retired per RL-006; their intent is carried
  by FR-012/FR-013 and the `cargo test` gates.
* **NFR-001** (readable generated C++): retired with the C++ target;
  the generated artifact is a binary WASM payload whose correctness is
  established by the determinism ladder rather than by inspection.

The thermostat state machine — the one behavioral asset of the retired
stack — was captured normatively in `docs/python-parity.md` before
retirement and ports as `models/thermostat.toml` (FR-014).
