# Home infrastructure: one binary, one daemon, every device's lifecycle

How the four actors — **the admin console**, **the engineering frontend
(aluda)**, **the microcontrollers** and **the posix image** — work together
today, and the phased plan that folds the whole device lifecycle into the
single `mw` executable and one home server daemon.

This repository is a product; any site it is deployed to is one deployment
of it. Hosts, issuers and organisation names below are placeholders
(`$MW_ADMIN_URL`, `$MW_AUTH_ISSUER`, example.com) — see
`scripts/check-site-agnostic.sh`.

## 1. The actors

| Actor | What it is | What it holds |
|---|---|---|
| Admin console | A Node service (separate repository): OIDC-logged-in owner console, the enrolment API (`POST /api/enroll`), the queued certificate-request page, and the broker view | No private keys. Drives `mw-pki`, whose CA key sits in a PKCS#11 token (a TPM in production, SoftHSM in the demo) |
| Engineering frontend (aluda) | A separate Rust workspace: TOML model → deterministic simulation → reproducible wasm **payload**; ships payloads to nodes (`aluda deploy`, local or over the mesh) by shelling out to `mwctl` | The operator's payload-signing key and `tool-<id>` mesh certificate |
| Microcontrollers | ESP32/S3/C3, ESP8266, RP2040/RP2350, i.MX RT1050, nRF52833, STM32G0B1 running the base firmware | One pinned trust key (`sys/trust/claim`); their own mesh key on chips with `mtls-lite` |
| Posix image | `mw-posix-node` on Linux: x86 USB stick, Raspberry Pi SD image, Kria KD240 | The node's mesh key (file today, TPM planned for mTLS), its certificate chain, the Linux A/B root state |

Supporting cast: the Zenoh router (hub) with a default-deny ACL keyed on
certificate CNs; the updates channel (`mw-updates` server, `mw-updater`
client, `mw-release` publisher); `mw-wsgw`, the browser's way onto the mesh;
and in the demo, `scripts/demo/idp.py` (a stand-in OIDC provider) and
`scripts/demo/admin.py` (a stand-in enrolment server).

## 2. Who signs what

Three independent trust roots. They share no key and no format.

| Root | Lives in | Signs | Checked by |
|---|---|---|---|
| Mesh CA (three layers, docs/pki-three-layer.md): offline P-384 root → P-256 issuing CA (`zenoh-ca`) in a TPM token → P-256 leaves | Root: an offline SoftHSM token, used only air-gapped. Issuing CA: the signing host's TPM via tpm2-pkcs11 | **Identities**: node (`kd240-<16 hex>`), operator (`tool-<id>`), router (DNS name) certificates, from CSRs only — private keys never travel | Every mesh peer pins the **root** (`MW_MESH_CA_SHA256`); leaf + issuing CA travel in the `cert` file |
| Release root (`mw-release`): P-256, generated inside a TPM, public half in `keys/mw-release.pub` | The publisher's TPM token | **Software**: `mw-release-v1` certs over payload, firmware and OS images (kind ‖ target ‖ channel ‖ version ‖ len ‖ sha256) | The updates server, the updater, and any device claimed by the root key |
| The owner's edge CA (the admin console's queued flow) | The signing host's TPM | **Broker device certificates** (the console's `pending → signing → issued` queue, served by a polling signer on the signing host) | The message broker that deployment runs |

A device additionally pins **one payload-signing key** at claim time
(`mwctl trust claim`, USB only — refused over the air and over the mesh);
payload and firmware commits must verify against that key, either as a raw
per-device signature or as a root-signed release cert. The planned
code-signing **CA** on the node (design.md CS1–CS11, `mw-cert-v1`, P-384)
is designed but **not built**; LMS/CNSA 2.0 is explicitly deferred (LM1–LM14).

## 3. The workflow picture

```mermaid
sequenceDiagram
    autonumber
    actor Owner
    participant IdP as OIDC issuer<br/>(MW_AUTH_ISSUER)
    participant Admin as admin console<br/>(MW_ADMIN_URL)
    participant HSM as PKCS#11 token<br/>(issuing CA key)
    participant Node as posix node /<br/>Linux board
    participant Hub as Zenoh router<br/>(mTLS, default-deny ACL)
    participant MCU as microcontroller
    Owner->>IdP: mwctl auth login (device grant, RFC 8628)
    IdP-->>Owner: bearer token (offline session)
    Owner->>Node: mwctl request sys/cert/csr
    Node-->>Owner: PKCS#10 CSR (key made on the node, never leaves)
    Owner->>Admin: POST /api/enroll {cn, csr, request_id} + bearer
    Admin->>IdP: introspect token (active? owner? audience?)
    Admin->>HSM: mw-pki client (sign CSR; key stays in the token)
    Admin-->>Owner: {certificate, ca, serial}
    Owner->>Node: mwctl request sys/cert/install (chain checked twice)
    Node->>Hub: mTLS with its own cert; ACL row for its CN
    Owner->>MCU: mwctl trust claim --key ... (USB only, claim window)
    Owner->>MCU: mwctl upload payload.wasm --start (signed commit)
```

And the software paths, from build to device:

```
  firmware builds (this repo)        payloads (aluda / mwctl wire)
        │                                   │
        ▼                                   ▼
  GitHub release ──────────────┐     signed commit (operator's key
  mw-<arch>-linux, esp-base-*, │     or the release root over the
  rp-base-*.uf2, images,       │     updates channel)
  SHA256SUMS + .sha256 + attestation
        │                      │
        ▼                      ▼
   USB: espflash / picotool / dfu-util / probe-rs (first image),
        mwctl fw update / upload / reflash (running protocol)
   LAN: mwctl --zenoh via the mTLS hub (signed-only), or the
        updates channel: mw-release publish → mw-updates → mw-updater
```

The engineering frontend builds **payloads only** (never firmware), pins the
middleware revision of a sibling checkout, and ships through `mwctl` — on the
command line as a subprocess, in the browser through the page's Web Serial
upload. Fleet deploys are N single-node deploys of one image; every node
verifies against the key *it* pinned and reports its own evidence.

## 4. Device flows vs host flows

| Target | First image ("nothing of ours on it") | Update (running our code) | Provisioning |
|---|---|---|---|
| ESP32/S3/C3, ESP8266 (webserial-capable: ROM over serial) | `espflash` / `esptool` through the ROM bootloader; also from the web flasher page | `mwctl upload` (payloads); whole-image reflash via ROM | `mwctl trust claim` over USB |
| RP2040 / RP2350 (BOOTSEL: USB mass storage, **not** webserial) | `picotool load` in BOOTSEL (a person may need to hold the button) | RP2350: `mwctl fw update` into the inactive A/B slot, trial boot, confirm. RP2040: BOOTSEL again | claim over USB |
| STM32G0B1 (ROM USB DFU **or** SWD) | `dfu-util -a 0` (hold BOOT + RESET) or `probe-rs` over SWD | reflash via DFU/SWD (no A/B) | claim over USB |
| nRF52833 (SWD-only first; VCOM after) | `probe-rs download` through the on-board DAPLink | `mwctl reflash` over the MWFW bootloader's VCOM (single slot) | claim over USB |
| i.MX RT1050 (SWD-only first) | SWD via the on-board J-Link: bootloader at 0x0 + slot A | `mwctl fw update` over USB or Zenoh (`--zenoh-listen`) | claim over USB |
| Posix image (x86 / Pi / KD240) | not flashed: boot the released disk/SD image, or deploy over SSH as a second boot entry | `mwctl os update` (Linux A/B root, trial + confirm) or the board repo's A/B card bundle | **enrolled**, not claimed: CSR → `/api/enroll` → `sys/cert/install` |
| Browser | — | — | page key (WebCrypto, non-extractable) enrolled as `tool-*`; talks to the mesh through `mw-wsgw` only |

Guard rails that hold everywhere: nothing ever writes fuses, OTP or option
bytes (design.md NF1–NF5, enforced before `probe-rs`/`dfu-util` run);
`trust claim` never travels over ESP-NOW or Zenoh; over the mesh a board
accepts nothing unsigned; enrolment tokens are never printed, never logged
and never follow a redirect; de-provisioning (`just provision erase`) is
deliberately refused for every chip until that path is written and approved.

## 5. What this PR changes (phase 1)

One static executable per Linux architecture on the GitHub release:
`mw-x86_64-linux` and `mw-aarch64-linux` (plus `<file>.sha256`, a line in
`SHA256SUMS`, and a GitHub build-provenance attestation — verify with
`gh attestation verify <file> --repo <owner>/<repo>`). Every executable the
release used to ship is now a subcommand of `mw`, and argv[0] dispatch keeps
old names working (a symlink named `mw-posix-node` behaves as `mw node`):

| Subcommand | Was | argv[0] alias |
|---|---|---|
| `mw node` | mw-posix-node | mw-posix-node |
| `mw gateway` | mw-gateway | mw-gateway |
| `mw update` | mw-update (the gateway's remote tool) | mw-update |
| `mw wsgw` | mw-wsgw | mw-wsgw |
| `mw updates` / `mw updater` / `mw release` | the updates channel's three binaries | mw-updates / mw-updater / mw-release |
| `mw robot` | mw-robot | mw-robot |
| `mw key` | mw-key | mw-key |
| `mw pki` | mw-pki | mw-pki |
| `mw otel` | mw-otel-bridge | mw-otel-bridge |
| `mw scraper` | mw-scraper | mw-scraper |
| `mw ctl` | mwctl (the whole device-command surface) | mwctl |
| `mw cluster` | the old `mw` cluster-ops CLI (build/load/apply/status/logs/down/trace/zenoh/robot) | — |
| `mw zenohd` | a Zenoh router in-process (see below) | zenohd |
| `mw init` | PID 1 for an appliance image (see below) | init |
| `mw sh` | a minimal shell | sh |
| `mw mount` / `mw umount` | mount(2)/umount2(2), and `/proc/mounts` listing | mount / umount |
| `mw <coreutil>` | embedded uutils coreutils (ls, cat, cp, mv, rm, mkdir, …; `mw --help` lists all 44) | each name |

Every subcommand and the root accept `--help`. The per-service flake
packages and OCI images are unchanged (they never came from release assets);
only the *release* collapses to one executable per architecture. Data assets
(firmware `.bin`/`.uf2`/`.slot`/`.hex`/`.elf`, `esp-base-*`, disk images,
`.bsp.json`) are unchanged.

**zenohd.** The pinned upstream `zenohd` is a separate cargo workspace and
cannot be linked into `mw`. Instead `mw zenohd` opens a Zenoh **session in
router mode** with the same library version the whole repo pins — enough for
a LAN hub (listen endpoints, config file). It does not load zenohd plugins
(REST, storage). The cluster and the KD240/Pi images keep their own pinned
`zenohd` from the flake (`nix build .#zenohd`, image `localhost/mw/zenohd`);
it is no longer a release asset.

**The binary as a whole userland (appliance mode).** With one static
executable per architecture, a dedicated middleware box can boot *nothing
else*: a kernel whose `init=/sbin/init` is a symlink to `mw`. `mw init`
(crate `tools/mw-init`, the one crate in the workspace allowed `unsafe` —
mount(2), reboot(2), sigwait, waitpid) mounts `/proc`, `/sys`, `/dev`,
`/dev/pts`, `/run` and `/tmp`, starts the services named in
`/etc/mw-init.conf` (`run=<mw subcommand or absolute path>`, repeatable;
default `run=node`), respawns them with backoff, reaps every zombie as
PID 1 must, and turns SIGTERM/SIGINT into an orderly reboot, SIGUSR1 into
halt and SIGUSR2 into power-off. `mw sh` is the matching console: pipes,
redirects, variables, `cd`/`exec`/`exit`/`export`, `-c` and script files —
no job control, globs or command substitution. The everyday tools are the
uutils coreutils compiled in as applets: the shell runs a name `PATH` does
not have straight from the executable (`ls | wc -l`, `mount`, `mw node`),
so an image needs no symlink farm; `mw ls` and argv[0] symlinks
(`ln -s mw ls`) work too. `mount`/`umount` round it out.
None of this runs unless invoked: on a normal host `mw node` under systemd
behaves exactly as before.

**PKCS#11 in a static binary.** The release binaries are `*-unknown-linux-none`
(no libc), and loading a PKCS#11 module needs `dlopen`. That is the same
exception the repo already carries for `mw-posix-node-gnu`: token-backed
operations (`mw key`, `mw pki`, `--pkcs11`) work in the dynamic glibc build —
`nix build .#mw-gnu` or `cargo build -p mw` — and fail with a clear error in
the static one. File-key signing works everywhere.

## 6. The phased plan (items the CLI still owes)

### Phase 2 — `mw fleet`: the device lifecycle in Rust (built)

`tests/hil/{boards,discover,flash,provision,remote}.py` ported into the
binary (`tools/mw/src/fleet/`), so a board goes from "nothing of ours on
it" to "trusted" with the released executable alone:

| Command | What it does |
|---|---|
| `mw fleet discover` (`mw discover`) | The boards on USB from sysfs — the same table and numbering as `just discover usb` — each asked `sys/info` through `mw ctl`, each with its next step |
| `mw fleet flash [INDEX] [--chip C] [--images DIR] [--all] [--dry-run]` (`mw flash`) | A first firmware through a ROM bootloader or a debug probe. `--dry-run` prints the exact commands |
| `mw fleet provision [INDEX] [--key KEYFILE] [--dry-run]` (`mw provision`) | A microcontroller is claimed (`trust claim`, USB only); a Linux board is enrolled (CSR → `POST $MW_ADMIN_URL/api/enroll` → `sys/cert/install`) |

How each device gets its first image (`fleet::flash`):

| Device | Path | Tool it starts |
|---|---|---|
| ESP32 / S3 / C3 | the ROM's serial bootloader — the one a WebSerial flasher talks to | `espflash write-bin 0x0 esp-base-<chip>.bin` |
| ESP8266 | the same ROM protocol | `esptool write-flash 0x0` |
| RP2040 / RP2350 | BOOTSEL | `picotool load -x -f` (the Pico 2 gets the factory image) |
| STM32G0B1 | the ROM's USB DFU | `dfu-util -a 0` (internal flash only) |
| nRF52833, STM32G0B1 | SWD through a DAPLink, ST-Link, J-Link or Debug Probe | `probe-rs download`, after the ELF passes the no-fuse check (`fleet::elf`) |
| MIMXRT1050-EVKB | not from the binary: its SWD path is a RAM flasher in the source tree | `just provision flash` in a checkout |

Images are release assets by name in `--images DIR` (or `$MW_IMAGES`), or
a source tree's build outputs under the same directory. The flashers are
external programs on `PATH`; the binary plans and checks, they write. A
native ROM/SWD writer inside `mw` is not built.

What enrolment checks before a certificate reaches a board
(`fleet::chain`, the policy of `provision.py` without `openssl`): the
trust anchor is the pinned one (`MW_PKI_CA` or `MW_MESH_CA_SHA256` —
nothing is enrolled without a pin), every link is signed by the next, CAs
are CAs and the leaf is not, the leaf holds the CSR's key and is named
exactly `CN=kd240-<node id>`, and everything is inside its validity
period. The bearer token is taken in process from `mw ctl auth`'s
session, is never printed, and never follows a redirect.

Not ported, still the justfile's: LAN discovery beyond `mw ctl scout`,
`push`, `erase` (refused for every chip anyway), the KD240 U-Boot
handling (`mw fleet` does not write to that console unless
`--ask-console`), local signing with the operator's own token, and
waiting for a board to re-enumerate after a flash. **None of this has
been run against real hardware**: the planners, the chain checks and the
process plumbing are tested with a fake sysfs tree, recorded commands and
stand-in programs.

### Phase 3 — updates: GitHub release → device (built)

| Command | What it does |
|---|---|
| `mw fleet fetch <TAG\|latest> [--only PATTERN]... [--dir DIR] [--no-attestation]` | Downloads a release's assets (the firmware images unless `--only` says otherwise) and verifies each one **before it is written**: the size the release lists, its line in `SHA256SUMS` (no line, no file), its `.sha256` sidecar when there is one, and — for the `mw-<arch>-linux` executables — the build-provenance attestation through `gh attestation verify` |
| `mw fleet update [INDEX] [--images DIR \| --release TAG] [--key KEYFILE]` | USB. A board with A/B slots (RP2350, RT1050) takes the image over the running protocol (`mw ctl fw update`: inactive slot, trial boot, confirm). A board without (ESP32 family, ESP8266, RP2040, nRF52833) is rewritten whole through its ROM or probe, as `flash` would |
| `mw fleet update --zenoh ENDPOINT --node ID --key KEYFILE ...` | LAN. A/B boards only, through the mesh, and signed only: without `--key` the plan is refused before anything is sent |

`--release TAG` on `flash` and `update` fetches and verifies first, then
uses the release as the images directory (`$XDG_CACHE_HOME/mw/releases/<tag>`).

What the checks mean: the checksums prove a download is the file the
release lists; they come from the same place, so they say nothing about
who made the release. The attestation does, for the executables. For
firmware the judge is the **board**: a claimed board verifies the commit
against the key it pinned (`--key` signs it) and refuses anything else.
Release firmware is not itself signed by the release root yet (§2); until
it is, an unclaimed board on USB accepts what it is given.

Not built: updating the `mw` executable in place (fetch it with
`--only 'mw-*-linux'` and replace the file), a Linux root
(`mw ctl os update`), the nRF52 bootloader's `reflash` mode, and
`--pkcs11` signing of a firmware commit. Not exercised on real hardware
or against a real board over the mesh.

### Phase 4 — `mw daemon`: the home server (built)

`mw daemon install|uninstall|status|run` — one process, one systemd unit
(`mw-daemon.service`: a **user** unit by default, `--system` for a
dedicated box) that is both:

- the **bridge**: `--bridge '<applet> [args]'`, repeatable, keeps this
  executable's own `gateway` (USB/serial ↔ Zenoh), `wsgw`, `zenohd` or
  `node` running, each restarted with a growing pause (1 s to 30 s) when
  it ends; and
- the **software signer**: with `--owner <email>` it serves the enrolment
  API `scripts/demo/admin.py` implements (`POST /api/enroll`,
  `GET /healthz`) for that **one** user — no groups — and signs each CSR
  with an **issuing CA** whose key is on a PKCS#11 token (SoftHSM, a TPM,
  an HSM), through the `mw pki client` code path. The root stays offline
  (docs/pki-three-layer.md); `--root` adds its certificate to the chain a
  node is given.

```
mw daemon install --bridge 'gateway --help' \
    --owner you@example.org --issuer https://id.example.org/realms/home \
    --ca /etc/mw/issuing.crt --root /etc/mw/root.crt --key mw-issuing-ca
```

`install` writes the unit with exactly that command line, then
`systemctl --user daemon-reload` and `enable --now`; `--dry-run` prints
the unit and the commands. Secrets are never on the command line: the unit
reads `~/.config/mw/daemon.env` (mode 0600) for `MW_DAEMON_CLIENT`
(`<id>:<secret>` of the client that may introspect tokens), `MW_PKI_PIN`,
`PKCS11_MODULE` and `PKCS11_TOKEN`.

The API's rules, pinned by the port of `admin.py`'s table to Rust tests:
401 without an active token of the configured issuer, 403 for anyone but
the owner, 400 for a CN that is not `kd240-<16 hex>` or a body that is not
`{cn, csr}`, 409 for a `request_id` reused for another request (a true
repeat gets the first answer, not a second signature), 502 when the
issuer does not answer, 500 when signing fails, and 429 above 30 requests
a minute. It logs the email and the CN, never a token.

Choices and limits, plainly:

- The API listens on **loopback only** and is plain HTTP. For nodes
  elsewhere on the LAN put a TLS terminator in front; `mw fleet provision`
  refuses a plain-http server that is not this machine.
- Bridges are **children** of the daemon, not tasks in one runtime as
  first planned: a bridge that dies cannot take the signer with it.
  systemd stops them with the daemon (one control group).
- The CA key is **PKCS#11 only**; the software option is SoftHSM, not a
  key file.
- Signing **firmware and payload commits** through the daemon is not
  built: that key is used directly (`mw ctl ... --key|--pkcs11`).
- The static release executable cannot load a PKCS#11 module (no dynamic
  loader); `MW_SELF` names a dynamically linked `mw` to run `pki` with.
- Tested with a stub issuer and a stand-in `pki`; not yet run against a
  real token, a real Keycloak, or under a real systemd.

### Phase 5 — passwordless OAuth for a single owner (built)

No password forms anywhere. Given no `--issuer`, the daemon is its own
issuer for **one owner identity** (`--owner`), at `<url>/realms/home`: the
same endpoints `mw ctl auth` uses against Keycloak and
`scripts/demo/idp.py` stubs — discovery, device authorization (RFC 8628),
token (device code and refresh), revocation (RFC 7009), introspection
(RFC 7662).

```
mw daemon run --owner you@example.org --ca /etc/mw/issuing.crt
MW_AUTH_ISSUER=http://localhost:18081/realms/home mw ctl auth login
```

`mw ctl auth login` prints a page and a code. The owner approves on that
page **with a passkey** (WebAuthn, ES256, user verification required);
the page has a code field and a button, nothing else. The first time, it
also asks for a **one-time setup code** that the daemon wrote to its own
log (`journalctl --user -u mw-daemon`): that enrols the owner's passkey
and is then spent. Five wrong tries make a new code.

What is kept and what is checked:

- Kept on disk: the passkey's **public key** and counter
  (`$XDG_STATE_HOME/mw/passkeys.json`, mode 0600). Nothing secret.
- Tokens are opaque random values, held in memory as SHA-256 only, and
  gone at a restart (sign in again). Access tokens live 5 minutes; a
  session 30 days (`offline_access`) or 30 minutes (`--short`).
- An approval must be for this sign-in's challenge, from this origin, for
  this relying party, with the user present and verified, signed by the
  enrolled key, with a counter that did not go backwards. A challenge is
  spent by one attempt.
- The enrolment API asks the issuer in process; over HTTP, introspection
  is for the client named in `MW_DAEMON_CLIENT` only.

Limits, plainly:

- A passkey is bound to the page's origin. The default is
  `http://localhost:<port>`, which browsers treat as secure: the owner
  approves **on the machine the daemon runs on**. For another device on
  the LAN, put a TLS terminator in front and pass `--url https://<name>`.
- One passkey. To replace it, remove the passkey file and restart: a new
  setup code is logged. Adding a second passkey is not built.
- Registration takes the public key the browser reports (attestation
  `none`); the setup code vouches for it, not the authenticator's maker.
- External issuers stay supported (`--issuer`, e.g. Keycloak); SMS and
  email loops are not built. The multi-user admin console (groups, queued
  signing, broker view) stays in its own repository.
- Tested: the real `mw ctl auth login` against the real daemon with a
  software passkey (`tools/mw/tests/daemon.rs`), and once by hand in
  headless Chromium with a virtual authenticator. Not tested with a
  hardware key, a phone, or behind a TLS terminator.

## 7. Assumptions made writing this

- The admin console's behaviour is taken from its repository's README (which
  is test-backed) rather than a line-by-line read of its server; its route
  list and env names are README-asserted. That README says the middleware
  repo "does not send request_id yet" — it does (`tests/hil/provision.py`),
  so the README is stale on that point.
- Whether the admin pod already reaches the TPM is contradicted between that
  README ("not done yet") and docs/pki-three-layer.md §4 (which execs
  `mw-pki` in the pod); unresolved here.
- The mesh issuing CA (`zenoh-ca`) and the broker edge CA appear to be two
  keys in the same token family on the signing host; not confirmed.
- The code-signing-CA-on-the-node design (CS/CN items) and LMS are described
  as planned/deferred, matching design.md checkboxes — not as behaviour.
- Release assets were previously unsigned (`.sha256`/`SHA256SUMS` only);
  the attestation added in this PR is the first release signature, and
  boards still trust only install-time signatures, never the release.
- `mw zenohd` serving as a LAN hub assumes a plain TCP listener is enough
  for home use; the mTLS hub with ACLs still needs the real `zenohd` with
  its config, as the demo uses.
- The posix node's mTLS key is still a file key; a TPM key can enrol but
  cannot yet authenticate the Zenoh session (docs/demo.md).
