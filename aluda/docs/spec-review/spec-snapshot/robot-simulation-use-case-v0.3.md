# Mobile Robot Reference Use Case: Specification and Acceptance Tests for a Model-Based Engineering Tool

| | |
|---|---|
| **Document type** | Use-case specification, reference model, and acceptance tests (clean-room input) |
| **Companion to** | `model-based-engineering-spec.md` v0.2 (capability IDs such as `SIM-04` refer to that document) |
| **Normative reference** | The fixed-step reference method in §2.5 and the golden values it produces (§4.2) |
| **Informative reference run** | MATLAB® Online (Basic), MATLAB R2026b Update 2 with Simulink®, 2026-11-30 (Annex A, Annex B) |
| **Target platform contract** | middleware payload ABI 10 and the `mw.channels` section version 1 (§7.1). Commit `98f9ef2` is recorded for information only, not as a pin. |
| **Review** | Redlines RL-001 to RL-019 (`aludaModelBasedDevelopment/docs/spec-review/redlines.md` at `d3b38c1`); dispositions in §9 |
| **Status** | Draft v0.3, for team review |

---

## 0. Purpose and how to use this document

The capability specification lists *what* the new tool must do. This document makes that concrete with **one complete engineering task** that the tool must support from start to finish. It contains:

1. A **user story** (§1) describing the task.
2. A **tool-neutral reference model** (§2): equations, identifiers, parameters, and the **normative reference method** that defines exactly how the model is to be simulated.
3. The **workflow** a user follows, step by step, traced to capability IDs (§3).
4. **Acceptance tests** (§4): metric definitions, normative golden values, and a conformance ladder that says how closely each kind of run must agree.
5. **Requirements derived from actually doing the task** (§5).
6. **Planned extensions** (§6) that grow this into a full lifecycle acceptance suite.
7. **Target deployment and hardware-in-the-loop (HIL)** on the middleware platform (§7).
8. **Change log and redline dispositions** (§9): the answer to each review question and where it was applied.
9. **Informative annexes:** the original reference-tool results (Annex A) and the cross-validation of the normative method (Annex B).

### 0.1 Provenance and clean-room handling

- **The reference model is original.** The analyst designed it from first principles using the standard differential-drive (unicycle) kinematic model and a textbook proportional go-to-goal law. It is not derived from any vendor example, template, or library model.
- **The golden values are defined by this document, not by the reference tool.** Since v0.3, the normative goldens (§4.2) come from the fixed-step method in §2.5. Three independent implementations reproduce them (Annex B). The reference tool's own results are informative only (Annex A).
- **The reference tool was used** at the account owner's direction, through MATLAB Online (Basic plan), to:
  - run the model and observe the workflow (§5)
  - cross-check the normative method (Annex B)

  The companion capability spec, by contrast, used only public documentation. **Confirm with counsel** that the reference tool's license terms permit this use before relying on this document.
- **What this document contains:** only tool-neutral mathematics, parameters, numeric results, and functional ("what") statements about workflow behavior.
- **What this document leaves out:** screenshots of the reference tool, its scripting API names, its file formats, and its configuration-parameter names. The reference-tool model file and build scripts stay on the reference-tool side and must not be given to the implementation team.

### 0.2 v1 product scope

The v1 product is the **robot use case end to end** at the reference-simulation, SIL, and HIL tiers. That covers the workflow in §3, the TGT, HIL, and SAFE requirements in §7, and the capability and non-functional IDs they pull in. Everything else in the capability catalog is a **non-goal for v1** until re-prioritized. See capability spec §0.4 for the in-scope and non-goal lists (RL-018).

---

## 1. User story

> As a **controls engineer**, I want to model a two-wheeled differential-drive robot, design a controller that drives it to a goal point within realistic wheel-speed limits, simulate the closed loop, confirm that it reaches the goal, and compare what-if variants. I want to do this graphically or entirely by script, then deploy the controller to an embedded board from a web browser and test it hardware-in-the-loop.

**Why this use case:** it is small enough to build in under an hour, but it exercises the core of model-based engineering: continuous dynamics, nonlinear functions, feedback, actuator saturation, sampled control, hierarchy, parameter management, batch simulation, logging, code generation, and HIL. It extends naturally into state machines, physical modeling, and sensors (§6).

---

## 2. Reference model (tool-neutral)

### 2.1 Structure

The model has three components plus a goal input and outputs. The diagram below is tool-neutral and shows signal flow only.

```mermaid
flowchart LR
  G["goal input (xg, yg)"] -->|goal| C
  C["Go-to-goal controller (sampled, Ts)"] -->|"v (m/s)"| W
  C -->|"omega (rad/s)"| W
  W["Wheel speed commands (sampled, Ts): inverse kinematics + per-wheel clamp"] -->|"w_r (rad/s)"| R
  W -->|"w_l (rad/s)"| R
  R["Differential-drive robot (continuous): kinematics + integrators"] -->|"x, y, theta"| C
  R -->|x| OX(("out: x"))
  R -->|y| OY(("out: y"))
  R -->|theta| OT(("out: theta"))
  R -->|"x, y"| XY["Live x–y trajectory view"]
```

| Component | Execution | Inputs | Outputs | Contents |
|---|---|---|---|---|
| Go-to-goal controller | Sampled at Ts, output held | x, y, theta, goal | v, omega | Distance and heading error, speed law, turn-rate law, forward-speed limit |
| Wheel speed commands | Sampled at Ts, output held | v, omega | w_r, w_l | Inverse kinematics, independent per-wheel clamp |
| Differential-drive robot | Continuous | w_r, w_l | x, y, theta | Forward kinematics and three integrators (states x, y, theta) |
| Goal input | Held | — | goal = (xg, yg) | A model input with default values. A scenario input in simulation, and an input channel on the target (§7.2) |
| Outputs | — | x, y, theta | — | Recorded every plant step. x and y also drive a live x–y view |

### 2.2 Identifiers and signals

All identifiers satisfy the identifier contract (capability SIG-09; RL-010): **1–24 characters from `a-z`, `0-9`, `_`**. Any identifier that becomes a deployment channel **must** comply, or the tool reports an error. The tool never renames silently, and duplicate names after components are flattened are errors. Other identifiers **should** comply.

| Signal | Unit | Meaning | From → To |
|---|---|---|---|
| x, y | m | Robot position | Robot → controller, outputs, x–y view |
| theta | rad | Robot heading, **not wrapped** (it accumulates) | Robot → controller, output |
| goal | m | Goal position, a record (xg, yg) | Goal input → controller |
| v | m/s | Commanded forward speed, after its limit | Controller → wheel commands |
| omega | rad/s | Commanded turn rate (not separately limited) | Controller → wheel commands |
| w_r_raw, w_l_raw | rad/s | Wheel speed commands **before** the clamp (used by the wheel-limit metric) | Inside wheel commands |
| w_r, w_l | rad/s | Wheel speed commands **after** the clamp | Wheel commands → robot |

### 2.3 Equations (normative)

**Robot (plant).** Planar motion, no wheel slip, and wheels track their commanded speed exactly (no motor dynamics). **No sensors are modeled:** the controller receives the true pose, so this is ideal state feedback (RL-001). Sensors enter only through extension E10 (§6) and electrical HIL (HIL-10).

- `v_a = r · (w_r + w_l) / 2`
- `omega_a = r · (w_r − w_l) / track`
- `dx/dt = v_a · cos(theta)`, `dy/dt = v_a · sin(theta)`, `dtheta/dt = omega_a`

**Controller** (evaluated at each controller sample):

- `dx = xg − x`, `dy = yg − y`
- `rho = sqrt(dx·dx + dy·dy)`. This is the normative formulation. A correctly rounded hypot is an acceptable implementation, since the goldens are insensitive to the difference within the §4.3 reproduction tolerance.
- `beta = atan2(dy, dx)`, `delta = beta − theta`
- `alpha = atan2(sin(delta), cos(delta))`. **This formula is normative** (RL-015). The interval "(−π, π]" is informal: the sign at exactly ±π is whatever the shared atan2 kernel returns (§4.3 rule K).
- `v = min(max(kv · rho, 0), vmax)`
- `omega = kw · tanh(rho / rho_gate) · alpha`. The tanh factor fades steering out within about `rho_gate` of the goal, so the heading doesn't chatter where the direction to the goal becomes undefined.

**Wheel speed commands** (evaluated at each controller sample, after the controller):

- `w_r_raw = (v + omega · track/2) / r`, `w_l_raw = (v − omega · track/2) / r`
- `w_r = min(max(w_r_raw, −wmax), wmax)`, `w_l = min(max(w_l_raw, −wmax), wmax)`. Each wheel is clamped **independently**, with no rescaling to preserve the turn rate, and the plant uses the clamped values.

**Required function set** (UC-R06): `+ − × ÷`, `min`, `max`, `sqrt`, `sin`, `cos`, `atan2`, `tanh`. Code generation and payloads need the same set (TGT-05, GAP-12).

### 2.4 Parameters and inputs

All parameters are stored **with the model**, scoped to it. For deployment, they are fixed into the payload at build time (§7.2, RL-011).

| Name | Value | Unit | Meaning |
|---|---|---|---|
| r | 0.05 | m | Wheel radius |
| track | 0.30 | m | Track width (distance between wheels) |
| kv | 0.8 | 1/s | Speed gain |
| kw | 3.0 | 1/s | Turn-rate gain |
| vmax | 0.5 | m/s | Forward-speed limit |
| wmax | 12 | rad/s | Wheel-speed limit, each direction |
| rho_gate | 0.05 | m | Steering fade-out distance |
| x0, y0 | 0, 0 | m | Initial position |
| theta0 | π/2 | rad | Initial heading (facing +y) |
| **goal** (input) | (2.0, 1.5) by default | m | Goal position. Set per scenario as an input, not as a parameter |

### 2.5 Normative reference method (RL-002, RL-005)

The golden values in §4.2 are defined by **this** method. Any implementation of it must reproduce them within the §4.3 reproduction tolerance.

| Aspect | Normative definition |
|---|---|
| Arithmetic | IEEE-754 binary64 throughout. No fused multiply-add contraction unless both sides of a bit-identity comparison use it (§4.3 rule K). |
| Plant integration | Classical 4th-order Runge–Kutta, **fixed step dt_p = 1 ms**, with wheel speeds held constant within each step |
| Controller timing | Sampled at **Ts = 10 ms**, at t_k = k · Ts for k = 0 … 1499. At t_k the controller reads the plant state at t_k (the state after the plant step that ends at t_k; at k = 0, the initial state). The wheel-command outputs are held constant (zero-order hold) over [t_k, t_k + Ts). |
| Time span | 0 to 15 s, giving 1,500 controller samples and 15,001 plant states (including t = 0) |
| Recording | Every plant state, at full rate. Metrics are computed from these full-rate traces only (§4.1, RL-004). |
| Goal | Applied from t = 0, before the first controller sample |

**Why fixed-step:** the target runs the controller on a fixed tick (§7.1), HIL needs a fixed plant step locked to wall-clock time (HIL-02), and reproducibility is only cheap on a fixed grid. This matches common industry practice: models meant for code generation and real-time execution use fixed-step solvers with discrete controllers at the deployment rate. The industry reference tool computes the same numbers with its standard configuration of this kind (Annex B). Variable-step solvers are a P2 capability for desktop exploration only (SIM-15). The original variable-step results are kept as informative (Annex A).

**Deployable-rate ceiling (RL-013):** a controller destined for the target must have a period that is a whole number of milliseconds and **at least 10 ms (at most 100 Hz)**, the target's minimum tick. The tool's model check reports an error for a faster deployable rate; it never silently holds. The plant step must divide Ts exactly.

---

## 3. Workflow and required capabilities

These are the steps the analyst performed in the reference tool, described functionally (informative). The capability IDs they need are normative for v1 (§0.2).

| Step | What the user does | Capability IDs |
|---|---|---|
| 1 | Create a new, empty model | ED-01, ED-05, ED-12 |
| 2 | Define parameters stored inside the model, private to it | DD-01, DD-02, SIG-01 |
| 3 | Add blocks: constants and inputs, signal bundling, single-expression math blocks (function set in §2.3), saturation limits, integrators with parameterized initial conditions, output ports, and a live x–y view | §4.4 categories, BEH-01, BEH-11, CORE-03 |
| 4 | Connect blocks with signal lines, including branched lines and feedback loops, with automatic routing | ED-01, CORE-01 |
| 5 | Name the key signals, following the identifier contract | SIG-02, SIG-09 |
| 6 | Group blocks into three named components, with component ports created automatically | ARCH-01, ARCH-08 |
| 7 | Lay out the diagram and each component automatically | ED-01, ED-11 |
| 8 | Add a descriptive note to the diagram | ED-04 |
| 9 | Set stop time, solver, and step size | SIM-01, SIM-02 |
| 10 | Save the model in the canonical text format, and save again after edits | ED-12 |
| 11 | Run the simulation by script and read outputs from a structured results object | SIM-04, SIM-09 |
| 12 | Turn on logging for internal signals (v, omega, w_r, w_l) and rerun | SIM-09 |
| 13 | Compute the §4.1 metrics from the full-rate results | Built in (§0.2); SIM-09 |
| 14 | Plot the trajectory and export it as an image | SIM-10; ED-08 |
| 15 | Export the diagram as an image | ED-08 |
| 16 | Open the model in the editor and fit it to the window | ED-01, ED-03 |
| 17 | Run four scenarios with per-run inputs and overrides, without editing the saved model, and compare results | SIM-04, SIM-06, NFR-01 |
| 18 | Run with the controller and wheel-command components sampled at a fixed rate (10, 20, 50 ms) | SIM-04, CORE-02, SIG-05, BEH-06 |
| 19 | Generate an embedded deployable. *In the reference session the code-generation products were not licensed, so §7 defines generation for the middleware target.* | **CG-16** (CG-01/02 are P2, outside v1) |

---

## 4. Acceptance tests and golden values

### 4.1 Metric definitions (normative)

All metrics are computed **on the host**, from the **full-rate traces of the §2.5 grid** (15,001 plant states, and 1,500 controller samples). Display may decimate; metrics never do. Logs recorded on the target are diagnostic only and are never used for a verdict (RL-004).

| Metric | Definition |
|---|---|
| Final error | Distance from (x, y) to the goal at t = 15 s (the last plant state) |
| t₂cm | Let d_i be the distance to the goal at plant state i. If d at t = 15 s is ≥ 0.02 m, t₂cm is **none**. Otherwise let j be the **last** state with d_j ≥ 0.02 m, and t₂cm = t_j + (d_j − 0.02) / (d_j − d_{j+1}) · dt_p. This is the linearly interpolated time of the final crossing, after which the robot stays within 2 cm. If no state has d ≥ 0.02 m, t₂cm = 0. (RL-002) |
| Path length | Sum of the straight-line distances between consecutive plant states (a polyline over all 15,001 states) |
| N_lim (wheel-limit) | The **number of controller samples** k at which the clamp is active, that is \|w_r_raw\| ≥ wmax or \|w_l_raw\| ≥ wmax. Wheel-limit time = N_lim × Ts. N_lim, an integer, is the normative golden, so the result doesn't depend on floating-point accumulation (RL-016). |
| Final heading | theta at t = 15 s, not wrapped |
| Minimum distance | The smallest d_i over the run (used for the TC-3 verdict) |

### 4.2 Test cases and normative golden values

Each case uses §2.4, changed only as listed. The goal is a **scenario input**. wmax and kw are **parameter overrides** that apply to one run only and never modify the saved model (SIM-04). Values are given to 9 significant digits. The machine-readable copy is `golden/robot.toml` in the implementation repository, which agrees within the §4.3 reproduction tolerance (Annex B).

| Test | Scenario input / overrides | Final error (m) | t₂cm (s) | Path length (m) | N_lim (wheel-limit time) | Final heading (rad) | Minimum distance (m) |
|---|---|---|---|---|---|---|---|
| **TC-1 Nominal** | none | 8.58267042e−05 | 8.21335452 | 2.54268374 | 69 (0.69 s) | 0.566952842 | 8.58267042e−05 |
| **TC-2 Goal behind robot** | goal = (−1.5, −1.0) | 4.05925877e−05 | 7.28116755 | 1.93245319 | 122 (1.22 s) | 3.90414785 | 4.05925877e−05 |
| **TC-3 Weak motors** | wmax = 4 | 0.473450315 | none | 2.73007443 | 1500 (15.00 s) | −0.22870748 | 0.473450315 |
| **TC-4 Low turn gain** | kw = 1 | 0.00128739826 | 8.32227951 | 2.63849391 | 45 (0.45 s) | 0.0705685311 | 0.000685212339 |

**Why TC-3 matters:** with wheels capped at 4 rad/s (0.2 m/s at the rim), the forward-speed demand alone pushes **both** wheel commands past the limit. Once both are clamped the robot drives straight with no steering at all. It can turn only when the heading error is large enough to pull one wheel back below its limit, so small and moderate heading errors are never corrected. The robot is still 0.473 m from the goal at 15 s, with the clamp active at every one of the 1,500 controller samples. This is a realistic design flaw (forward-speed demand starving steering authority), and a tool that doesn't model the per-wheel clamp exactly as in §2.3 will wrongly show the robot succeeding.

### 4.3 Conformance ladder and pass criteria (RL-003, RL-012, RL-017)

**Rule K (shared kernels):** wherever this ladder requires bit-identical results, both sides must evaluate every transcendental function (`sin`, `cos`, `atan2`, `tanh`, `sqrt`) with the **same algorithm and operation order**, which in practice means one kernel source built for both sides. Where a payload's kernels differ from those used to produce §4.2, rungs C3 and C4 are checked against the reference simulation built with the payload's kernels. That build must itself pass rung G.

| Rung | Comparison | Criterion |
|---|---|---|
| **G** | Any implementation of §2.5 against the §4.2 goldens | Each real-valued metric within **1e-9 relative or 1e-12 absolute**, whichever is larger. N_lim exactly equal, and "none" exactly matched. |
| **C1** | The same reference simulation, re-run on any supported host OS or CPU | Bit-identical full traces |
| **C2** | Reference simulation built natively vs. built for wasm32 | Bit-identical full traces |
| **C3** | Reference controller vs. the generated payload running in SIL (the device runtime on the host), binary64, rule K | Bit-identical controller outputs (w_r, w_l) at every tick, and therefore identical metrics |
| **C4** | SIL vs. PIL of the same payload | Bit-identical controller outputs at every tick |
| **C5** | HIL, and any tier where precision or timing differ (for example a 32-bit-float payload, or a free-running clock) | Tolerances in §7.5 |

**Verdicts for TC-1, TC-2, and TC-4:** the rung's criterion at G and C1–C4, and the §7.5 tolerances at C5.

**Verdict for TC-3, at every tier:** all four criteria must hold:

1. Minimum distance ≥ 0.02 m over the whole run. This is a robust "never", since the golden minimum is 0.473 m, a margin of ×23.
2. N_lim ≥ 1490 (clamp active ≥ 14.9 s).
3. Final error 0.473 ± 0.02 m.
4. Final heading −0.229 ± 0.02 rad. This band is **intentionally** looser than the others, because a trajectory dominated by saturation is more sensitive to small timing differences.

Path length and the exact N_lim are informative for TC-3. Where rungs C3 and C4 apply, TC-3 fails *identically* (bit-identically). At C5 it must merely meet these criteria.

### 4.4 Reference trajectory (description)

TC-1: starting at the origin facing +y, the robot turns right in an arc of about 0.3 m. It then follows a nearly straight line to (2.0, 1.5), arriving within 2 cm at about 8.21 s and holding position. The path is 1.7% longer than the 2.5 m straight-line distance.

---

## 5. Derived requirements and observations

These come from carrying out §3 in the reference tool. **Match** items describe behavior to reproduce. **Improve** items describe friction to avoid.

| ID | Type | Requirement (what) | Why | Relates to |
|---|---|---|---|---|
| UC-R01 | Improve | When blocks are grouped into a new component, signal names on lines crossing the new boundary are kept **on both sides**. Names must satisfy the identifier contract, and violations or duplicates after flattening are errors, never silently renamed. | In the reference run, names were lost outside the new boundary, and looking up results by name failed. | ARCH-01, ARCH-08, SIG-09 |
| UC-R02 | Match + improve | Automatically created component ports take their names from the signals crossing the boundary. An unnamed signal takes the source element's name. A resulting name that breaks the identifier contract is an error. | Placeholder names (such as "In4") had to be renamed by hand. | ARCH-01, SIG-09 |
| UC-R03 | Improve | Logging can be switched on for the **signal** the user sees, not only at the output port that produces it. | In the reference run, the setting had to be found on the source port. | SIM-09 |
| UC-R04 | Match | Parameters stored inside the model, scoped to it, saved with it, and readable by any block expression. | No separate setup script is needed. | DD-01 |
| UC-R05 | Match | Per-run inputs and parameter overrides, batched over many runs, never modify the saved model. | Makes the §4.2 runs reproducible from the case table alone. | SIM-04, SIM-06 |
| UC-R06 | Improve | The single-expression math block supports exactly the §2.3 function set (`+ − × ÷ min max sqrt sin cos atan2 tanh`), documents it, flags unsupported functions while the user is editing, and uses kernels shared with code generation (rule K). | The controller relies on these functions, and deployment needs identical numerics. | §4.4 User-defined functions, SIM-14, CG-16 |
| UC-R07 | Improve | Automatic layout produces readable diagrams for **feedback** structures, with minimal crossings and clear return paths. | The reference tool's auto-layout of the loop needed manual tidying. | ED-11 |
| UC-R08 | Match + improve | Results are available by position and by name, and lookup by name works whether or not a line was explicitly named. | Lookup by name was fragile in the reference run. | SIM-09 |
| UC-R09 | Improve | Notes added to a diagram are visible when the model opens. | The note was placed outside the initial view. | ED-04 |
| UC-R10 | Match | The whole workflow (build, configure, simulate, analyze, export) is possible **without the GUI**. | The reference model was built and verified entirely by script, which also serves CI and AI agents. | ED-05, NFR-11, AI-02 |
| UC-R11 | Match | Diagrams and plots export to image files. | Reviews and documentation. | ED-08 |
| UC-R12 | Match | A live x–y view of two signals during simulation. | The natural way to watch a planar robot. | SIM-10 |

**Incorporated into the capability spec v0.2:** the proposed ARCH-08 (preserving signal identity) and ED-11 (automatic layout), plus the new SIG-09 (identifier contract), ED-12 (canonical model format), CG-16 (WASM payload generation), SIM-15 (variable-step solvers, P2), and NFR-18 (requirement-to-test traceability).

---

## 6. Planned extensions

| Ext | Change to the reference model | Capabilities exercised |
|---|---|---|
| E1 | Replace ideal wheels with DC-motor and gearbox physics, connected as physical components | PHY-01, PHY-02, PHY-07, SIM-15 |
| E2 | Add a mission state machine (Idle → Driving → Arrived → Fault) with a timeout | SM-01, SM-02, SM-03, SM-05 |
| E3 | Sampled controller at 10, 20, and 50 ms (100, 50, and 20 Hz). **Done:** §2.5 makes the 10 ms rate normative, and §7.5 gives rate sensitivity. Note that 100 Hz is the deployable ceiling, not an achievement (RL-013). | CORE-02, SIG-05, BEH-06 |
| E4 | Link each §4.3 criterion to a requirement and show traceability coverage | REQ-01–03, REQ-05, NFR-18 |
| E5 | Turn TC-1 to TC-4 into automated tests with pass/fail assessments run in CI | VV-01, VV-04, VV-06, DEV-10 |
| E6 | Generate the middleware payload for the controller and wheel-command components, then run TC-1 to TC-4 in SIL (rung C3) and PIL (rung C4) | **CG-16**, CG-13, VV-02, VV-03 |
| E7 | Measure decision and condition coverage of the clamp logic across TC-1 to TC-4 | VV-07 |
| E8 | A 32-bit-float or fixed-point controller variant with range analysis, judged at rung C5 | DT-13, CG-08 |
| E9 | Real-time run against a hardware robot or HIL rig, programmed from the browser (§7) | RT-01–04, RT-09 |
| E10 | **Wheel encoders and odometry (RL-001).** The plant outputs two quadrature encoder counts, one per wheel, at `cpr` counts per wheel revolution after 4× decoding (default 1,440). Each count is the floor of `wheel angle · cpr / 2π`, and the wheel angles are integrated from w_r and w_l. A new odometry component estimates the pose from count differences, and the controller reads the estimated pose instead of the true pose. These two encoders are the **only** sensors until the spec defines more. HIL-08 sensor faults apply to them. | BEH-01, HIL-08, HIL-10 |

---

## 7. Target deployment and HIL on the middleware platform

*Sources: R4 (middleware `README.md`, `design.md`, `src/wasm_abi.rs`, `src/wasm_abi/channels.rs`; bracketed IDs such as [U13] are that repository's own requirement IDs), and R5 (redlines).*

### 7.1 What the target is, and the contract it is pinned to (RL-007)

The reference session couldn't generate embedded code, because the code-generation products weren't licensed. The product's actual target is the **middleware device platform** anyway:

- **Boards run a base firmware** (ESP32 / ESP32-S3, Pico 2 (RP2350), i.MX RT1050-EVKB, or a Linux node). It loads **signed WebAssembly payloads** into a two-slot store and runs them on a periodic tick. The ESP32-C3, ESP8266, and Pico (RP2040) builds store payloads but cannot run them.
- **Each board describes itself:** `sys/info`, `sys/manifest` (import groups, buses, sources, links, limits, control-module points), and its pin rules [MF1–MF6, CM1, U22].
- **A payload declares named channels.** A separately signed **binding** connects each one to a local source, a key, a remote node's key, or a driver point. Rebinding needs no re-upload [CH1–CH6, BD1–BD7, MC4–MC6].
- **The browser already programs boards** over Web Serial (Chrome, Edge): flashing, the CLI compiled to WASM running in the page, signing with a browser-held key, upload, start, and simulation on the device runtime compiled to WASM [U1–U3, U13–U15, U19, WB1–WB4, SIL1–SIL17].

**Contract pin.** The tool is built against an interface contract, not a commit:

| Item | Value |
|---|---|
| Payload ABI | **Version 10**, append-only: each revision is a superset of the one before, so a payload built for revision n loads on firmware implementing n or later |
| Channel declarations | The `mw.channels` section, **version 1**: at most **16 channels**, names of **1–24 characters from `a-z0-9_`**, unique |
| Message size | At most **512 bytes** per message |
| Per-call budget | **1,000,000 fuel units** per payload call |
| Minimum tick | **10 ms** |
| `serve` import | Introduced in ABI 5 and part of ABI 10. TGT-10's earlier reference to "ABI 5" meant this import, not a separate protocol (RL-007). |

**Upgrade policy:**

- **The tool's target ABI changes:** regenerate and re-sign every payload, record the new image hashes, and re-run the full SIL and HIL acceptance suite before any deployment.
- **Firmware moves to a newer ABI, but the tool's target stays the same:** existing signed payloads remain valid under the append-only rule, but HIL acceptance must be re-run on the new firmware before deploying.
- **Records:** every test record stores the payload ABI and the firmware version (HIL-12).

### 7.2 Configurations: one model, few images, five ways to run them

```mermaid
flowchart LR
  M["Model (controller + wheel commands), parameters fixed at build"] -->|"generate (CG-16)"| P["Payload .wasm (ABI 10)"]
  P -->|"check vs sys/info + sys/manifest"| K{"Fits target?"}
  K -->|yes| S["Sign (browser key or token)"]
  S -->|"upload over Web Serial / gateway"| B["Board: base firmware runs payload"]
  B --- BIND["Signed binding picks what channels connect to"]
  BIND --> C1["SIL: device runtime on host + reference plant"]
  BIND --> C2["PIL: board stepped by host; plant on host"]
  BIND --> C3["HIL-signal: board free-running; plant real-time on host, loop over USB/Zenoh"]
  BIND --> C4["HIL-electrical: board pins ↔ I/O emulator node(s)"]
  BIND --> C5["Field: real motors and sensors"]
```

| Config | Controller runs on | Plant runs on | Loop closes over | Clock | Rung | In v1? |
|---|---|---|---|---|---|---|
| Reference simulation | Tool's simulation engine | Same | Memory | Simulated | G, C1, C2 | Yes |
| SIL | Device runtime on the host | Reference plant on the host | Memory | Simulated | C3 | Yes |
| PIL | Target board, stepped by the host | Host | Serial link or Zenoh, lock-step | Host-driven steps | C4 | After GAP-04 |
| HIL (signal level) | Target board, free-running | Host, in real time | Serial link (USB) or Zenoh | Target's own | C5 | Yes |
| HIL (electrical) | Target board | I/O emulator node(s) | Pins | Real time | C5 | After GAP-05, GAP-06, and E10 |
| Field | Target board | The real robot | Physics | Real time | — | After SAFE-01–05 |

**Images and scenarios (RL-011).** In v1, **parameters are fixed into the payload at build time**. One image is built per distinct parameter set, signed, and its SHA-256 recorded. There is no run-time parameter writing in v1 (GAP-08 is deferred).

**The goal is an input, not a parameter.** It arrives through the `goal` channel, so a robot can be sent anywhere without re-signing. That gives three images for §4.2:

| Image | Parameters | Scenarios |
|---|---|---|
| A | Defaults | TC-1, TC-2 (different goal inputs) |
| B | wmax = 4 | TC-3 |
| C | kw = 1 | TC-4 |

For each image, the **same hash** runs in SIL, PIL, HIL, and field, differing only in binding (TGT-09). SIL fixes parameters the same way, so SIL and HIL stay structurally identical.

**Start of a run.** On the target, t = 0 is the **first controller tick after a valid goal has arrived**. Until then the payload outputs w_r = w_l = 0. The reference simulation is equivalent, because its goal is applied before the first sample (§2.5).

**Channel mapping** (every name satisfies the contract: 3 channels of the 16 allowed, 2 subscriptions of the 8 allowed on microcontrollers):

| Model signal | Direction | Channel | Record | SIL | PIL / HIL (signal) | Field |
|---|---|---|---|---|---|---|
| x, y, theta | in | `pose` | 3 × binary64, 24 bytes | Memory | Key published by the host plant | Odometry component (E10) or estimator |
| goal | in | `goal` | 2 × binary64, 16 bytes | Memory | Key set from the browser or the test | Same |
| w_r, w_l | out | `wheel_cmd` | 2 × binary64, 16 bytes | Memory | Key consumed by the host plant | Motor driver: control-module setpoint point, or PWM plus direction pins |

### 7.3 Requirements: programming the target from a web browser (TGT)

| ID | Requirement (what) | Why | Basis | Status |
|---|---|---|---|---|
| TGT-01 | The whole path from model to running board (generate, check, simulate, sign, upload, bind, start, monitor) works in a desktop browser **from static files**, with no installs and no server for local USB targets. | Zero-install use is the platform's model. | WB1–WB4, U1–U3 | Platform: exists for payloads. Tool: new. |
| TGT-02 | Boards are recognized when plugged in or granted, with a readiness verdict and the next step offered, without resetting the board. | Users shouldn't need to know chip families or bootloader modes. | RD1–RD5, WB3 | Exists; hardware run pending (WB6) |
| TGT-03 | Install or upgrade the base firmware from the browser: ESP through the ROM bootloader, Pico through a checked UF2 download and BOOTSEL, Pico 2 and RT1050 through the A/B updater with confirm and rollback. Image checksums are verified, and the firmware version and ABI are shown. | The model can't run until the firmware is compatible. | U1, U16, U19, U20, A/B OTA | Partial: BOOTSEL is not visible to Web Serial (RD6) |
| TGT-04 | **Check before generating.** Read `sys/info`, `sys/manifest`, and pin rules, and report an error, with the model location, for any mismatch with the §7.1 contract and the board's limits: ABI and imports; payload capacity; a controller period that isn't a whole number of ms ≥ 10 ms (RL-013); channel names breaking SIG-09; more than 16 channels or more than the board's subscription limit; any record over 512 bytes; missing buses, sources, or control-module points; floating point not supported by the runtime; estimated fuel per tick (TGT-06) over budget. | Errors surface in the tool, in plain language, not as a refused upload or a trap on the board. | MF1–MF6, U22–U25, CM1–CM2, MC5, §7.1 | Platform data exists; checks new |
| TGT-05 | **Generate the payload (CG-16):** an ABI 10 WASM module exporting `init` and `tick`, importing only what it uses, with bounded execution per tick (no unbounded loops, no allocation after `init`), deterministic, traceable to model blocks, and using the §2.3 function set with kernels shared with the reference simulation (rule K). **Plan of record (RL-009, option a):** generate through the platform's checked expression model once `atan2` and `tanh` are added there (GAP-12). **Permitted fallback (option b):** emit an ABI 10 module directly, outside the expression model, provided it passes the platform runtime's conformance tests, meets every condition above, passes rung C3, and is marked "direct module, unchecked plan" in its evidence record (HIL-12). | This is the target's native deployment unit. The fallback keeps deployment unblocked without weakening the evidence. | U9, U29, U36–U37, WR5 | New |
| TGT-06 | **Verify before upload**, in the browser: ABI check; the §4.2 scenarios run in SIL (rung C3); a cost estimate given as the **maximum and mean fuel per tick** over each SIL scenario run, against the 1,000,000 per-call budget (a warning above 50%, an error above 100%; RL-019); and size against capacity. Wall-clock timing is checked on the target (HIL-13). | Most problems should never reach hardware. | U6, U10, SIL1–SIL17 | Partial |
| TGT-07 | **Signed deployment:** signed with a key held by the browser (not extractable) or a hardware token. Trust state is read first, upload is refused if the device pins another key, and versions only increase. | Only trusted builds may move a robot. | U13–U15, TK1 | Exists |
| TGT-08 | Upload with progress, per-chunk integrity checks and retries, then activate and start. Keep the previous image for rollback, and never replace a payload without asking. | Reliable, reversible deployment. | U3, U17, two-slot store | Exists |
| TGT-09 | **Bind per configuration:** model inputs and outputs map to channels (§7.2), and a signed binding selects the target of each, so **one image per parameter set** runs in every configuration by rebinding only. | Proves the field build is the tested build. | CH1–CH6, BD1–BD7, MC4–MC6 | Platform exists; tool new |
| TGT-10 | Live monitoring from the browser: logs and traced signals stamped with target time (diagnostic only, §4.1). **Run-time parameter writing is out of v1** (RL-011, GAP-08). When it is added, it must be declared, range-limited, logged, signed, and unable to change SAFE-02 limits. | The "external mode" workflow, without compromising signed images. | U2, TR1–TR3, `serve` import (since ABI 5) | Monitoring partial; tuning deferred |
| TGT-11 | **Remote targets:** read other nodes through the connected board (read-only), and deploy to networked nodes through the gateway's update gate (authorized updaters, signed commits, replay-safe request IDs). | Robots aren't always on the desk's USB port. | PR1–PR2, gw/sys; Zenoh's WebSocket listener (used by the host-side bridge, WS1–WS3) | Partial: MS6 open; the browser has no Zenoh client yet |
| TGT-12 | **Browser fallback:** where Web Serial is missing, building, checking, simulating, and downloading the payload still work, and the tool says which browsers can write to a board. | Nobody is locked out of modeling by their browser. | WB2 | Exists in part |
| TGT-13 | **Browser security:** secure context only, an explicit user action to grant each port, no automatic flashing, no secrets in URLs or logs, and the site works offline once loaded. | A page that can move hardware must be conservative. | U14, WB2 | New |
| TGT-14 | **Reproducible builds:** the same model revision, parameter set, and tool version give a bit-identical image. **Each image's SHA-256** is recorded with the model revision and parameter set, and appears in every binding and test record. | The deployed binary must trace to a reviewed model. | `check-reproducible.sh`; the binding names the image SHA-256 (BD1) | New for generated payloads |

### 7.4 Requirements: hardware-in-the-loop (HIL)

| ID | Requirement (what) | Why |
|---|---|---|
| HIL-01 | **One test case, every configuration:** the §4.2 scenarios run unchanged in each configuration of §7.2, with only the binding, plant location, and scenario goal changing. Results plot on one time axis. | Test once, then show that each stage agrees with the one before. |
| HIL-02 | **The real-time plant is the model's own:** the §2.3 plant runs on the host (in the browser compiled to WASM, or on a Linux node) at a fixed step that divides the controller period (1 ms normative), locked to wall-clock time, with overrun detection. | The platform's built-in SIL plant is only a lag and a gain. |
| HIL-03 | **Loop closure over middleware transports:** fixed-length records (§7.2) with a sequence number and a target timestamp, over the USB serial link or Zenoh. | Uses the product's own paths. |
| HIL-04 | **Timing measured and enforced:** round-trip latency, jitter, missed ticks, and dropped or late messages are measured, and the run fails beyond the configured budget. Drops must be detected, because the serial link discards the newest message when its inbox is full. | Timing is what HIL adds over SIL. |
| HIL-05 | **Clock alignment:** target and host clocks are correlated (offset and drift estimated), so traces align within one controller period. | A common time base is needed to compare signals. |
| HIL-06 | **Automatic verdicts:** HIL results are judged against the **§4.2 normative goldens** (the reference simulation at Ts = 10 ms) using the C5 tolerances in §7.5. Metrics come from the **host-side, full-rate plant traces**, and target traces are diagnostic only (RL-004, RL-017). The first divergence and the signals involved are reported. | Objective and repeatable pass/fail. |
| HIL-07 | **PIL lock-step mode:** the host advances the payload one tick per command, so rung C4 can be checked. | Separates wrong numbers from wrong timing. |
| HIL-08 | **Fault injection** scheduled by the test case: link loss, added delay, dropped or duplicated messages, actuator saturation, swapped wheels, and, once E10 exists, encoder faults (stuck, noisy, offset or miscount). Random faults use a **seeded, documented random-number generator** (for example the linear congruential generator the platform's SIL engine uses). The algorithm and seed are recorded in HIL-12, so every faulted run is reproducible (NFR-01). | The controller's response to faults is part of the design. |
| HIL-09 | **Safe state on loss of loop:** the payload commands zero wheel speed when its inputs are older than a configured timeout (default 3 periods), before a valid goal arrives (§7.2), and when stopped or replaced. The firmware returns outputs to safe defaults when a payload stops or traps (GAP-07). | A rig or a robot must stop when the loop breaks. |
| HIL-10 | **Electrical HIL:** an I/O emulator node captures the controller's motor outputs (PWM duty and direction), and synthesizes **only the two quadrature wheel-encoder channels** of E10 from the plant's wheel speeds. No other sensor is synthesized until the spec defines one (RL-001). | Tests pin mapping, drivers, and electrical timing without a moving robot. |
| HIL-11 | **Automation and CI:** headless runs from a script or CI runner with boards attached, extending the repository's board-discovery harness (`tests/hil`), also launchable from the browser. | Regression on real hardware for every change. |
| HIL-12 | **Evidence per run:** model revision, parameter set, image SHA-256, generation path (checked expression model or direct module, TGT-05), binding record, scenario goal, firmware version and ABI, board ID, tool version, random-generator algorithm and seed, timing statistics, full-rate host traces, and verdict, saved as one report. | Traceability and certification evidence (NFR-06, NFR-18). |
| HIL-13 | **On-target resource budget:** per-tick execution time measured with the payload's microsecond clock (fail if it exceeds a configured share of the period, default 50%), plus memory use and channel and subscription counts against the manifest's limits. Fuel (TGT-06) is the pre-upload estimate; this is the on-target measurement. | The 10 ms tick must hold on the slowest supported board. |

### 7.5 Rate sensitivity and HIL tolerances

**Rate sensitivity** for TC-1 under the §2.5 method with Ts changed (informative). The 10 ms row is the normative golden.

| Ts | Final error | t₂cm | Path length | N_lim (time) | Final heading |
|---|---|---|---|---|---|
| 10 ms | 8.58e−05 m | 8.2134 s | 2.54268 m | 69 (0.69 s) | 0.56695 rad |
| 20 ms | 8.28e−05 m | 8.1960 s | 2.54220 m | 34 (0.68 s) | 0.56796 rad |
| 50 ms | 7.41e−05 m | 8.1440 s | 2.54077 m | 14 (0.70 s) | 0.57094 rad |

Going from 10 ms to 50 ms moves t₂cm by 0.07 s and path length by 2 mm. **Latency and dropped messages are the main HIL risk, not rate**, so HIL-04 and HIL-08 should probe them.

**Tolerances at rung C5**, against the §4.2 goldens:

| Run | Final error | t₂cm | Path length | Wheel-limit | Final heading | TC-3 |
|---|---|---|---|---|---|---|
| HIL (signal or electrical), or any run with a 32-bit-float payload | ≤ 5 mm | ±0.15 s | ±0.010 m | N_lim ± 5 (±0.05 s) | ±0.03 rad | The §4.3 TC-3 verdict |

SIL and PIL have no tolerance row: they are rungs C3 and C4 and must be bit-identical.

### 7.6 Safety requirements for a physical robot (SAFE)

| ID | Requirement (what) | Why |
|---|---|---|
| SAFE-01 | **Arm and disarm:** actuators stay disabled until the user arms them, either explicitly in the UI or with a physical control. Disarm is always one action away, and happens automatically on page close, port loss, or a loop timeout (HIL-09). | A browser tab must never move hardware unintentionally. |
| SAFE-02 | **Hard output limits** (wheel speed, acceleration) are fixed into the image at build time and enforced inside the payload, separately from the model's own limits. Nothing at run time can raise them. | Mistakes must not exceed what the robot can safely do. |
| SAFE-03 | **Emergency stop:** a hardware e-stop input, bound as a digital channel, overrides the controller's outputs at the highest priority. | Standard practice for moving machines. |
| SAFE-04 | **Staged first run:** a reduced-speed, wheels-off-the-ground mode for the first move from HIL to field, which the user must explicitly leave. | Catches swapped wheels and sign errors safely. |
| SAFE-05 | **Only signed bindings to actuators** on a claimed board. | Prevents unsigned re-routing of outputs. |

### 7.7 Platform gaps to close (middleware backlog)

| ID | Gap | Needed by | Repository reference |
|---|---|---|---|
| GAP-01 | Show on hardware that a board behaves as its simulation (multi-rate graph with ADC and PWM on a Pico 2) | HIL-06, TGT-06 | MS10 *in the "Multi-rate signals" section* (not run). See GAP-11. |
| GAP-02 | Write and run from Chrome on real boards | TGT-01, TGT-02 | WB6 (not run) |
| GAP-03 | Program BOOTSEL-mode boards from the page | TGT-03 | RD6, U20 |
| GAP-04 | External-step mode (host-driven tick) for PIL lock-step | HIL-07, rung C4 | The tick is free-running |
| GAP-05 | Wheel-encoder input: a pulse or quadrature counter source | HIL-10, E10, field | Not in the ABI |
| GAP-06 | PWM output capture on an I/O emulator node | HIL-10 | Not in the ABI |
| GAP-07 | Safe outputs when a payload stops, traps, or is replaced (verify and specify) | HIL-09, SAFE-01 | To verify |
| GAP-08 | A parameter-writing protocol for generated payloads. **Deferred beyond v1** (RL-011). | TGT-10 | Only Wire-graph traces exist |
| GAP-09 | The gateway serves `gw/sys` over the network | TGT-11 | MS6 |
| GAP-10 | Floating point on interpreter-only boards, or a documented integer-only target class | TGT-04, TGT-05 | wasm-micro `float` feature |
| GAP-11 | **Duplicate requirement ID:** middleware's MS10 names two different requirements (a Zenoh client in the services section, and hardware multi-rate in the "Multi-rate signals" section). Renumber one. | NFR-18 | `design.md` (both MS10 entries) |
| GAP-12 | **`atan2` and `tanh` in the checked expression model:** a shared kernel evaluated identically by the reference and the compiled payload, bit-equality tests, and derivative rules (the derivative of tanh is 1 − tanh², and atan2's partial derivatives are rational). This is the plan of record for TGT-05 (RL-009). | TGT-05, CG-16 | `tools/wire-core/src/expr.rs` (7 functions today) |

---

## 8. Provenance record

| ID | Source | Notes |
|---|---|---|
| R1 | Analyst-designed reference model (§2) | Original. Standard differential-drive kinematics and a proportional go-to-goal law. |
| R2 | Reference-tool session: MATLAB Online (Basic), R2026b Update 2 with Simulink, 2026-11-30, at the account owner's direction | Informative runs (Annex A), workflow observations (§5), and the cross-check of the normative method (Annex B). A code-generation attempt reported that the licenses were unavailable. The model file stays in the account owner's cloud drive. |
| R3 | `model-based-engineering-spec.md` v0.2 | Capability IDs referenced throughout. |
| R4 | [`jvishnefske/middleware`](https://github.com/jvishnefske/middleware) (contract in §7.1; snapshot `98f9ef2`, for information) | The account owner's own repository, so there is no clean-room concern. Bracketed IDs are its requirement IDs. |
| R5 | `jvishnefske/aludaModelBasedDevelopment` at `d3b38c1`: `docs/spec-review/redlines.md`, `golden/robot.toml`, `models/robot.toml`, `docs/middleware-pin.md`, `design-rust.md` | The account owner's own repository: spec review RL-001–RL-019 and the implementation goldens |
| R6 | `verify/robot_ref.py` (SHA-256 prefix `e674b62cd33cebca`) | An independent implementation of §2.5 and §4.1 by the spec author, used to produce §4.2 and §7.5 |

---

## 9. Change log and redline dispositions

**v0.3 (2026-11-30)** resolves review RL-001 to RL-019. "Accepted" means the reviewer's proposed default became the specification. "Accepted with changes" says what differs.

| RL | Decision | Applied in |
|---|---|---|
| RL-001 | **Accepted with changes.** No sensors are modeled in TC-1 to TC-4 (ideal state feedback). Two quadrature wheel encoders (default 1,440 counts per revolution) are the only sensors, added with an odometry component in E10. Faults use a seeded, documented random-number generator, recorded per run. | §2.3, §6 E10, HIL-08, HIL-10, HIL-12 |
| RL-002 | **Accepted.** Normative method: RK4 plant at 1 ms, controller at 10 ms with hold, metrics on the 1 ms grid, and t₂cm as the interpolated final crossing. *Change:* the wheel-limit golden is an integer count, N_lim. | §2.5, §4.1, §4.2 |
| RL-003 | **Accepted with changes:** the four-rung ladder becomes rungs C1–C4, plus rung G (independent implementations within 1e-9 relative) and rule K (shared kernels). | §4.3; capability NFR-01 |
| RL-004 | **Accepted.** Metrics and verdicts are always computed on the host from full-rate traces. Target logs are diagnostic, and display may decimate. | §4.1, HIL-06, TGT-10; capability SIM-09 |
| RL-005 | **Accepted.** Fixed-step solvers are P0, and variable-step is P2 (SIM-15). The fixed-step goldens are normative, and the variable-step results are informative (Annex A). Cross-checked against the reference tool's standard fixed-step setup (Annex B). | §2.5, §4.2, Annex A, Annex B; capability SIM-01, SIM-15 |
| RL-006 | **Accepted.** CG-16 (WASM payload generation) is added in v1 scope. CG-01 and CG-02 (C/C++) stay P2, outside v1. | §3 step 19, §6 E6, TGT-05; capability CG-16 |
| RL-007 | **Accepted.** The commit pin is replaced by a contract pin (ABI 10, `mw.channels` v1, constants), with an upgrade policy. "ABI 5" in TGT-10 meant the `serve` import, which was introduced in ABI 5; not a typo, now clarified. | §7.1, TGT-10, R4 |
| RL-008 | **Accepted.** The canonical authoring format is versioned, human-readable, diffable text (TOML with a schema version, with diagnostics that point at the offending line), lowered to the platform's graph format as a build artifact that is never edited by hand. Importing the reference tool's formats remains a non-goal. | §3 steps 1 and 10; capability ED-12, §9 decision 2 |
| RL-009 | **Accepted.** Option (a), adding `atan2` and `tanh` upstream, is the plan of record (GAP-12). Option (b), a direct ABI 10 module, is a permitted fallback under the conditions in TGT-05. The function set is completed with `min`, `max`, and the normative wrap formula. | §2.3, UC-R06, TGT-05, GAP-12 |
| RL-010 | **Accepted with changes:** names that become channels **must** comply and errors are raised, with no renaming and duplicates as errors; all other identifiers **should** comply. *Correction to the review:* the implementation model's `L`, `Kv`, `Kw`, `wL_cmd`, and `wR_cmd` contain uppercase letters, so they do **not** comply. That is harmless only while they aren't channel names. This spec renamed its own identifiers (track, kv, kw, w_r, w_l), and the implementation should follow. | §2.2, §2.4, UC-R01, UC-R02, TGT-04; capability SIG-09, ARCH-08 |
| RL-011 | **Accepted with changes:** parameters are fixed into the image per parameter set (no run-time parameter writing in v1, GAP-08 deferred). *But the goal is an input channel*, so TC-1 and TC-2 share one image, giving 3 images, not 4. t = 0 is the first tick after a valid goal, with zero output before that. | §2.1, §2.4, §7.2, TGT-09, TGT-10, TGT-14, HIL-01 |
| RL-012 | **Accepted with changes:** the TC-3 verdict is minimum distance ≥ 0.02 m, N_lim ≥ 1490, final error 0.473 ± 0.02 m, and final heading −0.229 ± 0.02 rad (the looser band is intentional). Path length is informative. Failure is identical at C3 and C4, and within criteria at C5. | §4.3 |
| RL-013 | **Accepted.** 100 Hz (10 ms, whole milliseconds) is the hard ceiling for a deployable rate, and faster rates are an error. Fuel is part of TGT-04. E3 wording corrected. | §2.5, TGT-04, §6 E3 |
| RL-014 | **Accepted.** Convention: spec IDs ↔ RL-nnn ↔ implementation IDs (AL-AREA-nn) ↔ a named test, with a CI guard. IDs are unique, never reused, and retired IDs stay listed. Middleware's duplicate MS10 is logged as GAP-11. | Capability NFR-18; GAP-11 |
| RL-015 | **Accepted.** The atan2 formula is normative, the (−π, π] prose is informal, and the ±π edge follows the shared kernel. theta is not wrapped. | §2.3, §4.3 rule K |
| RL-016 | **Accepted:** the wheel-limit metric is "clamp active", counted per controller sample, and reported as the integer N_lim. | §4.1, §4.2 |
| RL-017 | **Accepted:** generated payload in SIL vs. the reference controller must be bit-identical per tick (rung C3). HIL is judged against the §4.2 goldens. | §4.3, HIL-06, §7.5 |
| RL-018 | **Accepted.** v1 is the robot use case end to end at the reference-simulation, SIL, and HIL tiers. Part A, §5.1–§5.5, Part D, and CG-01/02 are non-goals for v1. The metrics and plots that §4 needs are built in, not provided by a general numerical environment. | §0.2, §3; capability §0.4, §8 |
| RL-019 | **Accepted:** the pre-upload cost estimate is maximum and mean fuel per tick over each SIL scenario run against 1,000,000, with a warning above 50% and an error above 100%. The wall-clock check is on the target (HIL-13). | TGT-04, TGT-06, HIL-13 |

**v0.2:** added §7 (target deployment and HIL). **v0.1:** first draft.

---

## Annex A (informative): reference-tool results

These are from the reference tool with a **variable-step** solver (explicit Runge–Kutta 4(5), relative tolerance 1e-3, maximum step 0.01 s), with metrics on its output samples (1,507 for TC-1). Wheel-limit time used the earlier proximity definition (\|w\| within 1e-3 of wmax). They differ from §4.2 by method, not by error, and are kept for comparison only.

| Test | Controller | Final error | t₂cm | Path length | Wheel-limit time | Final heading |
|---|---|---|---|---|---|---|
| TC-1 | Continuous | 0.00009 m | 8.24 s | 2.543 m | 0.70 s | 0.5659 rad |
| TC-2 | Continuous | 0.00004 m | 7.31 s | 1.935 m | 1.23 s | 3.9070 rad |
| TC-3 | Continuous | 0.47335 m | never | 2.730 m | 15.00 s | −0.2288 rad |
| TC-4 | Continuous | 0.00126 m | 8.34 s | 2.639 m | 0.45 s | 0.0698 rad |
| TC-1 | Sampled, 10 ms | 0.00009 m | 8.22 s | 2.543 m | 0.69 s | 0.5670 rad |
| TC-1 | Sampled, 20 ms | 0.00008 m | 8.20 s | 2.542 m | 0.68 s | 0.5680 rad |
| TC-1 | Sampled, 50 ms | 0.00007 m | 8.15 s | 2.541 m | 0.70 s | 0.5709 rad |
| TC-2 | Sampled, 10 ms | 0.00004 m | 7.29 s | 1.932 m | 1.22 s | 3.9041 rad |
| TC-3 | Sampled, 10 ms | 0.47345 m | never | 2.730 m | 15.00 s | −0.2287 rad |
| TC-4 | Sampled, 10 ms | 0.00129 m | 8.33 s | 2.638 m | 0.45 s | 0.0706 rad |

Every row is consistent with §4.2 within the tolerances v0.2 used for comparing tools (final error ≤ 2 mm, t₂cm ±0.05 s, path ±0.005 m, wheel-limit ±0.03 s, heading ±0.01 rad, and the TC-3 criteria). The largest difference is continuous TC-2's t₂cm (+0.029 s), due to the continuous controller and output grid.

## Annex B (informative): cross-validation of the normative method

The §2.5 method was implemented three ways, and the §4.1 metrics computed for TC-1 to TC-4:

1. **aluda-sim** (Rust, libm math; `golden/robot.toml`, R5)
2. **An independent implementation** by the spec author (Python, the platform C math library; R6)
3. **The industry reference tool**, run in its standard configuration for this kind of model: the fixed-step classical Runge–Kutta solver at 1 ms, the controller and wheel-command components as atomic units sampled at 10 ms, with the saved model unchanged and per-run overrides only (R2)

| Test | Metric agreement across the three |
|---|---|
| TC-1 | Final error, t₂cm, path length, final heading, and minimum distance agree to at least 13 significant digits, and N_lim = 69 in all three |
| TC-2 | The same agreement, with N_lim = 122 in all three |
| TC-3 | The same agreement, with N_lim = 1500 and t₂cm "none" in all three |
| TC-4 | The same agreement, with N_lim = 45 in all three |

The largest relative difference between any two implementations on any metric is about 1e-14, well inside rung G's 1e-9. The independent implementation and the reference tool were both confirmed to have 15,001 plant states and 1,500 controller samples. **Conclusion:** the normative method is equivalent to what the industry reference tool computes in its usual fixed-step, discrete-controller configuration. The goldens don't depend on any one implementation's numerical library.

---

*End of document.*
