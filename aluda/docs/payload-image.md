# The payload image without a compiler

M8 puts `aluda-app` in a browser and deploys from it. That needs one
thing the pipeline could not do: turn a model into `payload.wasm` inside
a page. This document records how, why the alternatives were rejected,
and the measurements that decided it, so the decision is not
re-litigated from the premise it was proposed with.

The short version: **the generated payload keeps its seven controller
parameters in one contiguous 56-byte block of its own data, and
producing an image for a parameter set is rewriting those 56 bytes.**
That rewrite is `aluda_payload_image::patch` — `no_std`, no filesystem,
no subprocess — and the native build driver calls the same function as
the browser, so a browser-made image and a natively-made one are the
same bytes rather than merely equivalent ones.

---

## 1. The problem, precisely

`aluda_lower::payload_gen` emits a detached `no_std` crate that links
`aluda-robot-core` — the same controller the simulator runs, which is
why rung C3 bit-identity holds by construction — and
`aluda_codegen_wasm::build_set` turned that source into
`payload.wasm` by running `cargo` and `rustc` against a crate it wrote
to disk.

Splitting the pure source generation from the process-and-filesystem
driver is necessary (`payload_gen::generate` is the only part that
touches `std::fs`) but **not sufficient**: a page that can emit Rust
source still cannot compile it. Something has to produce wasm.

Three candidates. Each was measured rather than argued.

---

## 2. Rejected: emit wasm straight from the IR

Emit `payload.wasm` from the lowered IR with `wasm-encoder`, bit-for-bit
or semantically equal to the rustc-built image.

This fails on the one property the ladder exists to establish.
`aluda_robot_core::controller_step` calls **six `libm` kernels** —
`sqrt`, `atan2` (twice), `sin`, `cos`, `tanh`, `fabs`. Rung C3 asserts
that the payload's wheel-command *bit patterns* equal the host
reference's on every tick. A hand-written emitter would have to
reproduce `libm` 0.2.x's polynomial kernels exactly, in hand-emitted
wasm, and keep doing so across every `libm` bump — and the ABI 10 import
set is fixed, so the kernels cannot be imported from the host instead.

That is not a hard engineering problem to be budgeted for; it is the
*opposite* of what C3 is for. Today the payload and the reference are
one implementation compiled twice, so identity is structural. An
independent emitter makes them two implementations whose agreement must
be established numerically, kernel by kernel, forever. Rejected on
correctness and maintenance, not on effort.

For scale: the controller's own logic is a few hundred bytes of the
10,667-byte image; the rest is kernels and the ABI shim.

---

## 3. Rejected: rewrite the image's parameter constants

Keep the existing build, then produce a new image by finding the
parameters' bit patterns in a built image and overwriting them. The
appeal is real: the parameters *are* in there as `f64.const`
immediates, and the three reference images are nearly identical.

Measured on the three reference sets built the old way
(`opt-level = "z"`, `lto`, `strip`, one codegen unit):

| pair | sizes | differing bytes |
| --- | --- | --- |
| `default` vs `wmax4` | 10,453 / 10,453 | **8** |
| `default` vs `kw1` | 10,453 / **10,443** | 7,263 |

`wmax4` looks like a vindication: eight differing bytes, one in each of
eight inlined `f64.const` immediates (`12.0` and `4.0` share seven of
their eight bytes). But building a sentinel-parameter image and
substituting found two failures that kill the approach:

1. **The optimizer folds *derived* constants.** Substituting the seven
   parameters into a sentinel template left 24 bytes wrong for
   `default` and 28 for `wmax4`, in four six- or seven-byte runs. Those
   are the four `-wmax` sites: `clamp(w, -wmax, wmax)` puts the
   *negation* in the image as its own constant, and a pattern search for
   `wmax` never sees it. Negation is discoverable; the next derivation a
   future rustc invents is not. A patcher that silently misses one
   produces an image running a parameter the operator never chose.

2. **`kw = 1.0` has nothing left to rewrite.** LLVM folds `fmul x, 1.0`
   to `x` — a value-preserving simplification it is entitled to make —
   so the `kw1` image is ten bytes *shorter* and structurally different.
   `kw1` is not an exotic input: it is TC-4, one of the three reference
   sets, and `golden/robot.toml` has a column for it.

So the claim "a browser-generated payload is byte-identical to the
native build of the same model" (AL-WEB-03) is *false* under this
design, for a parameter set the repository already ships. Rejected on
measurement.

---

## 4. Chosen: the parameters are image data

The generated payload stops letting its parameters be folded. They
become one `static [u64; 7]` of exact bit patterns, read once at `init`
through an optimization barrier:

```rust
static PARAM_BITS: [u64; 7] = [ /* r, track, kv, kw, vmax, wmax, rho_gate */ ];

fn baked_params() -> CtrlParams {
    let bits = core::hint::black_box(&PARAM_BITS);
    CtrlParams { r: f64::from_bits(bits[0]), /* ... */ }
}
```

Then there is exactly one place in the image where a parameter lives,
the same place for every parameter set, and producing an image is
writing 56 bytes into it. `aluda_payload_image` is that whole job:
`locate` finds the block, `patch` rewrites it, `standard_binding`
encodes the `binding.bin` that goes with it. The crate is `#![no_std]`
with `alloc`, so it has no filesystem or process API available to it at
all — "pure" is structural, not a claim (AL-WEB-01), and it builds for
`wasm32-unknown-unknown` (AL-WEB-02).

`aluda build` now compiles **one** image, the template, and patches it
three times. `aluda template -o DIR` emits just the template, which is
what the browser build ships beside the page.

### Why a barrier is needed, and what guards it

`black_box` is documented as a best-effort hint, so relying on it for
correctness needs a guard, not a hope. Three gates cover it, and each
fails loudly:

* `aluda_codegen_wasm::build_template` runs `locate` on the compiled
  artifact and **refuses to emit it** unless the block is present
  exactly once. A toolchain that folds the block away fails the build.
* `patched_image_runs_the_patched_parameters`
  (`crates/aluda-codegen-wasm/tests/payload.rs`) loads each patched
  image under `wasm-host` and asserts the wheel commands match
  `controller_step` with *those* parameters, with a check that the three
  sets disagree for the chosen pose so the assertion cannot pass
  vacuously.
* the SIL rung C3 gate runs the patched images against the host
  reference per tick for TC-1/2/3/4. An image ignoring its parameter
  block diverges on the first tick of `wmax4` or `kw1`.

`core::ptr::read_volatile` was measured as the alternative barrier
(guaranteed semantics, at the cost of one `unsafe` block in generated
code that currently `forbid`s it). It produced a 10,681-byte image
against `black_box`'s 10,667 — the barrier is not where the cost is, so
the safe one was kept. If a future toolchain defeats `black_box`, the
three gates above say so and `read_volatile` is the documented fallback.

### The equivalence check

`template_patching_equals_a_baked_build` is the CI check that the two
paths agree. For each reference set it builds the image **both** ways —
`patch(template, params)`, and `build_baked`, which compiles a crate
with that set's parameters in its source — and compares them byte for
byte. `build_baked` exists only to be that oracle; nothing deploys a
baked image.

It passes for all three sets, `kw1` included. That is the direct
refutation of §3 restated as a merge gate: with the parameters out of
the optimizer's reach, compiling them and patching them are the same
thing.

---

## 5. What it cost

| | before (folded constants) | after (patchable data) |
| --- | --- | --- |
| `payload.wasm` | 10,453 bytes | **10,667 bytes** (+214, +2.0%) |
| images compiled per `aluda build` | 3 | **1** |
| wasm functions | 21 | 21 |
| `wasm-host` fuel, `max_call` | within the 1,000,000 RL-019 budget | within it, `sil_fuel_within_budget` green |
| rung C3 TC-1/2/4 goldens | match | match, unchanged |
| upload steps over serial (512-byte chunks) | 22 | 24 |

214 bytes is the whole price of making an image patchable. Getting there
needed one change outside the generator, and it is worth recording
because the first attempt cost **24.9 KB**:

> `f64::clamp` asserts `lo <= hi`. With the limits as literals the
> optimizer discharges that assertion; with them read from the image's
> own data it cannot, the assertion survives, and it drags `core::fmt`'s
> panic formatting into the payload. Measured: 10.5 KB → **35.4 KB**,
> 21 → 55 functions, and a new `table`/`elem` section — the signature of
> format vtables. `aluda_robot_core::held` writes the comparison out
> instead. It is bit-identical to `clamp` wherever `clamp` is defined
> (`lo <= hi`), NaN and signed zeroes included — pinned by
> `held_is_bit_identical_to_clamp` — and it is the normative method's own
> `min(max(..))` shape (`robot-simulation-use-case.md` v0.3 §2.3).

The ABI 10 contract (`docs/middleware-pin.md`) is untouched: same three
`DataKind::Bytes` channels, same `mw.channels` section, same message-driven
shape with no `set_tick`, same fixed 64 KiB linear memory and 16 KiB
shadow stack, same locked `libm` pin (determinism rule K).

---

## 6. Provenance

Every `manifest.json` now records how its image was made:

```json
"provenance": {
  "kind": "patched",
  "template_sha256": "ff2121ac…",
  "param_block_offset": 9641,
  "param_block_len": 56
}
```

so an evidence record can name the template an image came from and the
exact bytes that were changed in it. A baked oracle image says
`{ "kind": "baked" }` and is never deployed.

---

## 7. What this does not change

* The ladder. C1/C3/C5/C6 run from one scenario source and one golden
  file, and the browser-made image goes through the same SIL rung C3
  gate as the native one — `ALUDA_SIL_WASM=<dir>` points the harness at
  any `aluda build -o` root, so proving a browser-path image is running
  the existing gate on it, not a new gate.
* The determinism rules. No `target-cpu`, transcendentals via `libm`
  only, fixed accumulation order, equality on bit patterns.
* `mwctl` as the deploy tool for C5/C6. The browser path is a *fourth*
  way to get bytes onto a node, beside the PTY and the mesh; it does not
  replace the subprocess seam that makes the HIL evidence worth
  anything (`docs/fleet-rung.md` §5.1).
