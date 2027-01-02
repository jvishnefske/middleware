# Aluda: Model-Based Development for Robotics and Control Systems

**Define your system in TOML. Simulate it deterministically. Build and deploy wasm payloads through a SIL/HIL spine.**

Aluda is a model-based development (MBD) environment implemented as a Rust workspace. Engineers describe components, signals, and state machines in a TOML system model, run them through a deterministic simulation kernel, and lower them to reproducible wasm payloads that execute on the middleware runtime — verified lock-step in software-in-the-loop (SIL) and on real nodes in hardware-in-the-loop (HIL).

## Quick Start

```bash
# Enter the dev shell (pinned Rust toolchain, wasm32 target, trunk)
nix develop

# Run the full test suite (includes the requirement-traceability guard)
make test            # = nix develop -c cargo test --workspace

# Lint with warnings denied
make lint            # = nix develop -c cargo clippy --workspace --all-targets -- -D warnings

# Run the CLI
nix develop -c cargo run -p aluda-cli -- --help

# Build the wasm targets (sim kernel + egui app)
make wasm
```

aluda lives at `aluda/` in the [`middleware`](https://github.com/jvishnefske/middleware) repository and depends on the middleware crates at the repository root by path, so it always builds against the middleware of the same commit (the payload ABI it targets is recorded in `docs/middleware-pin.md`). Its history before the move is in this directory's `git log`; the old `aludaModelBasedDevelopment` repository is where it came from.

`design/` is a workspace of its own beside the aluda crates: `aluda-runtime`, a `no_std` framework of unit-typed components, ports, control blocks and state machines, and the `middleware_model!` generator that builds them from a YAML model (see `design/README.md`).

## Key Features

- **TOML System Models**: Components, ports, connections, and state machines defined declaratively (`models/robot.toml`, `models/thermostat.toml`) with spanned diagnostics on parse. Params and ports take an optional `unit = "m/s^2"` — units are schema data (propagated onto signals for plot labeling, with a warning when connected ports disagree), and params also accept a compact `params = { kv = 0.8 }` table alongside the verbose array-of-tables form (which remains the one that carries units)
- **The app**: draw a model as blocks and wires, edit everything about it, validate, simulate and deploy it, on the desktop or in a web page (`docs/app.md`)
- **Behavior in the model**: a component's `equations`, with 26 math functions, your own functions, units, sample times and contracts, simulated as written by `aluda sim <model>` (`docs/equations.md`; examples `models/speed_control.toml`, `models/heater.toml`, `models/robot_equations.toml`)
- **Proofs**: `aluda verify <model>` proves a model's contracts with interval bounds and an SMT solver (Z3 or cvc5), or shows the values that break them (`docs/verification.md`)
- **From model to node**: `aluda deploy <model> --component <name>` compiles a component's equations to a payload with no compiler, checks it against the simulation bit for bit, and sends it signed to a board or a mesh node (`docs/deploying.md`)
- **Deterministic Simulation**: Fixed-step kernel with bit-identical reruns, validated against normative spec goldens (`golden/`)
- **Parameter Sweeps / Monte-Carlo**: `aluda sweep` runs every cell of a declared `[[sweeps]]` batch — a cartesian grid over parameter axes, or seeded Monte-Carlo draws reproducible from the recorded seed — and prints a per-cell table with a worst-case summary; the app runs the same sweeps into a cell results grid
- **State Machines via `state-table`**: Thermostat reference machine executed through the middleware crate's dispatch semantics (parity record in `docs/python-parity.md`)
- **Reproducible wasm Payloads**: Model lowering and codegen produce bit-reproducible wasm images for the middleware runtime
- **SIL/HIL Spine**: Lock-step software-in-the-loop comparison against the reference kernel, signed deploy/HIL evidence on a local posix-node (rung C5), `aluda deploy --port` to a board on a USB serial cable, and `aluda deploy` to a *remote* node through a mutual-TLS mesh router with a rung-C6 verdict and evidence record
- **Requirement Traceability**: Every requirement in `design-rust.md` names a test; a CI guard fails if the test does not exist
- **Requirements documents (`aluda reqs`)**: a typed element/relation model with requirements and trace links in one JSON document, checked for dangling traces, unknown parents, unsatisfied and unverified requirements and untraced elements (`crates/aluda-reqs`, the Rust port of `model-based`'s `mbse`; same document format, same findings)

## Deploying to a board on a USB cable

Three steps, and the third is one command:

```bash
# 1. the board runs middleware and its serial cable is plugged in
#    (a Linux board: write the release image to its card and power it on)

# 2. find its port — at the repository root
cd .. && just discover usb
#      1  usb   /dev/ttyUSB1   linux-aarch64  26.11.21 ABI v10 payload empty

# 3. deploy, run the scenario, get the verdict
aluda deploy --port /dev/ttyUSB1
```

The deploy is signed by `mwctl`'s signer, named once for every command:

```bash
export MW_SIGNER=pkcs11:<label>      # a key in a PKCS#11 token, or a key file path
mwctl signer                         # the signer in effect, and its public key
```

`--key <KEYFILE>` or `--pkcs11 <LABEL>` overrides it for one deploy.
With neither and no signer configured, `aluda deploy` stops before it
reaches the board: `no payload signer: set MW_SIGNER=pkcs11:<LABEL> (or
a key file), or pass --key/--pkcs11`.

`aluda deploy --port` does what would otherwise be typed by hand, and
prints each step as it completes:

```text
[1/5] board: linux-aarch64 node 3d7c6d3c1795cd3f ABI v10 on /dev/ttyUSB1
[2/5] trust: was unclaimed; pinned this key (mwctl default signer: pkcs11:<label> (MW_SIGNER))
[3/5] payload: image set default (sha256 …) bound, uploaded and running, signed version 1796688000
[4/5] scenario: tc1_nominal ran over /dev/ttyUSB1 at 115200 baud, 1500 wheels messages, 0 stale ticks
[5/5] verdict: PASS against golden/robot.toml (C5 tolerances); evidence target/aluda-hil/evidence-c5-board-tc1_nominal.json
```

The key in step 2 is the **payload signing key**. If the board is
unclaimed it is pinned (`mwctl trust claim`) — the cable is the physical
presence a claim needs. Given `--key <KEYFILE>` for a file that does not
exist, the file is made first (`mwctl key new`); a token key or the
default signer is never made for you. If the board has already pinned
this key the step does nothing; if it has pinned another, the deploy
stops there and says how to re-key. An existing key file is never
overwritten. A failure at any step names the next command to run.

This is the C5 deploy pointed at hardware: the same `mwctl` arguments,
the same channel keys, the same image bytes and golden, judged with the
normative C5 tolerances. The evidence record says `"transport":
"serial-tty"` and is named `evidence-c5-board-<tc>.json`, so it cannot be
taken for a bench-rig record. **Not yet measured on hardware:** whether
the C5 *timing* tolerances hold over a real 115200-baud line, where each
frame spends a few milliseconds on the wire against a 10 ms control
interval. The test suite runs this path over a PTY, which has no baud
rate; a FAIL on the timing rows over a cable is a measurement, not yet a
defect.

## Deploying to the fleet

`aluda deploy` puts a generated, signed payload on a **remote**
`mw-posix-node` through a mutual-TLS mesh router, runs a reference
scenario against it with wall-clock verdicts under the rung-C6 tolerance
profile, and writes a C6 evidence record. The image is the same bytes as
the local (C5) rung runs and is judged against the same
`golden/robot.toml`; only the channel→key binding and the three timing
tolerances differ.

No address is built into this repository. The router comes from
`MW_ZENOH_ROUTER` or `--router`, and the examples below use
`example.com`.

```bash
# 1. once per operator: a mesh identity, and a tool certificate for it
export MW_AUTH_ISSUER=https://auth.example.com/realms/mesh
export MW_ADMIN_URL=https://admin.example.com

mwctl auth login                                   # OAuth device flow; prints a code
mwctl key new --p256 ~/.mesh/tool.key              # the mesh identity key
mwctl enroll --profile tool --cn tool-<name> \
      --p256 ~/.mesh/tool.key --out-dir ~/.mesh/tls
cp ~/.mesh/tool.key ~/.mesh/tls/key                # enroll writes cert, ca, serial — not key

# 2. once per operator: the payload signing key, named once to mwctl
export MW_SIGNER=pkcs11:<label>                    # a different key; see below
#    once per node, pinned with presence: with the node's serial cable
#    plugged in (the section above):
#      aluda deploy --port /dev/ttyUSB0
#    which pins the key (mwctl trust claim) and proves a deploy over the
#    cable; or, as root on the node:
#      mw-posix-node trust accept <fingerprint>

# 3. every deploy
export MW_ZENOH_ROUTER=tls/router.example.com:7447
aluda deploy --node <kd240-node-id's 16 hex digits> \
             --creds ~/.mesh/tls \
             --scenario tc1_nominal
```

Three keys do three different jobs and must not be confused: the **mesh
TLS identity** (`--creds`) authenticates the transport to the *router*
and signs nothing the node sees; the **payload signing key** (`MW_SIGNER`,
or `--key`/`--pkcs11` for one deploy) is
what the node verifies every deploy against, pinned by a claim; the
**OIDC session** only ever gates certificate issuance. Claiming is
deliberately out of band — `mwctl trust claim` is refused over the mesh
and the router denies the key, so `aluda deploy` reports an unclaimed
node with the remedy rather than trying. The trust model, the failure
modes with their remedies, and the C6 tolerance measurements are in
`docs/fleet-rung.md`.

## Deploying from a browser

`aluda-app` runs in a browser and can deploy to a board on a USB cable,
with the payload generated **in the page** and signed by a key that
cannot leave it.

**Chrome or Edge, on the desktop.** Web Serial exists in neither Safari
nor Firefox nor on iOS, and neither does JSPI. The app says so when it
is opened in a browser that cannot do it, rather than failing later.

```bash
# the app, with the template payload image beside it
cd crates/aluda-app
nix develop ../.. -c trunk serve     # http://127.0.0.1:8080
```

A page needs no compiler, because it does not compile anything. The one
compiled artifact is the **template image**, built by the pre-build hook
(or by hand with `aluda template -o DIR`); a deployable image for any
parameter set is that template with its 56-byte parameter block
rewritten, which is a pure function the native build driver calls too.
That is why a browser-made image and `aluda build`'s are the same bytes
rather than merely similar ones — `template_patching_equals_a_baked_build`
builds both and compares them. The reasoning and the measurements are in
`docs/payload-image.md`.

Signing and uploading are **middleware's** code, not a copy of it. The
page imports middleware's signed browser upload
(`web/src/device/upload.ts` `trustedUpload`), which drives Web Serial
and the loader's begin/chunk/commit sequence; `crates/aluda-app/aluda-deploy.js`
is the whole of aluda's side of that boundary and contains no protocol.
To have it available, build the bundle from the repository's `web/` and put
it beside the page:

```bash
cd ../web && npm ci && npm run build:deploy
cp dist-deploy/mw-deploy.js ../aluda/crates/aluda-app/dist/
```

Without the bundle the page still runs: the Deploy pane generates and
hashes the payload and says that signing and uploading are unavailable.

The signing key is an ECDSA P-256 `CryptoKey` generated in the page with
`extractable = false` and kept in IndexedDB. The node accepts it with no
protocol change — P-256 over the 54-byte commit message, raw `r ‖ s`, is
already a verification path on every node, and
`p256_commit_signature_verifies` asserts that against middleware's own
verifier. Read `docs/fleet-rung.md` §3.5 before relying on it: the key
cannot be exported, but **any script running in the page's origin can
use it**, there is no backup, and re-pinning a board needs physical
presence.

Enrolling that key as a `tool-*` operator certificate (for the mesh, and
for fleet records — a Web Serial deploy needs no certificate at all) goes
through `$MW_ADMIN_URL/api/enroll` with an OIDC bearer obtained in the
page. What a live deployment must provide for that to work — a `tool-*`
CN the admin server accepts, CORS plus an `OPTIONS` handler on it, and
the page's origin as a web origin in the realm — is written down in
middleware's `web/docs/browser-enrolment.md`. None of it is guessed at
here.

## Hosting the app

The page is static files and can be served by anything. `flake.nix` builds
it two ways, with nothing about where it will run built in:

```bash
nix build .#aluda-app-dist     # trunk's dist/, built in the sandbox
nix build .#image-aluda-app    # a container image that serves it
docker load < result           # localhost/aluda/aluda-app:<short rev>
```

The image is the dist, middleware's deploy bundle beside it (so the Deploy
pane can sign and upload), and a static file server behind an entry point
(`nix/serve.sh`). It runs as uid 65532, listens on 8080, answers
`/health`, and works with a read-only root filesystem given something
writable at `/run/aluda`. It serves plain HTTP: put it behind whatever
terminates TLS, because Web Serial and `crypto.subtle` need a secure
context.

```bash
docker run --rm -p 8080:8080 --read-only --tmpfs /run/aluda:mode=1777 \
  -e ALUDA_ENDPOINT=https://wsgw.example.com \
  -e ALUDA_OIDC_ISSUER=https://auth.example.com/realms/mesh \
  localhost/aluda/aluda-app:<short rev>
```

Both variables are optional. Editing, simulation and a Web Serial deploy
need neither; they are the mesh endpoint and the sign-in provider for the
Deploy pane's remote target. The entry point does two things with them:

- writes `config.json` beside the page, which the page fetches at start to
  prefill those two fields (`crates/aluda-app/src/site.rs`). A prefill:
  what the operator types wins, and Web Serial stays the default target;
- sends a `Content-Security-Policy` whose `connect-src` is the page's own
  origin plus exactly those two origins (and the endpoint's `wss:` twin).
  Scripts are the page's own files and the one inline module loader trunk
  writes, allowed by its hash; `'wasm-unsafe-eval'` is there because the
  app is WebAssembly, and neither `'unsafe-inline'` nor `'unsafe-eval'`
  is. This matters more than usual here: the page holds a signing key any
  script on its origin could use (`docs/fleet-rung.md` §3.5).

A value that is not `https://host[:port][/path]` (plain http only to
localhost) stops the container at start rather than producing a page with
a broken or widened policy. The content-hashed script and wasm are served
`immutable`; everything else is `no-store`, because files in a Nix-built
image all share one modification time and must never be revalidated by
date. `ALUDA_CSP_CONNECT_SRC`, `ALUDA_PORT`, `ALUDA_HOST` and
`ALUDA_LOG_LEVEL` are described in the header of `nix/serve.sh`.

Hosting the dist some other way works too: put `mw-deploy.js` beside it
(above), edit `config.json` by hand, and send an equivalent policy. The
hash for the inline script is the dist's second output,
`nix build .#aluda-app-dist.cspHashes`.

`make nix-check` runs the image's gate: the entry point started against
the real build with its headers read back, and the linters for `nix/`.

## What's next: Phase 2, the fleet rung

Milestones M0–M8 are complete — the ladder runs from a deterministic
simulation (rung C1) through lock-step SIL (C3) and a signed deploy with
a wall-clock verdict on a local node (C5) to the same on a remote node
over an authenticated mesh (C6), and the app now generates and deploys a
payload from a browser. Phase 2 continues:

| | |
| --- | --- |
| **M7** ✅ | `aluda deploy` to a *remote* node through a mutual-TLS mesh router, with a C6 verdict and evidence record |
| **M8** ✅ | `aluda-app` in the browser, generating the payload in-page and deploying over Web Serial with a non-extractable WebCrypto key |
| **M9** | the browser to a remote node over an authenticated mesh endpoint, with live telemetry beside the sim trace — designed in `docs/fleet-rung.md` §10, not yet built |
| **M10** | a fleet view, or a PIL rung — decided with evidence |

`docs/fleet-rung.md` is the architecture record: the trust model (three
keys doing three different jobs), what is local and what is remote, the
failure modes, and the decisions already taken. `TODO.md` tracks status;
`design-rust.md` holds the planned requirement lines.

## Architecture

```
TOML Model --> aluda-model --> aluda-ir --> aluda-sim (reference kernel)
                                  |
                             aluda-lower --> wasm payload --> aluda-sil (lock-step, C3)
                                                                 |
                                                   aluda-hil --> local posix-node over a PTY (C5)
                                                             \-> remote posix-node through an
                                                                 mTLS zenoh router (C6,
                                                                 `aluda deploy`)
```

## Project Structure

```
aluda/
├── crates/
│   ├── aluda-model/     # TOML system model parser + state machines
│   ├── aluda-ir/        # Intermediate representation
│   ├── aluda-sim/       # Deterministic simulation kernel (native + wasm32)
│   ├── aluda-lower/     # Model lowering to payload programs
│   ├── aluda-codegen-wasm/  # Reproducible wasm payload generation
│   ├── aluda-robot-core/    # Shared robot controller core
│   ├── aluda-sil/       # Lock-step software-in-the-loop harness
│   ├── aluda-hil/       # Hardware-in-the-loop on posix-node (C5 local, a board on a cable, C6 remote)
│   ├── aluda-app/       # egui editor/scenario app (trunk wasm build)
│   └── aluda-cli/       # aluda CLI + traceability guard
├── models/              # System models (robot.toml, thermostat.toml)
├── golden/              # Golden simulation outputs
├── docs/                # middleware pin, fleet rung, Python parity, spec review
├── .claude/workflows/   # Agent workflows (see below)
└── design-rust.md       # Requirement -> test traceability
```

## Agent workflows

`.claude/workflows/` holds the repo's multi-agent workflows, invoked by name
from Claude Code (`Workflow({name: "..."})`). They encode the conventions a
fresh agent would otherwise have to rediscover — `nix develop -c` for every
cargo invocation, never editing a golden to make a test pass, and the
sequencing the shared `target/` dir forces.

Note that `cargo fmt` is now a merge gate (the `Format` job), so the tree is
kept rustfmt-clean; the workflow files still carry the older "never run cargo
fmt" rule and need updating. Always scope it to the ten members with `-p`
(`make fmt`): `cargo fmt --all` follows the path dependencies into the
middleware crates at the repository root, which ci.yml formats on their own.

| Workflow | Use |
| --- | --- |
| `aluda-feature` | One increment end to end: scout verified anchors → implement → adversarially verify (mutation-testing the new tests) → sync `design-rust.md` traceability. Pass `args` = a description of the increment and its exit gate. Never commits. |
| `aluda-gate` | Read-only pre-push sweep: tests, clippy, wasm32, trunk, CLI smoke and the HIL rig in the one order they can safely run, plus a concurrent docs/traceability/hygiene audit, reported as a pass/fail table. |

## Requirements

- Nix (flakes enabled) — provides the pinned Rust 1.95.0 toolchain, wasm32 target, and trunk
- The rest of this repository: aluda builds against the middleware crates at its root

## License

MIT License - See [LICENSE](LICENSE) for details.
