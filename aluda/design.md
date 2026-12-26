# Aluda Design

Architecture of the Aluda model-based development system: a Rust
workspace that turns declarative TOML models into deterministic
simulations and signed WASM payloads for the `../middleware` runtime,
and proves the two equivalent up a determinism ladder.

Document map: **requirements** live in `REQUIREMENTS.md`;
**requirement→test traceability** in `design-rust.md` (enforced by the
`trace_every_requirement_has_a_test` CI guard); **milestone history and
backlog** in `TODO.md`; the **middleware ABI contract** in
`docs/middleware-pin.md`; the **retired Python stack's normative
capture** in `docs/python-parity.md`; **external review dispositions**
in `docs/pdr-dispositions.md`; the **agent workflows** that encode this
repo's build and verification conventions in `.claude/workflows/`
(`aluda-feature` for an increment, `aluda-gate` for the pre-push sweep).
This file describes how the system is built and why.

## System overview

```
model.toml ──► aluda-model ──► aluda-ir ──┬─► aluda-sim ──────────► metrics/goldens (rung C1)
 (spanned       (parse +       (named     │    (RK4 1 ms plant,
  diags)        check)         signals)   │     ZOH 10 ms ctrl)
                                          │
                     aluda-robot-core ◄───┘  shared no_std controller
                           │                 (same f64 source both sides)
                           ▼
        aluda-lower::payload_gen ──► aluda-codegen-wasm ──► payload.wasm + binding.bin
             (generate crate)          (locked, reproducible    + manifest.json
                                        wasm32 build)                │
                                                                     ▼
            aluda-sil (rung C3: lock-step, bit-identical) ◄── wasm-host
            aluda-hil (rung C5: posix-node over PTY,      ◄── mwctl signed deploy
                       §7.5 tolerances, HIL-12 evidence)
                                          ▲
            aluda-app (egui editor: diags, scenarios, verdicts, per-unit scope)
```

## Crates

| Crate | Role |
| --- | --- |
| `aluda-model` | TOML schema v1 parser: components, ports (with optional units), params (verbose unit-carrying or compact table form), `[[connections]]`, scenarios, optional per-component `state_machine`. Every problem is a spanned `Diag`; state-machine depth checks come from lowering to `state_table::Machine` and mirroring `check()` issues as `SM-*` diags. |
| `aluda-ir` | Lowered graph: stable `SignalId`/`BlockId`, source signal names and units preserved (`SignalInfo.unit`). |
| `aluda-sim` | Deterministic kernel: fixed-step RK4 1 ms plant, ZOH 10 ms controller at `t_k = k·Ts`, libm-only math, integer-step time, insertion-ordered traces, FNV-1a digests. `robot` module implements the normative §2.5 method; `sm` module executes state machines via `state_table::step()` (never a re-implemented transition loop). |
| `aluda-robot-core` | `#![no_std]` shared controller: `controller_step(pose, goal, &CtrlParams)`, body moved verbatim from the sim. The single source of truth both the simulator and the payload compile — rung C3 bit-identity holds **by construction**, not by tolerance. |
| `aluda-lower` | `payload_gen`: emits a detached `no_std` cdylib crate per parameter set (channels `pose`/`goal`/`wheels` as raw-bytes f64 LE; message-driven, no `set_tick`; RL-011 zero-before-goal; params baked as exact `f64::from_bits` patterns). The generic wire-core expression route (`lower()`) is unblocked upstream (middleware#44) but not yet implemented — see backlog. |
| `aluda-codegen-wasm` | Build driver: locked build from a committed `Cargo.lock` template, payloads release recipe (opt-level="z", lto, panic=abort, fixed 64 KiB memory), multi-root `--remap-path-prefix` + vendored `scripts/rustc-stable-metadata.sh` → **byte-identical builds across directories**; emits `payload.wasm` + `binding.bin` + `manifest.json` (sha256s, rustc, channel→key map, param bit patterns). |
| `aluda-sil` | Rung C3 harness: real image under `wasm-host`, goal once then lock-step pose→wheels per tick, `to_bits` equality vs the host reference from k = 0 (first divergence latched with k, t, wheel, both bit patterns), RL-019 fuel budget (error > 1 M, warn > 500 k per call). Shares the one scenario engine (`run_scenario_with`) with the pure sim. |
| `aluda-hil` | Rung C5 rig: socat PTY pair, `mw-posix-node` + zenohd, signed operator flow via `mwctl --port` (key new → trust claim → bind → upload `--key --start`), host plant loop publishing pose at wall-clock Ts ≥ 10 ms and holding the payload's own wheels bytes (ZOH; no host controller anywhere), verdicts vs `golden/robot.toml` at the §7.5 C5 tolerances, HIL-04 latency/jitter stats, HIL-12 evidence JSON. |
| `aluda-app` | eframe/egui editor (native + wasm32/trunk): model tree over the IR, live-reparsing TOML editor, spanned Issues, Scenarios with per-row runs and **verdicts** (spec-expected failures render amber "expected fail", saturation noted), scoped status line, Scope with per-unit stacked plots (linked x) and min-max display-only decimation (SIM-09). egui_kittest drives the production UI in tests. |
| `aluda-cli` | `check` (spanned diags), `sim`, `batch [--sil]` (golden table + determinism re-run + fuel column), `sweep --name` (cell table + worst-case summary over a `[[sweeps]]` grid or seeded Monte-Carlo batch), `build -o` (the three payload image sets). Hosts the traceability guard test. |

## Design pillars

### 1. Determinism by construction, checked by bits

Every floating-point result is reproducible: libm-only transcendentals,
fixed accumulation order, integer-step time, no hash-order iteration,
no `-C target-cpu`. Equality is asserted on **bit patterns** (FNV-1a
digests over `to_bits`), never tolerances — tolerances exist only where
the spec defines them (rung C5 wall-clock HIL, §7.5).

The ladder, all from one scenario source and one golden file:

| Rung | Harness | Claim |
| --- | --- | --- |
| C1 | `aluda-sim` goldens | reference kernel reproduces the normative spec goldens |
| C3 | `aluda-sil` | payload wheels bit-equal the host reference **per tick from k = 0** |
| C5 | `aluda-hil` | signed image on a real node, closed loop over serial, metrics within §7.5 |

The C3 trick: payload and simulator link the *same* `aluda-robot-core`
source with the same pinned libm, and IEEE f64 ops are identical native
vs wasmi (Rust never contracts FMA unasked; wasm MVP has no FMA). So
bit-identity needs no numerical argument — only refactor fidelity,
which the unchanged golden digests gate.

### 2. The middleware contract is pinned, not vendored

`../middleware` is a sibling checkout; `docs/middleware-pin.md` pins the
ABI surface (ABI 10, `mw.channels` v1, fuel and tick constants) rather
than a commit. Payload-side deps are limited to `no_std` crates; deep
semantics are **reused, not re-implemented** — `state-table` executes
the state machines, `wasm-host` executes SIL, `mwctl` performs the
signed deploy. Where middleware checks exist (e.g. `state_table::check()`),
aluda lowers to the middleware type and mirrors the issues as its own
spanned diagnostics instead of duplicating the rules.

### 3. Honest tooling

The UI and harnesses must not over- or under-claim:

* Parser validity, scenario verdicts, and solver outcomes are distinct
  signals (status line: `model: …` + `runs: X pass · Y fail · Z
  expected-fail`). A spec-mandated failure (TC-3 weak motors, §4.3 /
  RL-012) is a *passing expected-fail*, never silence and never a false
  alarm.
* Plots group signals by declared unit (one axis per unit, labeled);
  decimation is display-only and metrics always come from full-rate
  data (SIM-09).
* Every bound harness reports what it dropped or skipped: SIL errors on
  zero *and* multiple publishes per tick; HIL counts stale ticks and
  fails beyond budget; fuel stats are reported per run.
* Negative paths are tested as first-class gates (TC-3 fails
  *identically*, wrong-image runs diverge at k = 0, SM defect models
  produce their mirrored diags).

### 4. Requirements are tests

Every requirement line in `design-rust.md` names a test function; the
CI guard fails if the function does not exist. Documents that stop
being true get rewritten or deleted (this file replaced the retired
Python-era MVP requirement list; `docs/python-parity.md` preserves the
retired reference normatively).

## Current plan

All rewrite milestones (M0–M6), the first external PDR response, and
the sweeps/Monte-Carlo MVP (PDR 2b: `[[sweeps]]` grid + seeded-LCG
batches, `aluda sweep`, app cell grid — `AL-SIM-08..11`, `AL-APP-08`)
are complete; `main` is the integration branch and the workspace test
suite is the only gate. Next work, in rough priority order (details and
dispositions in `TODO.md` and `docs/pdr-dispositions.md`):

1. **Generic wire-core expression lowering** — `Op::Atan2`/`Op::Tanh`
   are upstream now (middleware#44); implement `aluda_lower::lower()`
   over wire-core expression graphs for models that fit its channel
   fabric, keeping the shared-core route for f64-exact controllers.
   Requires the local `../middleware` checkout to pick up the merge.
2. **Dimensional unit algebra** (PDR 1a residue) — derived-unit
   inference beyond today's equality check.
3. **Multi-rate / cyclic scheduling** (PDR 1b residue) — topology-driven
   execution beyond the normative fixed-rate method.
4. **More targets up the same ladder** — PIL rung; ARM Cortex-M nodes;
   HIL scenarios beyond TC-1.
