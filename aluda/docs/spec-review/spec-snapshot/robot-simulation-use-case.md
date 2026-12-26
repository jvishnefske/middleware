# Mobile Robot Reference Use Case: Specification and Acceptance Tests for a Model-Based Engineering Tool

| | |
|---|---|
| **Document type** | Use-case specification, reference model, and acceptance tests (clean-room input) |
| **Companion to** | `model-based-engineering-spec.md` (capability IDs such as `SIM-04` refer to that document) |
| **Reference run** | MATLAB® Online (Basic), MATLAB R2026b Update 2 with Simulink®, 2026-11-30 |
| **Target platform** | [`jvishnefske/middleware`](https://github.com/jvishnefske/middleware) at commit `98f9ef2` (2026-11-29): base firmwares running signed WASM payloads, plus a browser tool that programs them over Web Serial |
| **Status** | Draft v0.2, for team review |

---

## 0. Purpose and how to use this document

The capability specification lists *what* the new tool must do. This document makes that concrete with **one complete engineering task** that the tool must support from start to finish. It contains:

1. A **user story** (§1) describing the task.
2. A **tool-neutral reference model** (§2): equations, parameters, structure, and settings, complete enough for the implementation team to rebuild it in the new tool without seeing any vendor material.
3. The **workflow** a user follows, step by step, traced to capability IDs (§3).
4. **Acceptance tests with golden results** (§4) produced by running the reference model in the reference tool. The new tool passes when it reproduces these within the stated tolerances.
5. **Requirements derived from actually doing the task** (§5): behaviors that worked well and should be matched, and friction points the new tool should handle better.
6. **Planned extensions** (§6) that grow this into a full lifecycle acceptance suite.
7. **Target deployment and hardware-in-the-loop (HIL)** on the middleware platform (§7): programming the embedded target from a web browser, SIL/PIL/HIL configurations, safety requirements, golden results for a sampled controller, and the platform gaps that must close first.

### 0.1 Provenance and clean-room handling

- **The reference model is original.** The analyst designed it from first principles using the standard differential-drive (unicycle) kinematic model and a textbook proportional go-to-goal law. It is not derived from any vendor example, template, or library model.
- **The reference tool was used** at the account owner's direction, through MATLAB Online (Basic plan), to build and simulate the model, produce the golden results in §4, and observe the workflow in §5. This differs from the companion capability spec, which used only public documentation. **Confirm with counsel** that the reference tool's license terms permit this use before relying on this document.
- **What this document contains:** only tool-neutral mathematics, parameters, numeric results, and functional ("what") statements about workflow behavior.
- **What this document leaves out:** screenshots of the reference tool, its scripting API names, its file formats, and its configuration-parameter names. The model file and any build scripts stay on the reference-tool side and must not be given to the implementation team.

---

## 1. User story

> As a **controls engineer**, I want to model a two-wheeled differential-drive robot, design a controller that drives it to a goal point within realistic wheel-speed limits, simulate the closed loop, confirm that it reaches the goal, and compare what-if variants. I want to do this graphically or entirely by script, then share the model and results with my team.

**Why this use case:** it is small enough to build in under an hour, but it exercises the core of model-based engineering: continuous dynamics, nonlinear functions, feedback, actuator saturation, hierarchy, parameter management, batch simulation, logging, and post-processing. It also matches the "first session" scope of the capability spec (§4.1 there), and it extends naturally into state machines, physical modeling, code generation, and test (§6).

---

## 2. Reference model (tool-neutral)

### 2.1 Structure

The model has three components plus goal sources and outputs. The diagram below is tool-neutral and shows signal flow only.

```mermaid
flowchart LR
  GX["Goal X (constant xg)"] -->|xg| C
  GY["Goal Y (constant yg)"] -->|yg| C
  C["Go-to-goal controller"] -->|"v (m/s)"| W
  C -->|"omega (rad/s)"| W
  W["Wheel speed commands (inverse kinematics + wheel limits)"] -->|"wR (rad/s)"| R
  W -->|"wL (rad/s)"| R
  R["Differential-drive robot (kinematics + integrators)"] -->|"x, y, theta"| C
  R -->|x| OX(("out: x"))
  R -->|y| OY(("out: y"))
  R -->|theta| OT(("out: theta"))
  R -->|"x, y"| XY["Live x–y trajectory view"]
```

| Component | Inputs | Outputs | Contents |
|---|---|---|---|
| Go-to-goal controller | x, y, theta, xg, yg | v, omega | Distance and heading-error computation, speed law, turn-rate law, forward-speed limit |
| Wheel speed commands | v, omega | wR, wL | Inverse kinematics, per-wheel speed limits |
| Differential-drive robot | wR, wL | theta, x, y | Forward kinematics and three integrators (states x, y, theta) |
| Goal X, Goal Y | — | xg, yg | Constants taken from parameters |
| Outputs | x, y, theta | — | Recorded for every run; x and y also drive a live x–y view |

### 2.2 Signals

| Signal | Unit | Meaning | From → To |
|---|---|---|---|
| x, y | m | Robot position | Robot → controller, outputs, x–y view |
| theta | rad | Robot heading, not wrapped (accumulates) | Robot → controller, output |
| xg, yg | m | Goal position | Constants → controller |
| v | m/s | Commanded forward speed (after limit) | Controller → wheel commands |
| omega | rad/s | Commanded turn rate (not separately limited) | Controller → wheel commands |
| wR, wL | rad/s | Right and left wheel speed commands (after limit) | Wheel commands → robot |

### 2.3 Equations

**Robot (plant).** Planar motion, no wheel slip, and wheels track their commanded speed exactly (no motor dynamics):

- Actual forward speed: `v_a = r · (wR + wL) / 2`
- Actual turn rate: `omega_a = r · (wR − wL) / L`
- `dx/dt = v_a · cos(theta)`, `dy/dt = v_a · sin(theta)`, `dtheta/dt = omega_a`

**Controller:**

- Distance to goal: `rho = hypot(xg − x, yg − y)`
- Heading error, wrapped to (−π, π]: `alpha = atan2(sin(beta − theta), cos(beta − theta))`, where `beta = atan2(yg − y, xg − x)`
- Forward speed command: `v = clamp(Kv · rho, 0, vmax)`
- Turn-rate command: `omega = Kw · tanh(rho / 0.05 m) · alpha`. The tanh factor fades steering out within about 5 cm of the goal, so the heading doesn't chatter when the direction to the goal becomes undefined.

**Wheel speed commands (inverse kinematics plus limits):**

- `wR = clamp((v + omega · L/2) / r, −wmax, wmax)`
- `wL = clamp((v − omega · L/2) / r, −wmax, wmax)`

### 2.4 Parameters

All parameters are stored **with the model**, scoped to it, and overridable per run (see §3 steps 2 and 12).

| Name | Value | Unit | Meaning |
|---|---|---|---|
| r | 0.05 | m | Wheel radius |
| L | 0.30 | m | Track width (distance between wheels) |
| Kv | 0.8 | 1/s | Speed gain |
| Kw | 3.0 | 1/s | Turn-rate gain |
| vmax | 0.5 | m/s | Forward-speed limit |
| wmax | 12 | rad/s | Wheel-speed limit, each direction |
| xg, yg | 2.0, 1.5 | m | Goal position |
| x0, y0 | 0, 0 | m | Initial position |
| th0 | π/2 | rad | Initial heading (facing +y) |
| (gate distance) | 0.05 | m | Steering fade-out distance, fixed in the turn-rate law |

### 2.5 Simulation settings

| Setting | Value |
|---|---|
| Time span | 0 to 15 s |
| Solver | Variable-step, explicit Runge–Kutta 4(5) (Dormand–Prince class) |
| Relative tolerance | 1e-3 (tool default) |
| Maximum step | 0.01 s |
| Output samples (reference run) | 1,507 |

---

## 3. Workflow and required capabilities

These are the steps the analyst performed in the reference tool, described functionally. Every step was done **by script, without the graphical editor**, then checked visually in the editor (see UC-R10).

| Step | What the user does | Capability IDs | Phase (capability spec §8) |
|---|---|---|---|
| 1 | Create a new, empty model | ED-01, ED-05 | 1 |
| 2 | Define 11 parameters stored inside the model, private to it | DD-01, DD-02, SIG-01 | 2 |
| 3 | Add blocks: constants, signal bundling, single-expression math blocks, saturation limits, integrators with parameterized initial conditions, output ports, and a live x–y view | §4.4 (Sources, Signal routing, User-defined functions, Discontinuities, Continuous, Sinks), BEH-01, BEH-11, CORE-03 | 1 |
| 4 | Connect blocks with signal lines, including branched lines and feedback loops, with automatic routing | ED-01, CORE-01 | 1 |
| 5 | Name the key signals | SIG-02 | 1 |
| 6 | Group blocks into three named components, with the tool creating component ports automatically | ARCH-01 | 1 |
| 7 | Lay out the diagram and each component automatically | ED-01 (proposed ED-11, §5) | 1 |
| 8 | Add a descriptive note to the diagram | ED-04 | 2 |
| 9 | Set stop time and maximum step size | SIM-01, SIM-02 | 1 |
| 10 | Save the model, and save again after later edits | Basic persistence | 0 |
| 11 | Run the simulation by script and read the outputs from a structured results object | SIM-04, SIM-09 | 1–2 |
| 12 | Turn on logging for internal signals (v, omega, wR, wL) and rerun | SIM-09 | 1 |
| 13 | Compute metrics from the results in the numerical environment (distance to goal, time to reach it, path length, time spent at the wheel limit) | LANG-01, DATA-04, DATA-05 | 0 |
| 14 | Plot the trajectory and export it as an image | GFX-01, GFX-03, GFX-08 | 0 |
| 15 | Export the diagram as an image | ED-08 | 2 |
| 16 | Open the model in the editor and fit it to the window | ED-01, ED-03 | 1 |
| 17 | Run four scenarios with per-run parameter overrides, without editing the saved model, and compare results | SIM-04, SIM-06, NFR-01 | 2 |
| 18 | Rerun the scenarios with the controller and wheel-command components executed at a fixed rate (10, 20, 50 ms), overriding each component's execution rate per run, to get a sampled-controller reference for target and HIL testing (§7.5) | SIM-04, CORE-02, SIG-05, BEH-06 | 2 |
| 19 | Attempt code generation for an embedded target. **Not possible in the reference session:** the code-generation products were not licensed on the Basic plan, so §7 defines target code generation against the middleware platform instead | CG-01, CG-02 | 3 |

**Minimum tool scope to complete this use case:** Phase 0 and Phase 1 of the capability spec, plus DD-01, SIG-02, SIM-04, and SIM-06 from Phase 2.

---

## 4. Acceptance tests and golden results

### 4.1 Metric definitions

| Metric | Definition |
|---|---|
| Final error | Distance from (x, y) to the goal at t = 15 s |
| t₂cm | First output time at which the distance to the goal is below 0.02 m |
| Path length | Sum of straight-line distances between consecutive output samples of (x, y) |
| Wheel-limit time | Total time during which \|wR\| or \|wL\| is within 1e-3 rad/s of wmax, summed over output sample intervals |
| Final heading | theta at t = 15 s (not wrapped) |

### 4.2 Test cases

Each case uses the parameters in §2.4, changed only by the listed overrides. Each override applies to one run only and must not modify the saved model (SIM-04).

| Test | Overrides | Final error | t₂cm | Path length (straight line) | Wheel-limit time | Final heading |
|---|---|---|---|---|---|---|
| **TC-1 Nominal** | none | 0.00009 m | 8.24 s | 2.543 m (2.500 m) | 0.70 s | 0.5659 rad |
| **TC-2 Goal behind robot** | xg = −1.5, yg = −1.0 | 0.00004 m | 7.31 s | 1.935 m (1.803 m) | 1.23 s | 3.9070 rad |
| **TC-3 Weak motors** | wmax = 4 | 0.47335 m (goal **not reached**) | never | 2.730 m (2.500 m) | 15.00 s (entire run) | −0.2288 rad |
| **TC-4 Low turn gain** | Kw = 1 | 0.00126 m | 8.34 s | 2.639 m (2.500 m) | 0.45 s | 0.0698 rad |

**Additional TC-1 signal checks (from logged internal signals):** peak \|wR\| = 10.00 rad/s, peak \|wL\| = 12.00 rad/s (at the limit), peak v = 0.500 m/s (at the limit), peak \|omega\| command = 2.78 rad/s. The run must end by reaching the stop time, with no errors and no early termination.

### 4.3 Pass criteria

| Test | Primary (behavioral) criterion | Numeric tolerances |
|---|---|---|
| TC-1, TC-2, TC-4 | The robot reaches within 2 cm of the goal before t = 15 s and ends within 2 mm of it | Final error ≤ 2 mm; t₂cm within ±0.05 s; path length within ±0.005 m; wheel-limit time within ±0.03 s; final heading within ±0.01 rad |
| TC-3 | The robot never gets within 2 cm of the goal, and the wheel limit is active for at least 14.9 s | Final error 0.473 ± 0.02 m; final heading −0.229 ± 0.02 rad |
| All | The run uses the settings in §2.5 (or equivalent accuracy) and produces the same structure of named outputs (x, y, theta) and logged signals (v, omega, wR, wL) | — |

**Why TC-3 matters:** with wheels capped at 4 rad/s (0.2 m/s at the rim), the forward-speed demand alone pushes **both** wheel commands past the limit. Once both are clipped, the robot drives straight with no steering at all. It can only turn when the heading error is large enough to pull one wheel back below its limit, so small and moderate heading errors are never corrected. The robot misses the goal and is still 0.47 m away at 15 s, with at least one wheel at its limit the whole time. This is a realistic design flaw (forward-speed demand starving steering authority), and a tool that doesn't model saturation exactly as specified will wrongly show the robot succeeding. It is the main reason the capability spec requires faithful discontinuity modeling (BEH-11, §4.4 Discontinuities, CORE-07).

### 4.4 Reference plot

TC-1 trajectory (described, to keep vendor UI out of this document): starting at the origin facing +y, the robot turns right in an arc of about 0.3 m. It then follows a nearly straight line to (2.0, 1.5), arriving at about 8.2 s and holding position. The path is 1.7% longer than the straight-line distance.

---

## 5. Derived requirements and observations

These come from actually carrying out §3 in the reference tool. **Match** items describe behavior that worked well and should be reproduced. **Improve** items describe friction the new tool should avoid. Each is stated functionally.

| ID | Type | Requirement (what) | Why | Relates to |
|---|---|---|---|---|
| UC-R01 | Improve | When blocks are grouped into a new component, signal names on lines crossing the new boundary must be kept **on both sides**. | In the reference run, names were kept inside the new component but lost on the outside. Recorded outputs then had empty names, and looking up results by name failed until the names were re-applied by hand. | ARCH-01, SIG-02, **proposed ARCH-08** |
| UC-R02 | Match + improve | Component ports created automatically take their names from the signals that cross the boundary. Where a signal is unnamed, use the source element's name rather than a generic numbered placeholder. | Named signals produced good port names (v, omega, wR, wL). Unnamed ones got placeholders (such as "In4") that had to be renamed. | ARCH-01 |
| UC-R03 | Improve | Logging must be switchable on the **signal** the user sees, not only on the output port of the block that produces it. | In the reference run, turning logging on from the line failed, and the setting had to be found on the source port. | SIM-09 |
| UC-R04 | Match | Parameters stored inside the model, scoped to it, saved with it, and readable by any block expression. | All 11 parameters traveled with the model file, and no separate setup script was needed. | DD-01 |
| UC-R05 | Match | Per-run overrides of model-scoped parameters, batched over many runs, that never modify the saved model. | Made TC-1 to TC-4 trivial to run, and they are reproducible from the case table alone. | SIM-04, SIM-06 |
| UC-R06 | Improve | The single-expression math block must document exactly which functions it supports, and flag unsupported ones while the user is editing. | The reference model relies on hypot, atan2, tanh, sin, and cos. Users can't predict support otherwise. | §4.4 User-defined functions, SIM-14 |
| UC-R07 | Improve | Automatic layout must produce readable diagrams for **feedback** structures, with minimal crossings and clear return paths. | Auto-layout of the closed loop was functional but crossing-heavy, and would need manual tidying before review. | ED-01, **proposed ED-11** |
| UC-R08 | Match + improve | The results object exposes outputs both by position and by name. Name-based access must work whether or not the line was explicitly named (for example by falling back to the output port name). | Position-based access worked, but name-based access was fragile (see UC-R01). | SIM-09 |
| UC-R09 | Improve | Notes added to a diagram must be placed where they are visible when the model opens. | The note was placed outside the initial view and only appeared after fit-to-window. | ED-04 |
| UC-R10 | Match | The whole workflow (build, configure, simulate, analyze, export) must be possible **without the GUI**, by script or API. | The entire reference model was built and verified by script. The same path serves CI, regeneration, and AI-agent operation. | ED-05, NFR-11, AI-02 |
| UC-R11 | Match | Diagrams and plots export to image files. | Needed for reviews and documentation. | ED-08, GFX-08 |
| UC-R12 | Match | A live x–y view of two signals during simulation. | The most natural way to watch a planar robot move. | SIM-10, §4.4 Sinks |

### 5.1 Proposed additions to the capability spec

| Proposed ID | Capability (what) | Why it matters | Pri |
|---|---|---|---|
| ARCH-08 | **Signal identity is preserved during restructuring:** grouping, ungrouping, and moving blocks between components keep signal names, logging settings, and links to results on both sides of every boundary. | Refactoring must not silently break analysis scripts or tests. | P1 |
| ED-11 | **Automatic diagram layout** for whole models and individual components, producing readable results for feedback loops and multi-rate structures. | Programmatically generated or refactored models must be reviewable without manual tidying. | P1 |

---

## 6. Planned extensions (growing this into a lifecycle acceptance suite)

Each extension adds new capabilities to test while reusing the same robot and scenarios.

| Ext | Change to the reference model | Capabilities exercised |
|---|---|---|
| E1 | Replace ideal wheels with DC-motor and gearbox physics (voltage in, torque and speed out), connected as physical components | PHY-01, PHY-02, PHY-07, SIM-01 (stiff solver) |
| E2 | Add a mission state machine (Idle → Driving → Arrived → Fault) with a timeout, using temporal logic | SM-01, SM-02, SM-03, SM-05 |
| E3 | Run the controller at a fixed 100 Hz sample rate against the continuous plant (**done**: golden values in §7.5) | CORE-02, SIG-05, BEH-06 |
| E4 | Link each pass criterion in §4.3 to a requirement, and show traceability coverage | REQ-01–03, REQ-05 |
| E5 | Turn TC-1 to TC-4 into automated tests with harnesses and pass/fail assessments, run in CI | VV-01, VV-04, VV-06, DEV-10 |
| E6 | Generate a middleware WASM payload for the controller and wheel-command components, then rerun TC-1 to TC-4 in SIL and PIL with equivalence checks (§7) | CG-01, CG-02, CG-13, VV-02, VV-03 |
| E7 | Measure decision and condition coverage of the saturation logic across TC-1 to TC-4 | VV-07 |
| E8 | Fixed-point version of the controller with range analysis | DT-13, CG-08 |
| E9 | Real-time run against a hardware robot or HIL rig, programmed from the browser (§7) | RT-01–04, RT-09 |

---

## 7. Target deployment and HIL on the middleware platform

*Sources: R4 (middleware repository, `README.md` and `design.md`; requirement IDs in brackets such as [U13] or [BD1] are that repository's own), R2 (sampled-controller runs).*

### 7.1 Why this target, and what it changes

The reference session could not generate embedded code: the code-generation products were not licensed on the Basic plan (§3 step 19). The intended target is not a C toolchain anyway. It is the **middleware device platform**, and that platform already defines how software reaches a board:

- **Boards run a base firmware** (ESP32 / ESP32-S3, Pico 2 (RP2350), i.MX RT1050-EVKB, a Linux node on Raspberry Pi or Kria KD240). The firmware loads **signed WebAssembly payloads** (payload interface, the ABI, version 10) into a two-slot store and runs them on a periodic tick of 10 ms or longer.
- The ESP32-C3, ESP8266 and Pico (RP2040) builds store payloads but **cannot run** them.
- **Each board describes itself:** `sys/info` (chip, ABI, capacity, whether it runs payloads), `sys/manifest` (import groups, buses, sources with their rates and ranges, links, limits, control-module points), and its pin rules [MF1–MF6, CM1, U22].
- **A payload declares named channels**, and a separately signed **binding** decides what each channel connects to on a given node: a local source, a key, a key from one other node, or a control-module driver point. Rebinding needs no re-upload [CH1–CH6, BD1–BD7, MC4–MC6].
- **The browser already programs boards:** a static site using Web Serial (Chrome, Edge) flashes ESP firmware with esptool-js and offers checked UF2 downloads for Picos. It runs the host CLI (`mwctl`) compiled to WASM inside the page, signs payload commits with a non-extractable browser key, uploads and starts payloads, and simulates them on the device runtime compiled to WASM [U1–U3, U13–U15, U19, WB1–WB4, SIL1–SIL17].

So for this tool, **"embedded code generation" means generating a middleware payload**, and **"HIL" means closing the loop through middleware channels and transports**. The requirements below build on what the platform has and name what it still lacks (§7.7).

### 7.2 Configurations: one model, one payload, five ways to run it

```mermaid
flowchart LR
  M["Model (controller + wheel commands)"] -->|"generate"| P["Payload .wasm (ABI ≤ target's)"]
  P -->|"check vs sys/info + sys/manifest"| K{"Fits target?"}
  K -->|yes| S["Sign (browser key or token)"]
  S -->|"upload over Web Serial / gateway"| B["Board: base firmware runs payload"]
  B --- BIND["Signed binding picks what channels connect to"]
  BIND --> C1["SIL: browser runtime + plant in browser"]
  BIND --> C2["PIL: board steps on host command; plant on host"]
  BIND --> C3["HIL-signal: board free-running; plant real-time on host, loop over USB/Zenoh"]
  BIND --> C4["HIL-electrical: board pins ↔ I/O emulator node(s)"]
  BIND --> C5["Field: real motors and sensors"]
```

| Config | Controller runs on | Plant runs on | Loop closes over | Clock | Proves |
|---|---|---|---|---|---|
| SIL | Device runtime compiled to WASM, in the browser | Browser | Memory | Virtual (engine-advanced) | Logic and numerics of the generated payload |
| PIL | Target board, stepped by the host | Browser or Linux host | Serial link or Zenoh, lock-step | Host-driven steps | Numerics on the real runtime and CPU, without timing effects |
| HIL (signal level) | Target board, free-running tick | Browser or Linux node, real time | Serial link (USB) or Zenoh | Target's own | Timing, latency, and integration through real transports |
| HIL (electrical) | Target board | I/O emulator node(s) plus plant | Pins: PWM, GPIO, ADC | Real time | Drivers, pin mapping, and electrical interfaces |
| Field | Target board | The real robot | Physics | Real time | The product |

**Mobile-robot mapping.** The controller and wheel-command components become one payload with a 10 ms tick.

| Model signal | Direction | Payload channel (proposed) | SIL | PIL / HIL (signal) | Field |
|---|---|---|---|---|---|
| x, y, theta | in | `pose`: fixed-length record of 3 values | In memory | Key published by the host plant, e.g. `app/robot/<id>/pose` | Odometry or estimator output (key, or local source) |
| xg, yg | in | `goal`: fixed-length record of 2 values | In memory | Key set from the browser | Same |
| wR, wL | out | `wheel_cmd`: fixed-length record of 2 values | In memory | Key consumed by the host plant | Motor driver: a control-module setpoint point, or PWM plus direction pins driven by the payload |

### 7.3 Requirements: programming the target from a web browser (TGT)

"Basis" names what the platform already provides; "Status" is as of the target commit.

| ID | Requirement (what) | Why | Basis | Status |
|---|---|---|---|---|
| TGT-01 | The whole path from model to running board (generate, check, simulate, sign, upload, bind, start, monitor) works in a desktop browser **from static files**, with no installs and no server for local USB targets. | Zero-install use is the platform's model, and labs and classrooms can't install toolchains. | WB1–WB4, U1–U3 | Platform: exists for payloads. Tool: new. |
| TGT-02 | Boards are recognized when plugged in or granted, with a readiness verdict (ready to update, ready to flash, unknown) and the next step offered, without resetting the board. | Users shouldn't need to know chip families or bootloader modes. | RD1–RD5, WB3 | Exists, but hardware run pending (WB6) |
| TGT-03 | Install or upgrade the base firmware from the browser: ESP through the ROM bootloader, Pico through a checked UF2 download and BOOTSEL, Pico 2 and RT1050 through the A/B updater with confirm and rollback. Image checksums are verified, and the installed firmware and ABI are shown. | A model can't run until the board runs a compatible firmware. | U1, U16, U19, U20, A/B OTA | Partial: BOOTSEL boards aren't visible to Web Serial (RD6), and the A/B update path from the page needs verifying. |
| TGT-04 | Before generating code, read the target's `sys/info`, `sys/manifest`, and pin rules, and check the model's target configuration against them: ABI version and imports, payload capacity, the minimum tick (10 ms), channel and subscription limits (8 on microcontrollers, 16 on Linux nodes), available buses, sources and rates, control-module points, and whether the runtime supports floating point. | Errors should be caught in the tool, in plain language, not as a refused upload or a trap on the board. | MF1–MF6, U22–U25, CM1–CM2, MC5 | Platform data exists. The tool-side check is new. |
| TGT-05 | **Generate a payload from the model** (in place of the unlicensed C generators): a WASM module at or below the target's ABI that imports only what it uses and exports `init` and `tick`. It must have bounded execution per tick (no unbounded loops, no allocation after `init`) and deterministic results. Numeric types are chosen per target: floating point where the runtime supports it, and fixed-point or integer code where it doesn't (for example the integer-only Wire graph, or interpreters built without float). Generated code traces back to model blocks. | This is the target's native deployment unit. Boundedness matches the platform's existing generators. | U9, U29, U36–U37, WR5, wasm-micro `float` feature | New |
| TGT-06 | Verify before upload, in the browser: ABI check, a run of the payload on the device runtime compiled to WASM (SIL, §7.2), a per-tick execution-cost estimate against the period budget, and size against capacity. | Most problems should never reach hardware. | U6, U10, SIL1–SIL17 | Partial: there is no execution-cost budget check yet |
| TGT-07 | **Signed deployment:** commits are signed by a key the browser holds (non-extractable) or a hardware token. The device's trust state is read first, and the upload is refused before sending anything if the device pins another key. Versions only increase. | Only trusted builds may move a robot. | U13–U15, TK…, signed payloads | Exists |
| TGT-08 | Upload with progress, per-chunk integrity checks and retries, then activate and start. Stop on request. Keep the previous image for rollback, and never replace a payload without asking. | Reliable, reversible deployment. | U3, U17, two-slot store | Exists |
| TGT-09 | **Bind per configuration:** model inputs and outputs map to payload channels. A signed binding selects local source, key, remote key, or driver point, so the same uploaded payload runs SIL-equivalent, PIL, HIL, and field configurations by **rebinding only**. | Proves the field build is the tested build: same image hash, different wiring. | CH1–CH6, BD1–BD7, MC4–MC6 | Platform exists. Tool-side generation of bindings is new. |
| TGT-10 | Live monitoring and tuning from the browser: logs, traced signals stamped with target time, and run-time parameter changes. Parameter changes are limited to model-declared ranges, logged, and blocked for safety-limit parameters (SAFE-02). | This is the "external mode" workflow engineers expect (CG-01). | U2, TR1–TR3, serve (ABI 5) | Partial: traces exist for Wire graphs. A parameter-tuning protocol for generated payloads is new. |
| TGT-11 | **Remote targets:** read other nodes through the connected board (read-only), and deploy to networked nodes through the gateway's update gate (authorized updaters, signed commits, replay-safe request IDs). | Robots aren't always on the desk's USB port. | PR1–PR2, gw/sys; Zenoh's WebSocket listener (used by the host-side bridge, WS1–WS3) | Partial: the gateway can't yet serve `gw/sys` over the network (MS6), and the browser has no Zenoh client of its own yet. |
| TGT-12 | **Browser fallback:** where Web Serial is missing (Firefox, Safari, phones), building, checking, simulating, and downloading the payload still work, and the tool says which browsers can write to a board. | Nobody should be locked out of modeling by their browser. | WB2 | Exists in part for Wire |
| TGT-13 | **Browser security:** secure context only (HTTPS or localhost), an explicit user action to grant each port, no automatic flashing, no keys or secrets in URLs or logs, and the site works offline once loaded. | A web page that can move hardware must be conservative. | U14, WB2 | Tool: new |
| TGT-14 | **Reproducible builds:** the same model revision and tool version produce a bit-identical payload. The payload's SHA-256 is recorded with the model revision and appears in every binding and test record. | The deployed binary must trace to a reviewed model. | `payloads/scripts/check-reproducible.sh`; binding names the image SHA-256 (BD1) | New for generated payloads |

### 7.4 Requirements: hardware-in-the-loop (HIL)

| ID | Requirement (what) | Why |
|---|---|---|
| HIL-01 | **One test case, every configuration:** the test cases in §4 run unchanged in SIL, PIL, HIL-signal, and HIL-electrical, with only the binding and plant location switched. Results plot on one time axis for comparison. | Test once, then show that each stage agrees with the one before (VV-03). |
| HIL-02 | **The real-time plant is the model's own:** the robot plant (and later the motor physics, §6 E1) runs in the browser (compiled to WASM) or on a Linux node, at a fixed step no longer than the controller period, locked to wall-clock time, with overrun detection. | The platform's built-in SIL plant is only a lag and a gain. HIL needs the real plant model. |
| HIL-03 | **Loop closure over middleware transports:** plant outputs publish to the payload's input channels, and its output channels feed the plant, over the USB serial link or Zenoh. Records are fixed-length, with a sequence number and a target timestamp. | Uses the same paths the product uses, so integration issues show up early. |
| HIL-04 | **Timing measured and enforced:** per-sample round-trip latency, jitter, missed ticks, and dropped or late messages are measured and reported. The run fails if a configured budget is exceeded. Drops must be detected, because the serial link discards the newest message when its inbox is full. | Timing is what HIL adds over SIL. Silent drops would invalidate results. |
| HIL-05 | **Clock alignment:** target time (the payload clock) and host time are correlated, with offset and drift estimated, so traces from both sides align within one controller period. | Comparing signals across machines needs a common time base. |
| HIL-06 | **Automatic verdicts:** HIL results are compared with the sampled-controller SIL reference at the same rate (§7.5), using the HIL tolerances. The first divergence time and the signals involved are reported. | Pass or fail must be objective and repeatable. |
| HIL-07 | **PIL lock-step mode:** the host advances the payload one tick per command, so on-target numerics are compared with SIL without timing effects. | Separates "wrong numbers" from "wrong timing". |
| HIL-08 | **Fault injection** scheduled by the test case: link loss, added delay, dropped or duplicated messages, a sensor stuck, noisy or offset, actuator saturation, and swapped wheels. | The controller's response to faults is part of the design. |
| HIL-09 | **Safe state on loss of loop:** the generated payload commands zero wheel speed when its inputs are older than a configured timeout (default 3 periods) and when it is stopped or replaced. The base firmware returns outputs to safe defaults when a payload stops or traps. | A HIL rig and a real robot must stop when the loop breaks. |
| HIL-10 | **Electrical HIL:** an I/O emulator node captures the controller's motor outputs (PWM duty and direction) and synthesizes wheel-encoder pulses and sensor signals from the plant state. | Tests pin mapping, drivers, and electrical timing without a moving robot. |
| HIL-11 | **Automation and CI:** HIL runs headless from a script or CI runner with boards attached, launchable from the browser for interactive use. This extends the repository's board-discovery harness (`tests/hil`, which finds boards by USB ID and on the LAN and drives them with `mwctl`). | Regression on real hardware for every change (VV-06, RT-05). |
| HIL-12 | **Evidence per run:** model revision, payload SHA-256, binding record, firmware version and ABI, board ID, tool version, timing statistics, traces, and verdict, saved as one report. | Traceability and certification evidence (REQ-05, NFR-06). |
| HIL-13 | **On-target resource budget:** measure per-tick execution time on the target (using the payload's microsecond clock), memory use, and channel and subscription counts against the manifest's limits. Fail if the per-tick time exceeds a configured share of the period (default 50%). | The 10 ms tick must hold on the slowest supported board. |

### 7.5 Golden results for the sampled controller

Same model as §2, but the controller and wheel-command components execute at a fixed period Ts, holding their outputs between samples. The plant stays continuous, and no transport delay is modeled. These numbers come from the reference session's per-run overrides (§3 step 18).

| Test | Ts | Final error | t₂cm | Path length | Wheel-limit time | Final heading |
|---|---|---|---|---|---|---|
| TC-1 | 10 ms | 0.00009 m | 8.22 s | 2.543 m | 0.69 s | 0.5670 rad |
| TC-1 | 20 ms | 0.00008 m | 8.20 s | 2.542 m | 0.68 s | 0.5680 rad |
| TC-1 | 50 ms | 0.00007 m | 8.15 s | 2.541 m | 0.70 s | 0.5709 rad |
| TC-2 | 10 ms | 0.00004 m | 7.29 s | 1.932 m | 1.22 s | 3.9041 rad |
| TC-3 | 10 ms | 0.47345 m (not reached) | never | 2.730 m | 15.00 s | −0.2287 rad |
| TC-4 | 10 ms | 0.00129 m | 8.33 s | 2.638 m | 0.45 s | 0.0706 rad |

**What this shows:** this controller is not sensitive to sample rate. Going from 10 ms to 50 ms moves t₂cm by 0.07 s and path length by 2 mm. A HIL loop over USB at 10–20 ms therefore has generous margin, and **latency and dropped messages are the main HIL risk, not rate**. HIL-04 and HIL-08 should probe them.

**Proposed tolerances against the same-Ts row:**

| Run | Final error | t₂cm | Path length | Wheel-limit time | Final heading | TC-3 |
|---|---|---|---|---|---|---|
| PIL (lock-step) | ≤ 2 mm | ±0.05 s | ±0.005 m | ±0.03 s | ±0.01 rad | Behavioral criterion of §4.3 |
| HIL (signal or electrical) | ≤ 5 mm | ±0.15 s | ±0.010 m | ±0.05 s | ±0.03 rad | Behavioral criterion of §4.3 |

Where the payload uses 32-bit floats and the reference used 64-bit, the PIL tolerances above still apply. Tighter bit-level agreement is expected only between the tool's own SIL and PIL of the same payload.

### 7.6 Safety requirements for a physical robot (SAFE)

| ID | Requirement (what) | Why |
|---|---|---|
| SAFE-01 | **Arm and disarm:** actuators stay disabled until the user arms them, either explicitly in the UI or with a physical control. Disarm is always one action away, and happens automatically on page close, port loss, or a loop timeout (HIL-09). | A browser tab must never be able to move hardware unintentionally. |
| SAFE-02 | **Hard output limits** (wheel speed, acceleration) are set at deployment and enforced inside the payload, separately from the model's own limits. Run-time tuning can't raise them. | Tuning mistakes must not exceed what the robot can safely do. |
| SAFE-03 | **Emergency stop:** a hardware e-stop input, bound as a digital channel, overrides the controller's outputs at the highest priority. | Standard practice for moving machines. |
| SAFE-04 | **Staged first run:** a reduced-speed, wheels-off-the-ground mode for the first move from HIL to field, which the user must explicitly leave. | Catches swapped wheels and sign errors safely (HIL-08). |
| SAFE-05 | **Only signed bindings to actuators:** on a claimed board, a binding that connects a channel to actuator pins or driver points must be signed. | Prevents an unsigned change from re-routing outputs. |

### 7.7 Platform gaps to close (middleware backlog)

These are requirements on the target platform, not on the modeling tool. The tool depends on them.

| ID | Gap | Needed by | Repository reference |
|---|---|---|---|
| GAP-01 | Show on hardware that a board behaves as its simulation (multi-rate graph with ADC and PWM on a Pico 2) | HIL-06, TGT-06 | MS10 (not run) |
| GAP-02 | Write and run from Chrome on real boards (Pico 2, ESP32-S3) | TGT-01, TGT-02 | WB6 (not run) |
| GAP-03 | Program boards in BOOTSEL mode from the page (WebUSB or a guided drag-and-drop with verification) | TGT-03 | RD6, U20 |
| GAP-04 | External-step mode: a host-driven tick for PIL lock-step | HIL-07 | The tick is free-running from `set_tick` |
| GAP-05 | Wheel-encoder input: a pulse or quadrature counter source, or a documented limit for edge counting in a payload | HIL-10, field | No counter or quadrature input appears in the ABI at this commit |
| GAP-06 | PWM output capture and readback on an I/O emulator node | HIL-10 | Not in the ABI at this commit |
| GAP-07 | Safe outputs when a payload stops, traps, or is replaced (verify current behavior, and specify it) | HIL-09, SAFE-01 | To verify |
| GAP-08 | A parameter-tuning protocol for generated payloads (declared, ranged, logged) | TGT-10, SAFE-02 | Only Wire-graph traces exist (TR1–TR3) |
| GAP-09 | The gateway serves `gw/sys` over the network, so browsers can deploy remotely | TGT-11 | MS6 (`Service::run_with` unimplemented) |
| GAP-10 | Floating point on interpreter-only boards (the small interpreter's `float` feature), or a documented integer-only target class | TGT-05 | wasm-micro WM1 (`float` optional) |

---

## 8. Provenance record

| ID | Source | Notes |
|---|---|---|
| R1 | Analyst-designed reference model (§2) | Original. Standard differential-drive kinematics and a proportional go-to-goal law from general engineering knowledge. |
| R2 | Reference-tool session: MATLAB Online (Basic), MATLAB R2026b Update 2 with Simulink, 2026-11-30, run under the account owner's sign-in at their direction | Used to build and simulate R1, produce the golden values in §4 and §7.5 (sampled-controller runs by per-run overrides, with the saved model left unchanged), and make the observations in §5. A code-generation attempt in the session reported that the code-generation licenses were unavailable (§3 step 19). The model is saved in the account owner's cloud drive and not included here. |
| R3 | `model-based-engineering-spec.md` v0.1 | Capability IDs referenced throughout. |
| R4 | [`jvishnefske/middleware`](https://github.com/jvishnefske/middleware) at commit `98f9ef2` (2026-11-29): `README.md`, `design.md`, `tests/hil/boards.py`, `src/wasm_abi.rs` | The account owner's own repository. It is the target platform, so referring to its internals involves no clean-room concern. Bracketed IDs in §7 (such as [U13]) are its requirement IDs. |

---

*End of document.*