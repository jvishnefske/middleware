# Spec redline review — aluda rewrite, Milestone 0

| | |
|---|---|
| **Spec under review** | gist `jvishnefske/2d7ad36b1d7b46fad2114098f0229da9`, revision `68ecac1e3b6e75258ab82d01538f9d41a1e2f3c9` (2026-11-30T21:47:48Z) |
| **Frozen copies** | `docs/spec-review/spec-snapshot/model-based-engineering-spec.md` (**SPEC**, 806 lines), `docs/spec-review/spec-snapshot/robot-simulation-use-case.md` (**UC**, 398 lines) |
| **Implementation evidence** | `../middleware` at HEAD `7c085b7`; this repo (`aluda`) |
| **Audience** | Spec designer. Every entry ends with an **Ask** answerable in a sentence or a number, and a **Proposed default** we implement if unanswered — no entry blocks work. |

Anchors are `SPEC:line` / `UC:line` into the frozen snapshot copies, and `file:line` into the repos.

## Disposition status (2026-11-30, same day)

The designer answered this review the same day: capability spec **v0.2** and use-case spec **v0.3** (frozen here as `spec-snapshot/model-based-engineering-spec-v0.2.md` and `spec-snapshot/robot-simulation-use-case-v0.3.md`) disposition **all 19 redlines — every one accepted**, some with changes (full table: use-case v0.3 §9). Highlights:

- The RL-002/RL-005 proposed default is now the **normative reference method** (use-case §2.5), with goldens restated to 9 significant digits that match `golden/robot.toml`, which the spec now cites as the machine-readable copy; Annex B cross-validates three independent implementations to ~1e-14.
- New capability IDs created from this review: **ED-12** (canonical TOML model format, P0), **SIG-09** (identifier contract, P0), **CG-16** (WASM payload generation, P1, v1 scope), **SIM-15** (variable-step demoted to P2), **NFR-18** (traceability), plus spec §0.4 (v1 product scope) and the NFR-01 determinism ladder (rungs G, C1–C5, rule K).
- Changes directed back at this implementation (applied in the same commit): identifiers renamed to comply with SIG-09 (`track, kv, kw, w_r, w_l, rho_gate`), the goal became a **scenario input** (TC-1/TC-2 share one payload image — 3 images, not 4), wheel-limit golden became the integer **N_lim**, a **minimum-distance** metric was added (TC-3 verdict), and t₂cm got an exact final-crossing definition.
- RL-007: "ABI 5" was not a typo — it referred to the `serve` import, introduced in ABI 5 and part of ABI 10; now clarified in the contract-pin table (use-case §7.1).
- RL-009: upstream `atan2`/`tanh` is the plan of record, logged as middleware backlog **GAP-12**; direct emission stays a permitted fallback. Middleware's duplicate MS10 id is logged as **GAP-11**.

Anchors below refer to the original frozen v0.1 snapshots (`model-based-engineering-spec.md`, `robot-simulation-use-case.md` in `spec-snapshot/`), which are kept unchanged so this review stays readable.

## Index

| RL | Spec anchor | Tier | Category | Severity | Gates |
|----|-------------|------|----------|----------|-------|
| [RL-001](#rl-001) | UC:330, UC:379 | HIL-10, GAP-05 | Gap | Minor | M5 |
| [RL-002](#rl-002) | UC:121–127, UC:165–172 | §2.5, §4.1 | Ambiguity | **Blocker** | M1 |
| [RL-003](#rl-003) | SPEC:699, UC:357 | NFR-01 | Ambiguity | Major | M3 |
| [RL-004](#rl-004) | SPEC:410, UC:168–170 | SIM-09 | Contradiction | Major | M3, M5 |
| [RL-005](#rl-005) | SPEC:402, UC:124 | SIM-01 | Contradiction | Major | M1 |
| [RL-006](#rl-006) | SPEC:583–584, UC:262 | CG-01/02 | Evidence-mismatch | Major | M2 |
| [RL-007](#rl-007) | UC:8, UC:256, UC:311 | §0, §7.1 | Evidence-mismatch | Major | M2 |
| [RL-008](#rl-008) | SPEC:16, SPEC:739, UC:30 | §9 open decision 2 | Gap | Major | M1 |
| [RL-009](#rl-009) | UC:93–95, UC:213 | UC-R06 | Infeasibility | **Blocker** | M2 |
| [RL-010](#rl-010) | UC:208–209, UC:225 | UC-R01/02, ARCH-08 | Ambiguity | Major | M2 |
| [RL-011](#rl-011) | SPEC:405, UC:175, UC:315, UC:364 | SIM-04 vs TGT-14/SAFE-02 | Contradiction | Major | M5 |
| [RL-012](#rl-012) | UC:181, UC:191, UC:194 | TC-3 | Ambiguity | Major | M1, M3, M5 |
| [RL-013](#rl-013) | UC:238 vs UC:154; UC:305 | E3, TGT-04 | Ambiguity | Minor | M2, M5 |
| [RL-014](#rl-014) | SPEC:705, UC:332 | NFR-07 | Gap | Major | M0, all |
| [RL-015](#rl-015) | UC:93, UC:76, UC:171 | §2.3 | Ambiguity | Minor | M1 |
| [RL-016](#rl-016) | UC:170, UC:184 | §4.1 | Ambiguity | Major | M1 |
| [RL-017](#rl-017) | UC:326, UC:337, UC:352–355 | HIL-06, §7.5 | Ambiguity | Major | M3 |
| [RL-018](#rl-018) | SPEC:83–746, UC:157 | whole SPEC vs UC §3 | Ambiguity | Major | all |
| [RL-019](#rl-019) | UC:307 | TGT-06 | Gap | Minor | M3 |

---

<a name="rl-001"></a>
## RL-001 — The only "sensors" anywhere are undefined HIL stimulus
Anchor: UC:330 (HIL-10), UC:328 (HIL-08), UC:379 (GAP-05)     Category: Gap
Severity: Minor (gates M5 electrical-HIL only)
Evidence: Neither document models a sensor. The plant feeds true state straight to the controller (UC:84 "no wheel slip, and wheels track their commanded speed exactly"; UC:56 `R -->|"x, y, theta"| C`). A repo-wide search of both files for sensor/IR/lidar/ultrasonic/encoder-as-model turns up nothing on the modeling side. Yet HIL-10 (UC:330) requires an I/O emulator that "synthesizes wheel-encoder pulses and **sensor signals** from the plant state", HIL-08 (UC:328) injects "a sensor stuck, noisy or offset", and GAP-05 (UC:379) notes the ABI has no quadrature-counter input.
Ask: For electrical HIL, which sensor set must be synthesized (just the two wheel encoders? anything else?), and with what noise/seed semantics so HIL-08 fault injection is reproducible (NFR-01)?
Proposed default: Odometry only. Electrical HIL synthesizes two quadrature encoder channels from plant wheel speeds; HIL-08 sensor faults apply to those; noise uses a seeded LCG matching the SIL engine's precedent (middleware `web/src/mwctl/sil.ts:55-56`). No other sensor exists until the spec defines one.

<a name="rl-002"></a>
## RL-002 — Golden values hinge on an output-sample grid the spec never defines
Anchor: UC:121–127 (§2.5), UC:165–172 (§4.1), UC:179–182 (§4.2)     Category: Ambiguity
Severity: **Blocker** (gates M1 — every golden number flows through this)
Evidence: §2.5 does name a solver — "Variable-step, explicit Runge–Kutta 4(5) (Dormand–Prince class)", rtol 1e-3, max step 0.01 s, "Output samples (reference run): 1,507" (UC:121–127) — but every acceptance metric is then defined over "output samples": t₂cm is the "First **output time** at which the distance to the goal is below 0.02 m" (UC:168), path length is summed "between consecutive **output samples**" (UC:169), wheel-limit time is "summed over **output sample intervals**" (UC:170). The output grid of a variable-step run is not reproducible from the stated settings: no absolute tolerance, no minimum step, no refine/output-times policy, and 1,507 is a count, not a grid. A clean-room implementation cannot land on the same 1,507 sample times, so path length and wheel-limit time are not well-defined targets even at infinite solver accuracy. UC:192's escape hatch "(or equivalent accuracy)" concedes the solver but not the metric grid.
Ask: Define the metric grid and crossing rule: (a) fixed output grid (which dt?) or solver steps? (b) is t₂cm the first sample below 2 cm, or an interpolated crossing, and must it stay below? (c) path length by polyline over which grid?
Proposed default (implemented in `crates/aluda-sim`, committed as provisional goldens in `golden/robot.toml`): fixed-step RK4 plant at dt = 1 ms; controller zero-order-hold at 10 ms (= the deployment tick, UC:288, middleware `src/wasm_abi.rs:244` MIN_TICK_MS = 10); metrics on the 1 ms plant grid; t₂cm by linear interpolation of the first crossing that stays below 2 cm to t_end; path length as the polyline sum over 1 ms states; wheel-limit time accumulated per saturated 10 ms controller hold. Validated against the §7.5 Ts = 10 ms rows (UC:341–346) under the §4.3 tolerances. A designer answer changes golden data, not code.

<a name="rl-003"></a>
## RL-003 — "Bit-identical" (NFR-01) has no stated scope across machines, runtimes, or tiers
Anchor: SPEC:699 (NFR-01), SPEC:711 (NFR-13), UC:357     Category: Ambiguity
Severity: Major (gates M3 exit criteria)
Evidence: NFR-01 requires "the same inputs, settings, and tool version produce bit-identical results" (SPEC:699) — silent on machine, OS, CPU, and execution backend. NFR-13 asks only for "consistent behavior" across platforms (SPEC:711). The use case then voluntarily narrows it: "Tighter bit-level agreement is expected only between the tool's own SIL and PIL of the same payload" (UC:357), with payloads possibly computing in f32 while the reference used f64. The deployment side has three executors (wasmi, wasm-micro interpreter, and an HDL reference: middleware `wasm-host/Cargo.toml` features, `wasm-hdl-ref/`), which cannot all be bit-identical for transcendentals unless kernels are pinned.
Ask: Confirm the tier ladder: (1) bit-identical for the same simulation re-run on any supported host OS/CPU, (2) bit-identical between host sim and wasm32 build of the same kernel, (3) bit-identical between SIL and PIL of the same payload, (4) tolerance-based (per §7.5 tables) everywhere else. Yes/no per rung.
Proposed default: Exactly that ladder. `aluda-sim` uses `libm` exclusively so rungs 1–2 hold by construction (CI compares native-vs-wasm32 trace digests); rung 3 follows middleware's own convention (payload-vs-reference bit-equality, `tools/wire-core/tests/model.rs:350` ex6); rung 4 uses UC:354–355.

<a name="rl-004"></a>
## RL-004 — Metrics need full-rate traces; the target link cannot carry them and decimation has no policy
Anchor: SPEC:410 (SIM-09), UC:168–170, UC:148     Category: Contradiction
Severity: Major (gates M3 SIL, M5 HIL)
Evidence: SIM-09 lists "streaming, decimation" with no default or accuracy bound (SPEC:410 — the only mention of decimation in either file). The §4.1 metrics are grid-sums (UC:169–170), so any decimation of the evaluated trace changes path length and wheel-limit time by more than the ±0.005 m / ±0.03 s tolerances allow. On target, MAX_MESSAGE is 512 bytes (`src/wasm_abi.rs:233`) on a 10 ms tick, and the middleware SIL trace store already decimates at a cap (`web/src/mwctl/sil.ts:159,218`) — full-rate on-target logging of six f64 signals is feasible only as a deliberate design, and nothing says logs are full-rate by default.
Ask: May acceptance metrics always be computed host-side (plant lives on the host in SIL and plant-on-host HIL), with on-target logging explicitly best-effort/decimated and never used for §4 verdicts?
Proposed default: Yes. `aluda-sim`'s Recorder keeps full-rate traces for metrics; display decimates, metrics never do. HIL verdicts (HIL-06) computed from host-side plant traces; target traces are diagnostic only.

<a name="rl-005"></a>
## RL-005 — Variable-step-generated goldens vs a fixed-step platform
Anchor: SPEC:402 (SIM-01, P0), UC:124, UC:322 (HIL-02)     Category: Contradiction
Severity: Major (gates M1)
Evidence: SIM-01 puts variable-step solvers in P0 (SPEC:402) and the reference run that produced the §4.2 goldens *is* variable-step (UC:124). But everything downstream is fixed-period: payload ticks are fixed (UC:256), HIL-02 demands "a fixed step no longer than the controller period, locked to wall-clock" (UC:322), wire-core compiles fixed-period graphs, and NFR-01 reproducibility (RL-002) is only cheap with a fixed grid. Holding variable-step to P0 forces the acceptance spine to carry two solver families from day one.
Ask: Re-tier: fixed-step P0 (acceptance spine, codegen, HIL), variable-step P2 (host-side exploration only), and re-baseline the §4.2 golden table on a stated fixed-step reference (§7.5 already is one at Ts = 10 ms). Agreed?
Proposed default: That re-tiering. M1 ships fixed-step only; the §7.5 Ts = 10 ms rows are treated as the normative goldens; the §4.2 continuous rows become informative.

<a name="rl-006"></a>
## RL-006 — The actual codegen target (WASM payload) has no capability ID
Anchor: SPEC:583–597 (§5.6), UC:262, UC:155, UC:306 (TGT-05)     Category: Evidence-mismatch
Severity: Major (gates M2)
Evidence: "WASM"/"WebAssembly" appears zero times in the capability spec. The use case redefines the product's codegen in prose: "**'embedded code generation' means generating a middleware payload**" (UC:262) and specifies it properly in TGT-05 (UC:306: wasm module ≤ target ABI, exports `init`/`tick`, bounded per-tick execution, deterministic, traceable to blocks) — but the workflow table and E6 still cite CG-01/CG-02 (UC:155, UC:241), which are *C/C++* generation at P2 (SPEC:583–584). So the P0-critical generator this product actually needs is tiered P2 under a mismatched language.
Ask: Add a capability ID (e.g. CG-16 "WASM payload generation", wording of TGT-05) at P0/P1 for this product, and explicitly defer CG-01/02 C/C++ parity to P2. Confirm?
Proposed default: Implemented as if confirmed: `aluda-lower` → wire-core → ABI-10 payload is the only M2–M5 codegen path; C++ generation (the Python aluda's path) retires at M6 with no Rust replacement until re-tiered.

<a name="rl-007"></a>
## RL-007 — The middleware pin is a nix-only commit, and the doc cites two ABI numbers
Anchor: UC:8, UC:395 (R4), UC:256 vs UC:311     Category: Evidence-mismatch
Severity: Major (gates M2)
Evidence: The pinned commit `98f9ef2` (UC:8) is "nix: the posix-node module opens its own LAN side (openFirewall)" — it touches `nix/posix-node.nix`, `nix/robot-pi.nix`, `nix/x86-base.nix`, `CHANGELOG.md` and nothing else; it is an arbitrary tree snapshot, not an interface definition. Middleware HEAD is already `7c085b7`. Meanwhile UC:256 states "the ABI, version 10" (matches `src/wasm_abi.rs:217` `ABI_VERSION: u16 = 10`) but TGT-10's basis column says "serve (ABI 5)" (UC:311).
Ask: Replace the commit pin with a contract pin: "payload ABI version 10 + `mw.channels` section version 1 semantics", and state the upgrade policy (what happens to signed payloads and golden records when ABI 11 lands). Also: is "ABI 5" at UC:311 a typo or a distinct serve-protocol version?
Proposed default: `docs/middleware-pin.md` in this repo pins ABI 10 + `mw.channels` v1 (`src/wasm_abi/channels.rs:59-81`), builds against middleware HEAD, and requires a full SIL/HIL golden re-run on any ABI bump. UC:311 treated as a typo for the serve sub-protocol, ignored.

<a name="rl-008"></a>
## RL-008 — No canonical model file format is specified anywhere
Anchor: SPEC:16, SPEC:739 (open decision 2), UC:30, UC:146     Category: Gap
Severity: Major (gates M1)
Evidence: The spec declares file formats out of scope (SPEC:16 "file-format internals … are out of scope"), lists format compatibility as open decision 2 (SPEC:739), and the use case deliberately withholds the reference tool's format (UC:30). The only persistence requirement is "Basic persistence" (UC:146) — not even a spec ID. Three candidate formats exist in the codebases today: aluda's Python TOML (`aluda_system_model.toml`), wire-core's graph JSON (`tools/wire-core/src/graph.rs`), and the SIL plant JSON.
Ask: Bless one *authoring* format. We propose: versioned aluda TOML (human-authored, SCM-diffable per NFR-08) that *lowers to* wire-core graph JSON as a build artifact, never authored by hand. Objections?
Proposed default: That split, already implemented: `crates/aluda-model` parses `schema_version = 1` TOML with spanned diagnostics (`models/robot.toml` is the robot use case in it); wire-core JSON is an artifact of `aluda build`.

<a name="rl-009"></a>
## RL-009 — The controller's math does not exist in the payload expression language
Anchor: UC:93–95 (§2.3), UC:213 (UC-R06)     Category: Infeasibility
Severity: **Blocker** (gates M2 — the deployable controller itself)
Evidence: The control law needs `atan2` twice, `tanh`, `hypot`, `sin`, `cos`, `clamp` (UC:92–100); UC-R06 names "hypot, atan2, tanh, sin, and cos" as the required function set (UC:213 — note it omits `clamp` and the wrap operation). wire-core's user-facing function set is `Sqrt, Abs, Sin, Cos, Sq, Min, Max` only (`tools/wire-core/src/expr.rs:47-62`), and the crate doc *explicitly* excludes extensions: "There is no `atan2` or `exp`: a function is only offered when the payload and the reference compute it with the very same operations" (`expr.rs:15-17`). `clamp` composes from min/max and `hypot` from `sqrt(sq(a)+sq(b))` (different overflow behavior than libm's `hypot` — acceptable at robot magnitudes), but `atan2` and `tanh` require new kernels. Middleware's bar for adding them is high by design: a shared fdlibm-style kernel evaluated identically in `real.rs` (reference) and the compiled payload (as done for sin/cos, `real.rs:460-499`), bit-equality tests in the style of ex6 (`tests/model.rs:350`), plus `Expr::diff` rules (`expr.rs:586-624`) since the model layer takes symbolic gradients (tanh′ = 1 − tanh²; atan2 partials are rational).
Ask: Two-part: (a) will upstream middleware accept an `Op::Atan2`/`Op::Tanh` PR meeting that bar (we write it)? (b) If not or not soon, may the tool emit this controller as a direct ABI-10 wasm module outside the expression model (losing wire-core's checked-plan guarantees but keeping the signed-deployment path)?
Proposed default: Pursue (a) as the plan of record at M2; `crates/aluda-codegen-wasm` exists as the (b) fallback, validated against wasm-host conformance tests. Either way the reference numerics are `libm`'s, so goldens do not depend on the answer.

<a name="rl-010"></a>
## RL-010 — Signal-name preservation meets a 24-byte `a-z0-9_` channel namespace
Anchor: UC:208–210 (UC-R01..03), UC:225 (ARCH-08)     Category: Ambiguity
Severity: Major (gates M2)
Evidence: The spec demands names survive restructuring and boundaries (UC:208–209, ARCH-08 at UC:225) but never defines a legal character set, length, case rule, or collision policy. The deployed namespace is strict: `mw.channels` names are 1–24 bytes of `a-z`, `0-9`, `_` (`src/wasm_abi/channels.rs:69` MAX_NAME = 24; charset check `channels.rs:301-302`), at most 16 channels per payload (`channels.rs:67`). A model signal named `Wheel speed (R)` or a 30-char dotted path cannot land in a signed payload unchanged, and ARCH-08 gives no renaming rule to make the mangling deterministic.
Ask: Confirm the naming contract: model signal names SHOULD already match `[a-z0-9_]{1,24}`; the tool errors (not mangles) on violation for any signal that becomes a channel; collisions after component flattening are errors, not auto-suffixed. Or specify the mangling you want.
Proposed default: That contract. `aluda check` emits spanned diagnostics (`duplicate signal name` is already an error in `crates/aluda-model`); the robot model's six signals (`x, y, theta, wL_cmd, wR_cmd, rho`) all comply.

<a name="rl-011"></a>
## RL-011 — Per-run parameter overrides vs signed, hash-pinned payloads
Anchor: SPEC:405 (SIM-04), UC:175, UC:310 (TGT-09), UC:315 (TGT-14), UC:364 (SAFE-02), UC:382 (GAP-08)     Category: Contradiction
Severity: Major (gates M5 — decides what "same artifact at every tier" means)
Evidence: TC-2/3/4 are *defined* as per-run overrides of `xg, yg, wmax, Kw` (UC:175) — parameters that live inside the controller, i.e. inside the payload. TGT-14 requires the deployed image be bit-identical to the reviewed build with its SHA-256 in every test record (UC:315); TGT-09's whole point is "same image hash, different wiring" (UC:310). An override therefore either (i) regenerates and re-signs a different payload per scenario — four hashes, breaking TGT-09's single-image story — or (ii) travels a runtime parameter channel, which UC itself lists as nonexistent (GAP-08, UC:382) and which SAFE-02 constrains (UC:364). Nothing says which.
Ask: For the §4 acceptance runs on target: one payload per scenario (re-sign, record four hashes), or one payload + a parameter-write protocol (then GAP-08 must be specified: declaration, ranges, logging, signing)? Pick one for v1.
Proposed default: (i) for v1 — `aluda build` bakes overrides per scenario and records each hash; SIL (M3) does the same so SIL and HIL stay structurally identical. GAP-08 revisited when middleware grows the protocol.

<a name="rl-012"></a>
## RL-012 — "Reproducibly fails" (TC-3) is under-constrained
Anchor: UC:181, UC:191, UC:194, UC:345     Category: Ambiguity
Severity: Major (gates M1 goldens, M3/M5 verdicts)
Evidence: TC-3's pass row (UC:191) gives tolerances only for final error (0.473 ± 0.02 m) and final heading (−0.229 ± **0.02** rad — looser than the ±0.01 rad of the other TCs, presumably intentional but unstated) and omits t₂cm/path/wheel-limit tolerances entirely; the golden row (UC:181) nevertheless states path 2.730 m and limit 15.00 s. "Never gets within 2 cm" has no robustness rule: a single 1 ms sample dipping to 0.0199 m on some tier would flip "never" to a number. And must TC-3 fail *identically* (same path length, same final pose) at SIL/PIL/HIL, or merely fail?
Ask: Confirm: (a) TC-3 verdicts use only UC:191's three criteria (never-below-2cm over the whole run, limit ≥ 14.9 s, final error band) at every tier; path/heading/limit goldens are informative; (b) the ±0.02 rad heading band is intentional.
Proposed default: Exactly (a)+(b), implemented as `tc3_wmax4_fails_to_converge` in `crates/aluda-sim` and reused as the SIL/HIL verdict.

<a name="rl-013"></a>
## RL-013 — "100 Hz" is stated as an achievement but is actually the platform ceiling
Anchor: UC:238 (E3) vs UC:154 (step 18); UC:305 (TGT-04), UC:333 (HIL-13)     Category: Ambiguity
Severity: Minor (gates M2 codegen checks, M5 HIL budget)
Evidence: E3 says "fixed 100 Hz sample rate … (**done**)" (UC:238) while the runs behind it are 10/20/50 ms (UC:154, §7.5) — 100/50/20 Hz; 100 Hz equals the platform *minimum* tick exactly (MIN_TICK_MS = 10, `src/wasm_abi.rs:244`; UC:256 "10 ms or longer"), so no faster controller can ever deploy. HIL-13 separately caps per-tick compute at 50 % of the period (UC:333) and each tick runs on a 1 M fuel budget (`src/wasm_abi.rs:241`), but no requirement ties the model's declared rate to these two budgets at check time (TGT-04 lists the tick floor but not fuel).
Ask: Confirm 100 Hz is the hard deployed ceiling for v1 (model check rejects faster rates rather than silently holding), and that TGT-04's pre-codegen check should also estimate fuel-per-tick against FUEL_PER_CALL.
Proposed default: Yes to both: `aluda check` errors on controller rate > 100 Hz for deployable models; fuel estimation lands with M3 SIL (see RL-019).

<a name="rl-014"></a>
## RL-014 — ISO 26262 readiness (NFR-07) has no concrete traceability convention
Anchor: SPEC:705 (NFR-07), SPEC:613 (VV-09), SPEC:656 (CERT-01), UC:332 (HIL-12)     Category: Gap
Severity: Major (gates M0 and every milestone's evidence)
Evidence: NFR-07 demands tool-qualification readiness (SPEC:705) and HIL-12 demands per-run evidence records (UC:332), but neither document names a requirement-ID ↔ test convention the tool's own development must follow — and the Python aluda's entire ISO 26262 story today is one placeholder (`tests/` contains an `assert True` safety test). Middleware already demonstrates the convention this platform expects: checklist lines `- [x] D1 … — wasm_abi::tests::import_table_is_unique_and_searchable` (`../middleware/design.md:5168-5174`). Caution from the same file: requirement IDs must be unique — middleware's `MS10` is currently two different requirements (`design.md:5150` hardware multi-rate vs `design.md:1392` Zenoh client), exactly the failure a convention must prevent.
Ask: Bless the convention: gist IDs (AREA-NN / NFR-nn / UC-Rnn / TGT-nn / HIL-nn) ↔ RL-nnn (this file) ↔ AL-AREA-nn (this repo's `design-rust.md`) ↔ a named test, with a CI guard asserting every AL id's test exists. Any preferred ID grammar changes?
Proposed default: Implemented now: `design-rust.md` at repo root in middleware's line grammar; CI test `trace_every_requirement_has_a_test` (crates/aluda-cli) replaces the `assert True` placeholder.

<a name="rl-015"></a>
## RL-015 — Angle-wrap convention: the stated interval and the stated formula disagree at the boundary
Anchor: UC:93, UC:76, UC:171     Category: Ambiguity
Severity: Minor (gates M1 — affects goldens only at exact-π edge cases)
Evidence: UC:93 declares the heading error "wrapped to (−π, π]" but defines it as `alpha = atan2(sin(beta − theta), cos(beta − theta))` — and `atan2`'s range is the closed [−π, π] with the sign at ±π left to the implementation; no tie-break is stated. The wrap operation also isn't in UC-R06's required-function list (UC:213). θ itself is deliberately *not* wrapped (UC:76, UC:171 — hence TC-2's golden heading 3.9070 rad). Note the companion question the plan raised — clamp-vs-rescale wheel saturation — **is answered** by the spec: per-wheel independent clamp, plant recomputes from clamped speeds (UC:99–100, UC:85–86); no redline needed there.
Ask: Confirm the formula is normative (alpha := atan2(sin Δ, cos Δ), whatever the ±π sign of the implementation's atan2), and the "(−π, π]" prose is informal.
Proposed default: The formula is normative; `crates/aluda-sim` implements it verbatim with `libm::atan2` and documents the edge.

<a name="rl-016"></a>
## RL-016 — Wheel-limit time measures post-clamp *proximity* on an undefined grid
Anchor: UC:170, UC:184     Category: Ambiguity
Severity: Major (gates M1 — a golden metric)
Evidence: UC:170 defines wheel-limit time as time "during which |wR| or |wL| is within 1e-3 rad/s of wmax, summed over output sample intervals" — i.e. a proximity test on the *clamped* signals over the RL-002 grid, which (a) also counts unclamped commands that naturally pass within 1e-3 of the limit, and (b) inherits the undefined output grid. The saturation mechanism itself is crisp (UC:99–100), so the natural definition is "the clamp was active". TC-1's signal checks (UC:184: peak |wR| = 10.00 but peak |wL| = 12.00) confirm one-sided saturation episodes matter.
Ask: May the metric be "clamp active": total time |w_pre-clamp| ≥ wmax for either wheel, accumulated over controller hold intervals (10 ms each at Ts = 10 ms)?
Proposed default: Yes — that definition is implemented and documented in `crates/aluda-sim`; at the committed goldens it agrees with the proximity definition to within the stated ±0.03 s.

<a name="rl-017"></a>
## RL-017 — The "SIL reference" is not SIL output, and model-vs-SIL has no tolerance row
Anchor: UC:326 (HIL-06), UC:337, UC:350–357     Category: Ambiguity
Severity: Major (gates M3 exit)
Evidence: HIL-06 judges HIL "with the sampled-controller **SIL reference** at the same rate (§7.5)" (UC:326), but §7.5's own preamble says those numbers "come from the reference session's per-run overrides" (UC:337) — i.e. from the reference *tool's model simulation*, not from running a payload under the device runtime. And the tolerance table (UC:352–355) has rows only for PIL and HIL; there is no stated acceptance bound between model simulation and SIL, the very first equivalence the tool must prove (CG-13, SPEC:595).
Ask: Define the model-vs-SIL criterion. We propose: the payload executed in-process under the device runtime (wasm-host) must match the tool's own sim-kernel controller **bit-exactly per tick** (both f64, same kernels), making §7.5 regenerable from either side; PIL/HIL tolerances then apply downstream as written.
Proposed default: That criterion, as M3's named test `sil_tc1_payload_equals_reference` (payload-in-the-loop vs `aluda-sim` reference, bit-exact per tick).

<a name="rl-018"></a>
## RL-018 — Product scope: the capability catalog vs the use-case minimum
Anchor: SPEC:83–746 (Parts A–D, ~200 IDs), UC:157     Category: Ambiguity
Severity: Major (gates everything — it is the definition of done)
Evidence: The capability spec is a full MATLAB+Simulink-class catalog (language, data types, graphics, app builder, parallel, physical modeling, …). The use case names a far smaller cut: "Minimum scope: Phase 0 + Phase 1, plus DD-01, SIG-02, SIM-04, SIM-06" (UC:157), and §8's phasing is explicitly "a suggestion for discussion" (SPEC:28, 721). The aluda rewrite (this repo) targets the use-case spine: model schema, fixed-step sim, payload codegen, SIL/HIL, egui app. Nothing in either doc says which catalog areas are *non-goals* for this product, so any Part-A capability (e.g. LANG-01 array language, GFX catalog, APP designer) could be claimed in scope.
Ask: Confirm the v1 product scope is UC:157's minimum (robot use case end-to-end at sim/SIL/HIL tiers) and that Part A (numerical environment), §5.2–§5.5, and Part D are explicit non-goals until re-prioritized.
Proposed default: That scope. Milestones M1–M6 in the implementation plan map only to UC §3 steps, TGT/HIL requirements, and the NFRs they pull in.

<a name="rl-019"></a>
## RL-019 — Pre-upload per-tick cost estimate: proposing fuel as the metric
Anchor: UC:307 (TGT-06), UC:333 (HIL-13)     Category: Gap
Severity: Minor (gates M3 nicety)
Evidence: TGT-06 requires "a per-tick cost estimate" before upload and its status column already admits "Partial: no cost budget check" (UC:307). The platform has a natural unit: every payload call is fuel-metered (`src/wasm_abi.rs:241` FUEL_PER_CALL = 1 M; `wasm-host/src/lib.rs:876-899` records per-call fuel into FuelStats), but no requirement names fuel as the estimate, nor a conversion to HIL-13's "50 % of period" wall-clock rule (UC:333).
Ask: Accept "max fuel per tick over a SIL scenario run, reported against FUEL_PER_CALL" as the TGT-06 cost estimate for v1, with the wall-clock budget check deferred to on-target measurement (HIL-13)?
Proposed default: Yes — `aluda batch` under payload-sim reports max/mean fuel per tick from wasm-host FuelStats at M3.

---

## Resolution of the question list from the implementation plan

Two seeded questions dissolved on evidence and are recorded here rather than as redlines: wheel saturation semantics are fully specified (per-wheel clamp — see RL-015 note), and the spec *does* name its solver — the gap is the metric grid, not the solver family (RL-002). One seeded claim was corrected: the capability spec does not promise an IR sensor model anywhere (RL-001 now covers the sensor gap that actually exists, in HIL-10/GAP-05).

**Blockers gating milestone exits:** RL-002 (M1 goldens), RL-009 (M2 deployable controller). Both carry defaults, so implementation proceeds; designer answers change data or upstream-PR strategy, not architecture.

## Appendix: empirical validation of the RL-002 default

The RL-002 reference (fixed-step RK4 plant at 1 ms, ZOH controller at 10 ms, libm kernels — implemented in `crates/aluda-sim`, goldens in `golden/robot.toml`) reproduces the spec's §7.5 sampled-controller rows at Ts = 10 ms (UC:341–346) almost exactly, and the §4.2 continuous rows within every §4.3 tolerance:

| TC | metric set vs §7.5 @10 ms | worst delta |
|----|---------------------------|-------------|
| TC-1 | 0.0000858 m, 8.2134 s, 2.54268 m, 0.69 s, 0.56695 rad | t₂cm −0.007 s |
| TC-2 | 0.0000406 m, 7.2812 s, 1.93245 m, 1.22 s, 3.90415 rad | t₂cm −0.009 s |
| TC-3 | 0.47345 m, never, 2.73007 m, 15.00 s, −0.22871 rad | ≤ 0.0001 across the board |
| TC-4 | 0.001287 m, 8.3223 s, 2.63849 m, 0.45 s, 0.07057 rad | t₂cm −0.008 s |

TC-3 agreeing to four decimal places is strong evidence the proposed default *is* (numerically) the reference method for the sampled runs. The remaining t₂cm deltas (≤ 0.01 s, tolerance ±0.05 s) are consistent with the grid/crossing ambiguity RL-002 asks about.
