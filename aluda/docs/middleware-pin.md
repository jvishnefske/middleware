# Middleware ABI pin

aluda payloads run inside [`jvishnefske/middleware`](https://github.com/jvishnefske/middleware)
(checked out as a sibling directory, `../middleware`). **We pin the
contract, not a commit**: the workspace builds against whatever
`../middleware` checkout is present (CI tracks its `main`), and this file
records the ABI surface aluda is written against. If the constants below
change upstream, that is a contract break and must be handled per the
upgrade policy — a stale commit hash alone is not.

## Pinned contract (ABI 10)

From `../middleware/src/wasm_abi.rs`:

| Constant | Value | Where |
| --- | --- | --- |
| `ABI_VERSION` | `10` | `src/wasm_abi.rs:217` |
| `MAX_MESSAGE` | `512` bytes | `src/wasm_abi.rs:233` |
| `FUEL_PER_CALL` | `1_000_000` | `src/wasm_abi.rs:241` |
| `MIN_TICK_MS` | `10` | `src/wasm_abi.rs:244` |

The ABI is append-only by design: each revision is a superset of the
previous one, and the runtime checks imports by name and signature, so a
payload built for revision `n` loads on firmware implementing `>= n`.
aluda emits against revision 10 (which added the `manifest` import).

## Build-dependency policy

- **Build (payload-side) deps are limited to** `wire-core` and
  `state-table` — both `no_std + alloc`, suitable for code that ends up
  inside a payload or its toolchain.
- **`wasm-host` and `payload-sim` are dev/SIL-side only**: they host and
  simulate payloads for acceptance testing and must never be linked into
  payload-producing code paths.
- **`middleware` itself is admitted for `loader::{binding, sha256,
  trust}` only** — all always-built, pure, `no_std` modules. Two crates
  use it: `aluda-codegen-wasm` (the native build driver) and
  `aluda-payload-image` (the `no_std` crate that produces an image by
  patching the template, and the only payload-producing code a browser
  runs). `middleware/trust` appears in `aluda-payload-image`'s
  **dev**-dependencies alone, so that the P-256 commit-signature
  contract can be asserted against middleware's own verifier without
  linking `ed25519-dalek` or `p256` into anything that ships.
  `image_production_is_pure` is the guard that keeps the browser-side
  crate's dependency list to those two and keeps `std::fs`,
  `std::process` and friends out of it; it is `no_std`, so this is
  structural rather than a convention.

## The parameter block (M8)

The image's seven controller parameters live in one contiguous 56-byte
block of its own `data` section, little-endian `f64`s in
`aluda_payload_image::PARAM_NAMES` order, read once at `init` behind
`core::hint::black_box`. That is what lets a browser produce a payload
with no compiler: `aluda_payload_image::patch` rewrites those 56 bytes
of a prebuilt template, and the native build driver calls the same
function (`docs/payload-image.md`).

**Nothing in the pinned ABI 10 contract changes.** Same three
`DataKind::Bytes` channels, same `mw.channels` custom section, same
message-driven shape with no `set_tick`, same fixed 64 KiB linear memory
and 16 KiB shadow stack, same locked `libm` pin. The image grew 10,453 →
10,667 bytes (+2.0%) and `aluda build` now compiles one image instead of
three. Fuel stays inside the RL-019 per-call budget
(`sil_fuel_within_budget`).

The reason this is recorded here and not only in `docs/payload-image.md`
is the upgrade policy below: a middleware ABI bump now has to regenerate
*the template*, and `aluda_codegen_wasm::build_template` refuses to emit
an artifact whose parameter block it cannot locate exactly once — so an
ABI or toolchain change that perturbs the layout fails the build rather
than producing images that silently ignore their parameters.

## Upgrade policy

A middleware ABI bump (any change to `ABI_VERSION` or the constants
above) requires:

1. Regenerating all aluda payloads against the new ABI.
2. Re-running the full SIL/HIL acceptance spine (see `design-rust.md`,
   areas `AL-SIL-*` / `AL-HIL-*`) before any deployment.

## Snapshot at time of writing

- Date: 2026-11-30
- `git -C ../middleware rev-parse --short HEAD` → `7c085b7`
- `wire-core` version: `26.11.25` (path dep, compiles cleanly from this
  workspace as `cargo check -p aluda-lower`)

This hash is informational — a record of what was on disk when this
contract was written down — not a pin.

A local `../middleware` checkout may sit on a feature branch rather than
`main` (it did when this was written: `fleet/phase1`). The ABI contract
above is stable across that, but *newly landed* upstream features can be
absent locally while CI, which checks out the default branch, has them —
`wire-core`'s `Op::Atan2`/`Op::Tanh` (merged as `b37359e`) is the current
example, and it is what gates the generic expression-lowering route in
`aluda-lower`. `.claude/workflows/aluda-gate.js` checks for exactly this
drift; when a path-dep feature seems missing, check the sibling
checkout's branch before suspecting the code.

## The Nix build

`flake.nix` builds the web app and its container image
(`packages.*.aluda-app-dist`, `image-aluda-app`) in a sandbox, where there
is no sibling checkout to track. There the middleware tree is a flake
input and `flake.lock` records one revision of it; `nix flake update
middleware` moves it. That is a build input being reproducible, not a
second compatibility contract: the contract is still the table above, and
cargo, CI and every test still build against `../middleware` as checked
out. The same revision supplies the page's `mw-deploy.js`
(`nix/mw-deploy.nix`), so the bundle and the constants the page was
compiled against come from one tree.

## Spec alignment

Use-case spec v0.3 §7.1 ("What the target is, and the contract it is pinned to", RL-007) now states this same contract normatively — ABI 10 (append-only), `mw.channels` v1 (16 channels, names 1–24 of `a-z0-9_`), 512-byte messages, 1M fuel per call, 10 ms minimum tick — plus the upgrade policy and the clarification that TGT-10's "ABI 5" refers to the `serve` import's introduction revision, not a separate protocol.

## What the payload pipeline consumes (M2a)

The shared-core payload generator (`aluda_lower::payload_gen` +
`aluda-codegen-wasm`) builds against these middleware surfaces:

- **mw-payload SDK ABI**: generated crates depend on the payload SDK at
  `../middleware/payloads/sdk` and export the ABI-10 entry points; the
  runtime's name-and-signature import check is what makes the append-only
  guarantee usable.
- **`mw.channels` v1**: each image declares three channels — `pose` (in,
  24 bytes), `goal` (in, 16 bytes), `wheels` (out, 16 bytes), all
  `DataKind::Bytes` — bound at load time to the keys `robot/pose`,
  `robot/goal`, `robot/wheels`.
- **`Binding` bytes**: `aluda-codegen-wasm` encodes a
  `middleware::loader::binding::Binding` (channel → key map plus the
  image's SHA-256) as `binding.bin`; the same bytes drive the in-process
  `wasm_host::Payload::instantiate_bound` in SIL tests and `mwctl bind`
  on hardware.
- **Reproducibility wrapper**: builds reuse the upstream
  `../middleware/payloads` release recipe (opt-level `z`, lto, abort,
  strip, fixed memory layout, `--remap-path-prefix`) with the vendored
  multi-root `scripts/rustc-stable-metadata.sh` as `RUSTC_WRAPPER`, so
  the emitted `payload.wasm` is byte-identical across checkout paths;
  `manifest.json` records the provenance (artifact SHA-256s, `rustc
  -Vv`, baked parameter bit patterns, pinned `libm`).

## What the SIL harness consumes (M3)

The lock-step SIL harness (`aluda-sil`, traceability area `AL-SIL-*`)
runs the emitted images in-process against the `aluda-sim` plant through
these `wasm-host` surfaces:

- **`Payload` lifecycle**: `Compiled`/`Payload::instantiate_bound`
  loads `payload.wasm` with the image's decoded `Binding` and `Limits`;
  `deliver` pushes `robot/goal` once and then one `robot/pose` per
  controller sample, collecting the payload's `robot/wheels` publishes
  (`Pull`); `tick` is driven on the same 10 ms cadence the firmware
  would use. Every `w_r`/`w_l` sample is bit-compared against the host
  reference `aluda_robot_core::controller_step` — rung C3.
- **`FuelStats` semantics**: `fuel_stats()` reports per-run metering —
  `calls` (payload entries), `max_call` (the most expensive single
  call), `total`. The budget is **per call**, matching the host's
  `FUEL_PER_CALL = 1_000_000` (RL-019): SIL fails a run whose
  `max_call` exceeds `aluda_sil::FUEL_BUDGET` and warns above
  `FUEL_WARN` (half). `total` is informational.
- **Shared `Binding` bytes**: the exact `binding.bin` bytes that
  `instantiate_bound` consumes in SIL are what `mwctl bind` consumes on
  hardware — one artifact, two loaders — so a SIL pass exercises the
  same channel→key map and image SHA-256 that deployment will.

Per the build-dependency policy above, `wasm-host` stays SIL-side:
`aluda-sil` is a dev/test crate and is never linked into
payload-producing code paths.

## What the HIL harness consumes (M5)

The out-of-process HIL harness (`aluda-hil`, traceability area
`AL-HIL-*`) deploys a signed image onto a real `mw-posix-node` process
and closes the control loop over a serial link. It consumes these
middleware surfaces:

- **`mw-posix-node` environment contract**: the node is launched with a
  cleared environment plus `MW_POSIX_NODE_STATE` (fresh per-run state
  directory), `MW_POSIX_NODE_NODE_ID` (16 hex digits),
  `MW_POSIX_NODE_LOCAL_SERIAL` (its end of a `socat` PTY pair), and
  `MW_ZENOH_ROUTER` — required: the node refuses to start without a
  reachable router, so the rig opens an in-process Zenoh listener
  (`middleware::zenoh::ZenohTransport` on a loopback port) that must
  outlive the node.
- **`mwctl` verbs over `--port`**: deploy is the product's own tool end
  to end — `key new` (a dev seed in the run directory; the one portless
  invocation), then `trust claim`, `bind`, `upload --key --start`, and
  `info` polling, each run as `mwctl --port <host PTY> --timeout 2000
  ...` until `info` reports `payload status: running`.
- **Serial frame protocol for host pub/sub**: `mwctl` can send requests
  over a serial port but cannot *publish* on a key, and the HIL loop is
  pure pub/sub. The harness therefore speaks the base firmware's frame
  protocol (`middleware::serial::frame`) directly on the host PTY:
  `robot/goal` and `robot/pose` go down as `Frame::Publish`, and the
  payload's `robot/wheels` publications come back the same way because
  the posix-node broadcasts payload publications to every serial link.
- **Binding reuse**: `mwctl bind` is driven from the same channel→key
  map (`pose`/`goal`/`wheels` → `robot/pose`/`robot/goal`/
  `robot/wheels`) and the same `payload.wasm` whose SHA-256 the
  committed `binding.bin` records — the contract SIL already exercised
  in-process is what gets signed into `sys/payload/bind` on the node.

**Retry semantics the rig depends on.** `mwctl` gives each *request*
one correlation id which every attempt carries, so a reply that arrives
after its attempt's timeout still settles the request. The rig relies on
this: both `bind` and `commit` are replay-protected on the node (a
binding version above the last; a second commit meeting an idle
loader), so a resend under a fresh id would be refused and the real
answer thrown away — an intermittent `Denied` or "CRC-32 mismatch" on a
rig that works. It landed in middleware as "mwctl: a resend reuses its
request's correlation id"; the diagnosis is `docs/fleet-rung.md` §6.1.
A middleware checkout older than that commit makes this rig flaky under
load, and nothing on the aluda side can compensate for it.

**Rung placement.** Out-of-process HIL is rung **C5**: the plant runs on
a wall clock (Ts = 10 ms real time over a real link), so results are
judged against the §4.2 goldens within the normative §7.5 HIL tolerances
(`C5_HIL`), with HIL-04 latency/period/staleness statistics and a HIL-12
evidence record per run. Rungs **C3/C4 stay in-process**: per-tick
bit-identity against the host reference and RL-019 fuel metering live in
`aluda-sil` under `wasm-host`, because the node does not report fuel over
the serial protocol and wall-clock scheduling precludes bit-exact traces.

## What the C6 harness consumes (M7)

The remote-deploy harness (`aluda deploy`, `aluda-hil`'s `mesh`/`ctl`/
`link` modules, traceability area `AL-FLT-*`) puts the same signed image
on a **remote** `mw-posix-node` through a mutual-TLS Zenoh router. On top
of everything the M5 section lists, it consumes these middleware
surfaces:

- **`mwctl --features zenoh`**: the feature is **off by default**, and
  merely checking that the binary exists is not enough — a `mwctl` built
  without it fails at the point of use with "this mwctl was built without
  Zenoh". The harness builds `mwctl` *with* the feature for both rungs
  (one shared `middleware/target/debug/mwctl`, and the feature changes
  nothing about `--port`) and then **probes the capability** without
  dialling anything, by running a `--zenoh` command whose
  `--zenoh-tls-dir` cannot resolve: with the feature, `mwctl` fails on
  the missing `ca` before it opens a session. The options consumed are
  `--zenoh <tls locator>`, `--zenoh-tls-dir <dir>`, `--node <16 hex>` and
  `--timeout <ms>`, which together are the whole C6 argv prefix. The C5
  prefix (`--port <PTY> --timeout 2000`) is unchanged and pinned token
  for token by `c5_argv_is_unchanged`.
- **`mwctl` verbs over the mesh**: `info`, `bind`, `upload --key
  --start`, `binding`, and `request sys/node/status`. Two absences are
  part of the contract. `trust claim` is refused over Zenoh client-side
  *and* denied by the router ACL, so claiming is out of band
  (`docs/fleet-rung.md` §4). `trust info` is not served over the mesh by
  a posix node at all — it is not in the gateway's default allowlist, it
  is not routed straight to the controller, and `gw/sys` classifies
  everything under `sys/trust/` as `Never` — so the claim check reads the
  node's own record on `sys/node/status`
  (`mw_gateway::provision::NodeRecord`: `key=value` lines, append-only,
  with `claim=` and `pinned=`).
- **`MW_ZENOH_TLS_DIR` on the node**, plus `MW_ZENOH_ROUTER=tls/…` and
  `MW_ZENOH_LISTEN` left unset so the node is a pure client of the
  router. The credentials layout is middleware's, not ours: exactly `ca`
  (the root), `cert` (leaf **then** issuing CA, concatenated) and `key`,
  PEM, in one directory — the layout `mwctl::zlink::tls_from_dir` and
  `MW_ZENOH_TLS_DIR` both require. `middleware::zenoh` refuses a TLS path
  containing `#`, `;`, `=`, `|`, `"` or `\` (TLS parameters ride in the
  endpoint string), and sets `verify_name_on_connect=true` on every
  `tls/` endpoint, so a router certificate reached at
  `tls/127.0.0.1:<port>` must carry `IP:127.0.0.1` as a SAN.
- **`MW_GATEWAY_DOWNLINK` on the node** (`app/robot/pose,app/robot/goal`;
  at most 8 filters), and the **`app/**` bridging rule** that makes it
  necessary. `gateway::bridge`'s `uplink` keeps `sys/log`, handles
  `disc/<kind>` beacons, publishes keys below `app/` to the cluster, and
  refuses everything else as `NotBridged`. aluda's committed channel keys
  (`robot/pose`, `robot/goal`, `robot/wheels`) are not under `app/`, so
  C6 binds the same three channels to `app/robot/pose`,
  `app/robot/goal` and `app/robot/wheels`; with no namespace configured
  the device's `app/<rest>` is the cluster's `app/<rest>`
  (`KeyMap::flat`).
- **`MW_GATEWAY_SYS_ALLOW` on the node**, optionally extended with
  `sys/payload/binding`. The router ACL already admits
  `@mw/node/*/sys/payload/binding` for a `tool-*` subject, but the
  gateway forwards only what its allowlist names (at most 8 keys).
  Without it the C6 evidence record's `node.payload_sha256_confirmed` is
  `null` rather than the digest the node confirmed — honest, but a weaker
  record.
- **Pub/sub through `middleware::zenoh` directly** for the plant loop:
  `SessionConfig::new().client().connect(<tls locator>).client_tls(…)`,
  then `Publisher::publish` and a `ZenohSubscriber`. Client, not peer:
  Zenoh 1.10 does not relay between two peers of one router and the node
  is a peer, so a peer-mode operator session cannot reach it. A client
  also fails `open` when it cannot reach its endpoint, which is what
  makes "the router refused these credentials" a diagnosis rather than a
  timeout. The payload bytes are the Zenoh payload; sender, sequence and
  stream ride in the attachment, so a 16-byte wheels publication is 16
  bytes on the wire.
- **The router's own configuration**,
  `deploy/zenoh/mtls/zenohd.json5`, consumed as *data*: the C6 test rig
  derives its router config from that file (substituting its own
  per-run client CNs and adding two rules for `app/robot/**`, because the
  shipped ACL lets a tool subscribe but never publish) and fails loudly
  if the anchors it needs are no longer there. A silent substitution miss
  would give a router that completes the handshake and then denies every
  key.

**Prerequisite, landed.** Signed `sys/loader/*` and
`sys/payload/bind|start|stop` over Zenoh need the middleware change
"posix-node: a signed deploy straight off the mesh", now on `main`, which
routes the deploy keys straight to the node's controller and gates them
on the device's own signature. Before it they were `Denied`, because a
Zenoh query carries no authenticated principal and the gateway's update
gate refuses a non-updater caller (`docs/fleet-rung.md` §7). This
workspace tracks middleware `main` with no commit pin, so the C6 tests
are what would report a regression here.

**Rung placement.** Remote HIL is rung **C6**: one rung above C5, same
image bytes, same golden file, same plant loop, with the three *timing*
tolerances widened by measurement (`C6_MESH` in
`crates/aluda-hil/src/verdict.rs`; the numbers and what they were
measured from are in `docs/fleet-rung.md` §4).

## What the browser consumes (M8, and M9's endpoint)

The page links **no** middleware Rust beyond what the payload pipeline
already does: `aluda-app` depends on `middleware` with default features
only, for `loader::keys` — the well-known key constants, so the page's
own endpoint-allowlist check (`aluda_app::remote::DEPLOY_KEYS`) names the
same constants the endpoint's `mw_wsgw::policy::DEPLOY` and the node's
`mw_posix_node::sysnode::DEPLOY_KEYS` do, instead of six strings typed
again. That stays inside the build-dependency policy above: nothing that
hosts or simulates a payload, and nothing that needs a socket.

Everything else the browser consumes is **JavaScript**, and it arrives as
the hand-copied `mw-deploy.js` bundle — middleware's own
`web/src/deploy/index.ts` built by its `npm run build:deploy` (one
self-contained ES module, because trunk has no bundler). `README.md`
lines 122–125 say how to copy it. aluda's whole side of that boundary is
`crates/aluda-app/aluda-deploy.js` plus the extern block in
`crates/aluda-app/src/deploy.rs`, and it contains **no protocol**.

What the page calls into the bundle, by name:

| from the bundle | what it does |
| --- | --- |
| `capabilities()` | `webSerial` / `jspi` / `secureContext`, read every frame |
| `deploy({ image, binding, onEvent, passphrase, algorithm })` | the whole signed upload over Web Serial: `trustedUpload`, `planUpload`, `signImage`, `installBinding`, the IndexedDB key store |
| `deploy({ …, port })` | **the same function** over any byte-stream port — which is how the endpoint is reached, with no second implementation of the upload |
| `wsgwPort({ baseUrl, node, token })` | **M9.** `web/src/mesh/wsgw.ts`: the ticket exchange, the WebSocket, the `hello`/`ready` envelope, and the endpoint presented as that `PortLike` |
| `wsgwMonitor({ baseUrl, node, token, onPublish, onClosed })` | **M9.** the same session as a live telemetry subscription, with `probe()` for one measured round trip |
| `OidcSession({ issuer })` | **M9.** the device-grant sign-in, held in memory for the life of the page with no refresh token |

**The bundle has to be rebuilt for M9, and today's one is not enough.**
`vite.deploy.config.ts`'s entry is `web/src/deploy/index.ts`, which
exports `capabilities`, `deploy` and its types — and **not** `wsgwPort`,
`wsgwMonitor` or `OidcSession`. Until those are re-exported from that
entry (or given one of their own), a page pointed at a remote node gets a
terminal `failed` event naming the missing export and how to rebuild it.
That is deliberate and it is the rule the extern block states: a bundle
that is absent, or present but too old, is a property of how the page was
built and never an unsupported-browser report.

What the page relies on about the endpoint itself is pinned as data in
`aluda_app::remote`, from `middleware/docs/wsgw.md`: the node-id shape,
the https-or-localhost rule a bearer may be posted over
(`web/src/trust/oidc.ts` `urlOk`, itself mirroring `auth.rs`'s
`check_url`), the refusal wordings that distinguish an expired sign-in
from a dropped link, and §7's measured figures. Three tests assert those
against the sibling checkout rather than trusting them
(`the_sign_in_wordings_are_middlewares`,
`the_measured_endpoint_figures_are_the_pinned_ones`,
`the_deploy_keys_are_middlewares_own_constants`), so an upstream
rewording or re-measurement fails here instead of leaving the pane
quoting a number nobody measured.

**Not consumed, on purpose:** `mw_wsgw::policy::classify` — the families
the endpoint refuses outright (`sys/trust/**`, `sys/fw/**`, `sys/os/**`,
`sys/cert/**`). That rule is the endpoint's authority and is tested
there; a copy in a page would read as a decision this side gets to make,
and `sys/trust/claim` needs physical presence either way
(`docs/fleet-rung.md` §4).
