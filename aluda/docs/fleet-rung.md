# The fleet rung — aluda beyond the bench

Phase 2 extends the determinism ladder from a bench rig to authenticated
remote nodes, and brings the evidence back into the editor. This document
is the architecture record for that phase: what talks to what, which keys
mean what, what is local and what is remote, how it fails, and the
decisions that are already made so they do not get re-litigated.

Milestone status lives in `TODO.md`; requirement-to-test traceability in
`design-rust.md`; the middleware ABI contract in `docs/middleware-pin.md`.

Every address in this document comes from the environment or a config
file. No repository names a site; examples use `example.com` and
`127.0.0.1`.

---

## 1. Where the ladder stands

| Rung | What closes the loop | Equality | Landed |
| --- | --- | --- | --- |
| C1 | `aluda-sim` reference kernel, in process | bit patterns | M1 |
| C3 | `aluda-sil`: the real wasm image lock-step against the plant under `wasm-host`/wasmi | bit patterns, per tick | M3 |
| C4 | `aluda-pil`: the same image under `wasm-host`/`wasm-micro`, at a target's own limits | bit patterns per tick, plus the target's memory rows (§12) | M10 |
| C5 | `aluda-hil`: a signed payload on a local `mw-posix-node` over a `socat` PTY | §7.5 wall-clock tolerances | M5 |
| C6 | `aluda deploy`: a signed payload on a *remote* `mw-posix-node` through an mTLS mesh router | C6 tolerances (§4) | M7 |

C1/C3/C4/C5/C6 share one scenario source
(`aluda_sim::robot::reference_scenarios`) and one golden file
(`golden/robot.toml`). That is the point of the ladder: the same TC-1 is
asked the same question at five levels of realism, and only the tolerance
changes. C4 is the processor-in-the-loop rung: the plant stays simulated
and the generic model stays the contract, while the interpreter and the
memory budgets become a real target's (§12.2).

C6 landed with the C5 machinery reused rather than forked: one deploy verb
sequence (`aluda_hil::ctl::run_deploy`), one wall-clock plant loop
(`aluda_hil::plant::run_plant`, taking `&mut dyn PlantTransport`), one
verdict, one evidence builder. The transport seam is the `mwctl` argv
prefix (`aluda_hil::link::CtlLink`) plus the channel→key binding
(`aluda_hil::binding::Binding`).

---

## 2. Architecture: aluda ↔ mwctl ↔ mesh ↔ node

```
   ┌─────────────────────────── operator's machine ───────────────────────────┐
   │                                                                          │
   │   aluda deploy                                                           │
   │     ├── aluda-codegen-wasm ──► payload.wasm + binding.bin + manifest     │
   │     ├── aluda-hil::plant    ──► the plant loop + C6 verdict + evidence   │
   │     └── mwctl (subprocess, --features zenoh)                             │
   │           --zenoh tls/<router>  --zenoh-tls-dir <creds>  --node <id>     │
   │           [--key <file> | --pkcs11 <label>]; default: MW_SIGNER          │
   └───────────────────────────────────┬──────────────────────────────────────┘
                                       │  mutual TLS, zenoh client session
                                       ▼
                        ┌──────────────────────────────┐
                        │  zenohd 1.10.1 (mesh router) │   ACL: default deny,
                        │  tls/0.0.0.0:7447            │   subjects by client
                        │  enable_mtls: true           │   certificate CN
                        └──────────────┬───────────────┘
                                       │  mutual TLS, zenoh peer session
                                       ▼
                        ┌──────────────────────────────┐
                        │  mw-posix-node               │   verifies the payload
                        │  MW_ZENOH_ROUTER=tls/…       │   signature against its
                        │  MW_ZENOH_TLS_DIR=…          │   own pinned key
                        │  key expr @mw/node/<id>/…    │
                        └──────────────────────────────┘
```

The operator session is a zenoh **client**; the node is a zenoh **peer**.
That asymmetry is required, not incidental: zenoh 1.10 does not relay
between two peers of one router, so a peer-mode operator tool cannot reach
a peer-mode node (`middleware/src/zenoh.rs`, and the comment in
`tools/mwctl/src/zlink.rs` where `Route::Connect` selects `.client()`).

Each request is a zenoh query on the node's own key expression
(`@mw/node/<node-id>/<key>`), so exactly one node answers even when the
whole fleet is subscribed.

---

## 3. Trust model: three keys doing three different jobs

This is the part that is easy to get wrong, because "the operator's key"
is three things.

### 3.1 The mesh TLS identity — who may talk on the mesh

A P-256 key plus a leaf certificate from the three-layer PKI
(`middleware/docs/pki-three-layer.md`): an offline root (EC P-384) signs
one issuing CA (EC P-256, in a TPM via PKCS#11), which signs every leaf.
Clients trust the **root** alone, so every holder presents a *chain*:
leaf first, then the issuing CA.

* CN conventions: operators are `tool-<name>`, boards are
  `kd240-<16 lowercase hex>`, a router is its own DNS or IP name.
* The router's ACL is `default_permission: "deny"` with subjects matched
  on the client certificate's CN. A certificate from the right CA with a
  CN the ACL does not list completes the TLS handshake and is then denied
  every key — a failure mode worth recognising on sight (§6).
* Operators obtain this identity with
  `mwctl key new --p256` → `mwctl auth login` → `mwctl enroll --profile tool`.

**This key signs nothing the node sees.** It authenticates the transport
to the *router*. Verified consequence: the node cannot learn the operator
CN — `mwctl` hands rustls three file paths and never parses the
certificate, the CN is not in the query attachment, and
`middleware/src/zenoh/responder.rs` builds its `RequestMeta` from
`RequestMeta::NONE`. A C6 evidence record therefore records the
*presented* certificate's CN and fingerprint as a self-assertion by the
tool, clearly labelled as such, and records the payload signing key
fingerprint as the attributable identity. Writing the CN down as though
the node had authenticated it would be a lie in an evidence record.

### 3.2 The payload signing key — who may change what a node runs

A separate key, pinned on the node by `sys/trust/claim` (trust on first
use plus physical presence; re-pinning needs the BOOT button held).
Every `sys/loader/commit` carries a detached signature over

```
b"mw-payload-v1\0" ‖ len u32 LE ‖ version u32 LE ‖ sha256(image)      (54 bytes)
```

and every control request (`start`, `stop`, …) over

```
b"mw-control-v1\0" ‖ op u8 ‖ target MAC 6 ‖ counter u64 LE            (29 bytes)
```

Ed25519 and ECDSA P-256 are both accepted; there is no algorithm byte on
the wire, and verification always follows the *pinned* key's kind, so a
signature can never choose its own algorithm. P-256 signatures are raw
`r ‖ s`, 64 bytes, and either S half is accepted — replay protection is
the version counter, never signature uniqueness.

Note the CLI policy: `mwctl --p256 <FILE>` is a *mesh identity* key and
is refused for payload signing, because whoever reads the file has the
key. Payload signing uses `--key <KEYFILE>` (Ed25519 seed) or
`--pkcs11 <LABEL>` (a P-256 token key). This is a deliberate policy at
the CLI, not a protocol limit — the protocol accepts either curve.

The signer is named **once**, to `mwctl`: `MW_SIGNER=pkcs11:<LABEL>` (or
a key file path), else `signer = "…"` in `~/.config/mwctl/config.toml`;
a `--key` or `--pkcs11` flag overrides both for one command, and
`mwctl signer` prints the signer in effect and its public key.
`aluda deploy` takes the same two flags, both optional, and passes
whichever is given straight through. With neither it passes no key flag
at all — `mwctl` resolves the signer from the environment it inherits —
and first runs `mwctl signer`, so a machine with no signer is refused
before any node is reached:

```text
error: no payload signer: set MW_SIGNER=pkcs11:<LABEL> (or a key file), or pass --key/--pkcs11
```

An `mwctl` that predates `signer` is reported as too old rather than as
unconfigured. The evidence record's `signer` block says how the signer
was named (`explicit --key`, `explicit --pkcs11` or `mwctl default
signer`) and the public key `mwctl` reported for it; the attributable
identity is still `trust.pinned_key`, the key the node verified. Tests
never use the default: the C5 and C6 rigs claim their nodes with their
own throwaway key and name it with `--key`.

### 3.3 The OIDC session — who may ask for a certificate

`mwctl auth login` runs the OAuth 2.0 Device Authorization Grant
(RFC 8628) against `MW_AUTH_ISSUER` and caches a refresh token under
`$XDG_CONFIG_HOME/mwctl/auth.json` (mode 0600). `mwctl enroll` sends it
as a bearer token to `$MW_ADMIN_URL/api/enroll`. The session only ever
gates *certificate issuance*; it never touches a node.

### 3.5 The browser-held payload signing key (M8)

M8 adds a *fourth* holder of the payload signing key of §3.2: a page.
The key is an ECDSA P-256 `CryptoKey` generated by WebCrypto with
`extractable = false` and kept in IndexedDB. No middleware protocol
change was needed — P-256 over the 54-byte commit, raw `r ‖ s`, is
already a verification path on every node, and the pinned key's kind
decides the algorithm, so a signature can never choose its own.

What that buys, and what it does not:

* **The key cannot be exported.** Not by the page, not by an attacker
  who runs script in the page's origin, not by the user. WebCrypto will
  refuse `exportKey` on it, and `web/src/trust/keyStore.ts` refuses to
  store a key that *is* extractable, so the non-exportable property
  cannot be lost by a later careless caller.
* **Any script in the origin can still *use* it.** A non-extractable key
  is a use-oracle, not a vault. Script injected into the page can sign
  an arbitrary image with it, and the node will accept that image,
  because the node's question is "was this signed by the key I pinned?"
  and the answer is yes. **Origin integrity is therefore the whole
  defence**: the page's own bytes, its dependency tree, and whatever
  serves it. This is strictly weaker than a PKCS#11 token, where the
  signing request is at least mediated by a device the page does not
  control, and it is the reason the CLI still refuses a file-backed
  P-256 key for payload signing (§3.2) — the browser case is acceptable
  only because the key genuinely cannot leave.
* **The blast radius of a compromised page is "what a node runs".** Not
  "the mesh": the browser holds no mesh TLS identity (§5.3 — it cannot),
  so a compromised page reaches only nodes it can physically reach over
  Web Serial. Over a cable, with the board in front of you. That
  containment is incidental to M8's transport, and M9 removes it, which
  is why M9's endpoint must not become a second authority (§10).
* **A backup is possible, but only at creation, and it is a second
  copy.** `web/src/trust/crypto.ts` `createSigningKey` generates the key
  *extractable* inside that one call, encrypts the private key under a
  passphrase (PBKDF2-HMAC-SHA-256, 600,000 iterations minimum, then
  AES-256-GCM with the raw public key as additional authenticated data),
  and stores a **non-extractable re-import**. So the stored key cannot be
  exfiltrated, and there is still something to restore from. The cost is
  honest and worth naming: that encrypted file is a copy of the key, and
  its passphrase is the whole of its strength. A key generated with
  `generateKeyPair(false, "p256")` has no backup at all, and losing the
  browser profile then means a trip to the board with the BOOT button
  held. Aluda's deploy path refuses to *create* a key without a
  passphrase for exactly that reason, and will happily use one already in
  the store.
* **There is no revocation that reaches a cable.** Revocation is by
  **expiry of the enrolled certificate** (365 days) plus removing the
  operator's CN from the router ACL. Neither stops a Web Serial deploy,
  because a Web Serial deploy never touches the router or the
  certificate — it is a cable and a pinned key. The only thing that stops
  a compromised browser key from reaching a board it can physically reach
  is re-claiming that board with a different key, which needs presence.
* **The certificate is for the mesh, not for the cable.** Enrolling the
  in-page key as a `tool-*` operator (through `$MW_ADMIN_URL/api/enroll`
  with an OIDC bearer) matters for M9 and for fleet records. A Web Serial
  deploy in M8 works with no certificate at all, because the node
  verifies the *pinned key* and nothing else.

Recorded consequence for evidence records: a browser deploy's
attributable identity is the payload signing key's fingerprint, exactly
as at C5/C6. The operator's identity from the OIDC sign-in is
*tool-asserted*, like the certificate CN at C6, and must be labelled as
such.

### 3.4 Summary

| Key | Held by | Proves to | Checked by |
| --- | --- | --- | --- |
| mesh TLS identity (P-256 + chain) | operator / node / router | the router | router ACL, by certificate CN |
| payload signing key | operator | the node | the node, against its pinned key |
| payload signing key, in a page (M8) | the page's origin | the node | the node, against its pinned key; non-extractable, so origin integrity is the defence (§3.5) |
| OIDC session | operator | the admin server | token introspection at enrolment |

---

## 4. What is local and what is remote

| Step | C5 (M5) | C6 (M7) |
| --- | --- | --- |
| generate + build the payload | local | local |
| `mwctl key new` | local, portless | local, portless |
| `sys/trust/claim` | over the PTY | **not over the mesh** — see below |
| `bind`, `upload`, `start`, `info` | over the PTY | over the mesh, mTLS |
| the plant loop (pose out, wheels in) | over the PTY | over the mesh (telemetry channels) |
| verdict + evidence | local | local |

**Claiming stays out of band, by design.** `mwctl` refuses
`trust claim` over zenoh, and the router ACL denies
`@mw/node/*/sys/trust/claim` independently. A node with no serial port is
claimed with the two-step propose/accept path: the operator sends
`sys/trust/propose`, then a human runs `mw-posix-node trust accept
<fingerprint>` as root on the box. Pinning the key that authorises every
future deploy is exactly the operation that should need presence. M7 does
not relax this; `aluda deploy` reports an unclaimed or wrongly-claimed
node as a clear error and names the propose/accept remedy.

### C6 tolerances

C5's §7.5 tolerances assume a PTY: a few hundred microseconds of
transport. C6 adds a TLS handshake, a router hop, and a network. The C6
profile therefore widens the *timing* tolerances and keeps the
*trajectory* ones, because a slower control loop changes when the robot
arrives, not where:

| Metric | C5 | C6 | Why |
| --- | --- | --- | --- |
| `final_error_m` | 0.005 | 0.005 | trajectory, unchanged |
| `path_length_m` | 0.010 | 0.010 | trajectory, unchanged |
| `final_heading_rad` | 0.03 | 0.03 | trajectory, unchanged |
| `time_to_within_2cm_s` | 0.15 | **0.25** | network jitter moves arrival time |
| `wheel_limit_time_s` | 0.05 | **0.15** | same |
| `n_lim` | 5 | **15** | same |

The numbers are `C6_MESH` in `crates/aluda-hil/src/verdict.rs`, and this
is what they were measured from. The rig is
`crates/aluda-hil/tests/mesh.rs`: a real `zenohd` 1.10.1 container with
mutual TLS, a real `mw-posix-node` peer, both on loopback on one host,
both debug builds. TC-1, 1500 ticks at Ts = 10 ms, four runs — three with
the machine otherwise quiet, one with it busy:

| | C5 (PTY) | C6, quiet (three runs) | C6, busy |
| --- | --- | --- | --- |
| pose→wheels latency, mean | 0.448 ms | 0.905 / 1.013 / 1.154 ms | 1.997 ms |
| latency p95 | 0.685 ms | 1.173 / 1.347 / 1.727 ms | 3.194 ms |
| latency max | 0.849 ms | 2.759 / 2.690 / 2.949 ms | **10.119 ms** |
| tick lateness, max | 0.235 ms | 0.174 / 0.161 / 0.175 ms | 2.581 ms |
| tick period, mean | 10.000 ms | 10.000 ms | 10.000 ms |
| stale ticks (command held) | 0 | 0 / 0 / 0 | **1** |
| wheels received | 1500 | 1500 / 1500 / 1500 | 1500 |
| largest judged Δ vs the golden | 0.0 | 0.0 | 5.6e-9 m |

The quiet runs say the mesh is fast. A TLS handshake, a router hop and a
loopback network cost about 0.5 ms of mean latency and about 2 ms of
tail, the round trip stays an order of magnitude inside Ts, no tick goes
stale, and TC-1 comes out bit-identical to the golden at C6 exactly as it
does at C5. **On the quiet rig no widening is needed at all**, and saying
so is the point: the measurement is the evidence.

The busy run is why the profile is wider anyway. With the machine loaded,
one round trip took 10.12 ms — just past Ts — exactly one tick went
stale, and the judged metrics moved off the golden by 6 nanometres. That
is the mechanism the widening budgets for, observed rather than imagined:
a tick goes stale when the pose→wheels round trip exceeds Ts, and each
stale tick holds the previous command for one 10 ms interval, which
shifts a threshold crossing by one interval and can add one to the
saturated-interval count.

So the widening is expressed in intervals — **ten intervals, 0.10 s** —
and one number drives all three rows: t₂cm 0.15 + 0.10 = 0.25 s, `n_lim`
5 + 10 = 15, and `wheel_limit_time_s` = `n_lim` × Ts = 0.15 s, kept
consistent with `n_lim` exactly as §7.5 keeps 0.05 s consistent with 5.
Ten intervals is ten times the worst staleness observed, and 0.67% of
TC-1's 1500 ticks.

Nothing is hidden by it: the HIL-04 latency/period/staleness stats are
reported for both rungs and written into the evidence record, so a C6 run
that spends this budget says so, and
`fleet_c6_tc1_within_c6_tolerance` fails if the staleness it measures
ever exceeds what the widening allows for — at which point the profile is
re-measured, not relaxed. On C6 those stats are the honest record of what
the network did, and a C6 run that passes on trajectory while blowing its
latency budget is reported as such rather than averaged away.

The measurement assumes a host that is not busy with other work. The rig
tests are already serialised (one test binary at a time, and the mesh
binary's rig tests under one mutex), so a C6 or C5 TC-1 run never
competes with another rig from the same `cargo test`. It does compete with
everything else on the machine. On a 20-core workstation, TC-1 run on its
own went 2 and 60 ticks stale in two runs beside ten CPU-bound processes,
and 69 and 23 beside twenty. Re-measuring the profile is only warranted when the
failure happened on a quiet host, so the timing assertions print the
host's load averages and CPU count with the failure.

### What C6 binds, and why the image is unchanged

The node's gateway bridges only `app/**` onto the mesh
(`gateway/src/bridge.rs`, `uplink`: `sys/log` is kept, `disc/<kind>`
beacons are handled, keys below `app/` are published to the cluster, and
everything else is `NotBridged`). aluda's committed channel keys —
`robot/pose`, `robot/goal`, `robot/wheels` — are not under `app/`, so
over the mesh they would not be bridged at all. C6 therefore binds the
same three channels to `app/robot/pose`, `app/robot/goal` and
`app/robot/wheels`, and the node runs with
`MW_GATEWAY_DOWNLINK=app/robot/pose,app/robot/goal` so its gateway
subscribes to the two inbound keys.

A binding record maps a channel name to a wire key and is **separate from
the image**: `mwctl bind` writes it onto the node and it applies at the
payload's next start. So the C6 `payload.wasm` is byte-identical to C5's
— the same bytes, the same SHA-256 — and that is precisely why
`golden/robot.toml` applies unchanged at C6. Only the binding differs.

---

## 5. Decisions already made

### 5.1 mwctl as a subprocess, not a linked library

`aluda deploy` shells out to the `mwctl` binary. It does not link
`mwctl`'s library crate. Reasons, in order of weight:

1. **Deploy is middleware's product, and the deploy we test must be the
   one an operator runs.** The C5 rig already made this choice
   (`docs/middleware-pin.md`, M5) and it is why the HIL evidence is worth
   anything: if aluda reimplemented the upload sequence against
   middleware's libraries, a green HIL run would prove aluda agrees with
   itself.
2. **Dependency containment.** A zenoh-capable `mwctl` pulls tokio,
   rustls, quinn and the whole zenoh stack. `aluda-cli` is a small
   deterministic tool; keeping that tree behind a process boundary keeps
   it out of the sim and codegen paths, which `docs/middleware-pin.md`
   constrains deliberately.
3. **The credential surface stays in middleware's hands.** PKCS#11
   tokens, OIDC sessions and TLS material are `mwctl`'s problem. aluda
   passes paths and labels.
4. **Honest version provenance.** The evidence record names the `mwctl`
   binary, its `git describe` and its commit. A linked library would be
   whatever the workspace resolved.

The cost is text parsing: the rig polls `mwctl info` and matches lines.
That cost is already paid and already proven (`parse_info` in
`crates/aluda-hil/src/rig.rs`), and `mwctl` has a `--json` envelope for
the machine contract where stricter parsing is wanted.

The feature set is a real trap: `mwctl`'s `zenoh` and `auth` features are
**off by default**, and merely checking that the binary exists is not
enough — a `mwctl` built without `--features zenoh` fails at the point of
use with "built without Zenoh". The C6 rig builds with
`--features zenoh` and probes the capability before claiming a target is
reachable.

### 5.2 Not chosen: PeerJS / WebRTC from the browser to a node

A browser could reach a Raspberry Pi over WebRTC data channels, and
middleware has browser-to-browser WebRTC rooms already
(`middleware/docs/browser-mesh.md`). Phase 2 does **not** use that path.

Why not: the browser mesh's peers are unauthenticated, and its gate drops
`sys/`, `ch/` and `drv/` key prefixes *by design*. That gate is the only
thing that makes an unauthenticated room safe. Granting a browser peer
the `sys/` rights a deploy needs would remove the property that makes the
mechanism acceptable, so the room is the wrong vehicle — not a
restriction to be relaxed.

Recorded as a possible later **LAN-only** option. It would need, at
minimum:

* a signature-gated `sys/loader/*` passthrough in the room gate —
  commits only, verified against the node's pinned key, and **never**
  `sys/trust/claim`;
* a native WebRTC peer inside `mw-posix-node` (it has none today);
* a TURN server for anything that is not the same LAN, which puts a
  relay in the trust path.

That is a larger change than the WSS route and buys only NAT traversal,
so it waits until something actually needs it.

### 5.3 The browser↔mesh transport for M9 is undecided, on purpose

The brief named `middleware/src/zenoh/wsbridge.rs` as the WSS mesh
bridge. It is not one: it is a native-host, loopback TCP↔WSS framing shim
used only by the `mw-updates` client, gated on the `zenoh-ws` feature,
pulling tokio and rustls, and never compiled to wasm.
`middleware/docs/browser-mesh.md` describes WebRTC between browser tabs,
with no zenoh involvement. There is no code path today that joins a
browser to the zenoh mesh.

A browser also cannot hold an mTLS client identity in a way the mesh can
use: client-certificate selection is a user-agent and OS decision, not a
`fetch` parameter, and zenohd's subject model offers only
`cert_common_names` over TLS links or usernames — neither reachable from
a page. So M9 needs a **server-side terminating endpoint**: it
authenticates the browser by something a page *can* present (an OIDC
bearer over WSS), maps that identity onto operator rights under the same
ACL as a `tool-*` mTLS client, and speaks zenoh on the mesh side. That is
a new middleware subsystem, and M9 must design it before it builds
anything. See §8.

---

## 6. Failure modes

Each of these has a distinct cause and deserves a distinct message.
`aluda deploy` is expected to name the remedy, not just the symptom.

| Symptom | Cause | Remedy |
| --- | --- | --- |
| `Unable to connect to any of [tls/…]` | router down, wrong port, or no credentials passed | check `MW_ZENOH_ROUTER`; confirm `--zenoh-tls-dir` holds `ca`, `cert`, `key` |
| TLS `UnknownIssuer` at the router | `cert` is a leaf without its issuing CA | present the chain: leaf then issuing CA, in one `cert` file |
| TLS `unknown ca` | credential from the wrong PKI, or `ca` is not the root the router trusts | re-enrol against the right issuing CA |
| handshake succeeds, every key `Denied` | certificate CN is not a subject in the router ACL | enrol with a CN the ACL lists (`tool-<name>`), or add the subject |
| `no such file` for `<dir>/key` | `mwctl enroll` writes `cert`, `ca` and `serial` — **never** a `key` | place the P-256 key from `mwctl key new --p256` in the same dir as `key` |
| `--zenoh-tls-dir` ignored, connection unencrypted | the endpoint is not `tls/…`; TLS parameters are attached only to `tls/` endpoints | use a `tls/` locator |
| node never answers `sys/info` | node offline, wrong node id, or node not connected to this router | `mwctl scout`; check the node's `MW_ZENOH_ROUTER` |
| `upload`/`start` `Denied` on a claimed node | signed by a key the node has not pinned | sign with the pinned key, or re-claim with presence |
| `upload`/`start` `Denied`, right key | **the gateway blocker** — see §7 | needs the middleware change in §7 |
| commit refused, version not greater | `min_version` monotonic counter | pass a higher `--version` |
| `commit` reports "CRC-32 mismatch", or `bind` reports `Denied`, on a rig that was working | a deploy step's answer arrived after its attempt's timeout and `mwctl` resent it — see §6.1 | fixed upstream; a middleware checkout older than "mwctl: a resend reuses its request's correlation id" has it |
| trajectory passes, HIL-04 latency over budget | the network, not the controller | reported as a latency failure; do not widen the tolerance to hide it |
| PKCS#11 operator key with `--zenoh-tls-dir` | rustls has no PKCS#11 provider, so a token-held key cannot be a TLS client key | use a file-backed P-256 key for the *mesh identity*; a token key is still right for *payload signing* |

### 6.1 The C5 rig's intermittent deploy failure, and why it was not the PTY

`hil_tc1_within_hil_tolerance` failed intermittently with two symptoms
that both look like a broken link: `sys/loader/commit` rejected with
"the device rejected the image: CRC-32 mismatch or incomplete
transfer", and `sys/payload/bind` rejected with `Denied`. Neither was
the transport. The rig, `socat`, the PTY options and
`middleware::serial::frame` were all correct, and nothing was lost or
reordered — a PTY is a byte stream and does neither.

The cause was in `mwctl`'s host-side retry. Every attempt at a request
took a **fresh** correlation id. A resend exists for a request that
never arrived, but a request may equally have arrived, been acted on,
and had only its *answer* delayed past the attempt's timeout (2000 ms
for `bind`, 5000 ms for `commit` — see `CtlLink::SERIAL_TIMEOUT_MS` and
middleware's `Pace` floors). The delayed answer then matched no id the
host was waiting for and was discarded as stale, while the resend —
being a replay — was refused by the node's own protections, which were
doing exactly their job:

* `TrustState::accept_binding` requires a binding version above the
  last accepted, with **no exemption for a local serial port**, so the
  second `bind` is `Denied`;
* a second `sys/loader/commit` meets `Loader::Idle` (the transfer
  completed on the first) and is `InvalidRequest`, which `mwctl`
  renders as the CRC-32 sentence above.

So the host reported the duplicate's refusal and discarded the real
success. It went unnoticed for as long as it did because the one key
that is resent often — `sys/loader/chunk` — is deduplicated by offset
in the loader, so for chunks the defect was harmless.

Fixed upstream by giving each *request* one id that every attempt
carries, as `middleware::rpc::Call` already did over ESP-NOW. No
tolerance was widened and no retry added: the rig is unchanged. The
evidence is in middleware's CHANGELOG under "A resend reuses its
request's correlation id"; the diagnosis needed a delay-injecting PTY
relay, because a quiet machine answers in about a millisecond against
a 2000 ms budget and never reproduces it.

What this rules out for the fleet rungs: an intermittent `Denied` or
"CRC-32 mismatch" on a rung that was previously green is a
*correlation* question before it is a trust question. The attributable
identity (§3.2) was never in doubt in any of these runs — the node
verified the signature it was given, accepted the first copy, and
refused the replay.

---

## 7. The M7 prerequisite: signed deploy over the mesh

Verified by running it, not inferred. On middleware `main`, with a real
`zenohd` 1.10.1, a real three-layer PKI and a real `mw-posix-node`
connected through the router:

* `sys/info` and `sys/manifest` over `--zenoh --node <id>`: **work**.
* `sys/loader/begin` — step 0 of a signed upload — **`Denied`**, with the
  node claimed and every deploy key allowlisted.
* signed `sys/payload/start`: **`Denied`**. Unsigned: `Denied`.
* `sys/trust/claim`: not served over the mesh (§4, by design).

Cause, isolated by varying one thing at a time: the same request on the
same handler succeeds with an authenticated principal and fails without
one. `middleware/src/zenoh/responder.rs` never sets
`RequestMeta::principal` — a zenoh query carries no principal — and the
gateway's update gate (`middleware/gateway/src/update.rs`) refuses any
`sys/loader/*` or `sys/payload/start|stop` request whose caller is not a
known updater. `posix-node/src/sysnode.rs` documents this directly.

So C6 needs an upstream change. The chosen shape, and why:

**Route the deploy keys straight to the node's controller and gate them
on the device's own signature**, exactly as `sys/os/*` already is
(`posix-node/src/sysnode.rs` `is_direct`, with the signature gate in
`posix-node/src/os.rs`). The precedent exists, already works over the
mesh with no principal, and is the stronger model: the node verifies the
operator's signature against the key *it* pinned, rather than trusting a
transport-asserted principal. The alternative — carrying a self-asserted
principal in the query attachment — would make `middleware/src/zenoh.rs`'s
documented "the responder authenticates nothing" false and put policy
weight on an unauthenticated field.

Two defects must land with it, or the change opens a hole:

* a signed `start`/`stop` body is `InvalidRequest` on a posix-node: every
  other transport verifies the signature and strips the body to empty
  before dispatch, and the posix node passes the raw body through;
* `bind` is sent unsigned over the mesh (`--key` is optional for it), and
  the posix node treats network-origin requests as local, so it would
  accept an unsigned binding from the network.

**Status at M7: landed.** That change is on middleware `main` as
"posix-node: a signed deploy straight off the mesh". The deploy keys
(`sys/loader/begin|chunk|commit`, `sys/payload/bind|start|stop`)
are routed straight to the node's controller and gated on the device's own
signature, exactly as `sys/os/*` already was. Verified by running it, not
inferred: against that middleware, aluda's C6 rig takes a signed payload
from `sys/loader/begin` through `commit`, `bind` and `start` over the mesh,
the node reports `payload status: running`, and `sys/payload/binding`
reports the digest aluda signed. `aluda deploy` therefore runs the whole
sequence remotely with nothing driven locally, and
`fleet_c6_uploads_and_starts_remotely` is the test that says so.

Against middleware `main` **without** that change those keys are still
`Denied`, and the C6 end-to-end tests fail rather than skip — they are
asserting the middleware contract, so a silent pass would be worse. CI
goes green on the C6 job once the change is merged.

Two further notes from running it:

* `sys/trust/info` is not served over the mesh by a posix node (it is not
  in the gateway's default allowlist, it is not routed straight to the
  controller, and `gw/sys` classifies everything under `sys/trust/` as
  `Never`). The claim check therefore reads the node's own record on
  `sys/node/status`, which the router ACL already admits for a `tool-*`
  subject.
* `sys/payload/binding` *is* admitted by the router ACL but has to be
  listed in the node's `MW_GATEWAY_SYS_ALLOW` as well (at most eight
  keys), or the gateway will not forward it. Without it a C6 evidence
  record's `node.payload_sha256_confirmed` is `null` — honest, but a
  weaker record.

---

## 8. How M7 gets exercised against a live mesh

Not now: the live mesh comes up after the root ceremony, and nothing in
Phase 2 touches a cluster, a real router, a real admin server or any key
on real hardware. When it does come up, this is the procedure. No address
is written here; every one comes from the environment.

```bash
# 1. once per operator: a mesh identity and an enrolled tool certificate
export MW_AUTH_ISSUER=https://auth.example.com/realms/mesh
export MW_ADMIN_URL=https://admin.example.com

mwctl auth login                                  # device flow; prints a code to enter
mwctl key new --p256 ~/.mesh/tool.key             # the mesh identity key (PKCS#8 PEM, 0600)
mwctl enroll --profile tool --cn tool-<name> \
      --p256 ~/.mesh/tool.key --out-dir ~/.mesh/tls
cp ~/.mesh/tool.key ~/.mesh/tls/key               # enroll writes cert, ca, serial — not key

# 2. once per operator: name the payload signing key (separate!) to mwctl
export MW_SIGNER=pkcs11:<label>                   # or a key file from `mwctl key new`
mwctl signer                                      # the signer in effect, and its public key
#   once per node, pin it: on the node, as root:
#     mw-posix-node trust accept <fingerprint>

# 3. every deploy
export MW_ZENOH_ROUTER=tls/router.example.com:7447
aluda deploy --node <kd240-node-id> \
             --router "$MW_ZENOH_ROUTER" \
             --creds ~/.mesh/tls \
             --scenario tc1_nominal
```

The expected result is the C6 verdict table, the HIL-04 stats and a C6
evidence record. A first live run should be done against a node that is
not doing anything else, with the scenario that has a golden
(`tc1_nominal`), so that a disagreement is attributable to the rung and
not to the model.

---

## 9. What Phase 2's later milestones rest on

Recorded here so M8 and M9 start from evidence rather than the premise
each was proposed with.

### M8 — aluda in the browser, deploying over Web Serial

**Status: landed.** The load-bearing question — can a non-extractable
WebCrypto key produce a signature a middleware node accepts? — is
**yes, with no middleware protocol change**, and that is now asserted
rather than inferred: `p256_commit_signature_verifies`
(`crates/aluda-payload-image/tests/commit_signature.rs`) signs the
54-byte message over an image this repository produces and verifies it
with `middleware::loader::trust::verify_signature`, the function the node
runs. P-256 is also the right curve for a browser: WebCrypto Ed25519
needs Chrome 137+, ECDSA P-256 is universal.

Two corrections to the shape, both still true:

* **The Wire tab's upload is unsigned.** It runs
  `mwctl --port web wire --json wire.json` with no `--key`, so its commit
  body is empty — accepted only by an *unclaimed* device. It is not the
  path to reuse for a signed deploy.
* **The signed browser upload already exists, and it is not mwctl.** It
  is the Device tab, in TypeScript, driving Web Serial directly:
  `web/src/device/upload.ts` `trustedUpload(...)` → `web/src/trust/crypto.ts`
  `signImage(...)`, with the non-extractable key in IndexedDB
  (`web/src/trust/keyStore.ts`, which refuses to store an extractable
  private key). That is the path M8 reuses; the in-page mwctl keeps only
  the place it already earns (compiling, `--port web` plumbing).

#### What the aluda-side blocker turned out to be

The blocker was recorded as "`aluda_codegen_wasm::build_all` shells out
to `cargo` and `rustc`, so M8's first task is splitting the pure
generator from the filesystem-and-process driver". That split was
necessary and insufficient: **a page that can emit Rust source still
cannot compile it.**

What M8 does instead is in `docs/payload-image.md`, with the
measurements. In outline: the generated payload keeps its seven
parameters in one contiguous 56-byte block of its own data, read once
behind an optimization barrier; `aluda-payload-image` (a `no_std` crate
with no filesystem or process API available to it) produces a
deployable image by rewriting those 56 bytes; and the native build
driver calls that same function, so a browser-made image and a
natively-made one are the same bytes. `template_patching_equals_a_baked_build`
builds each reference image **both** ways — patched, and compiled from a
crate with the parameters in its source — and compares them byte for
byte.

The two alternatives were measured and rejected: emitting wasm from the
IR would mean re-implementing six `libm` kernels bit-for-bit, which is
the equality rung C3 exists to prove; and rewriting a built image's
parameter *constants* cannot work, because the optimizer folds derived
values (`-wmax`, four sites) and for `kw = 1.0` — TC-4, one of the three
reference sets — deletes the multiply outright, leaving nothing to
rewrite and a structurally different image.

Cost: `payload.wasm` grew 10,453 → 10,667 bytes (+2.0%), and
`aluda build` now compiles one image instead of three. The determinism
ladder is unchanged: the browser-path images go through the same SIL rung
C3 gate as the native ones (per-tick bit-identity against the host
reference, TC-1/2/4 against `golden/robot.toml`, TC-3's failure
signature, and the RL-019 per-call fuel budget), because
`ALUDA_SIL_WASM=<dir>` points that harness at any image root.

Browser support: Chrome and Edge desktop only. Web Serial exists in
neither Safari nor Firefox nor on iOS, and JSPI — needed for any mwctl
command that touches the port — has the same reach. `aluda-app` reports
that as an unsupported-browser message naming what is missing, not as a
failure (`unsupported_browser_is_reported`). The trust and threat model
of the browser-held key is §3.5.

What a live run still needs, which nothing here can provide, is in
`middleware/web/docs/browser-enrolment.md`: the admin server must accept
a `tool-*` CN and must answer a CORS preflight, and the realm must list
the page's origin as a web origin for a public client. The committed demo
server does neither.

### M9 — the browser to a remote node

**The transport is decided and built.** It is `mw-wsgw`, a top-level
middleware service: a server-side terminating endpoint holding a normal
`tool-*` mesh identity, authenticating a page by an OIDC bearer that buys
a one-time ticket, and signing nothing. §10 is the proposal it came from
and §11 is the five places that proposal was wrong; `middleware/docs/wsgw.md`
is the service itself, and it is authoritative on the protocol, the
ticket exchange, the bounds, the measured latency and the two silent
gates. §5.3 ("undecided, on purpose") is superseded by both.

What landed on **this** side, with AL-WEB-12/13/15/16/17/18:

* `deploy::DeployTarget` — `WebSerial` or `RemoteNode { base_url, node }`
  as data beside the `DeployBackend` seam, modelled on `CtlLink` for the
  reasons that file gives. The capability question became per target: a
  remote deploy needs a secure context (`crypto.subtle` signs the commit)
  and an endpoint, and needs neither Web Serial nor JSPI — so Safari and
  Firefox, which M8 reports as unable to deploy, can deploy to a node.
* Live telemetry in the Scope pane: a second `Recorder` on `AppState`,
  polled from `AludaApp::show` beside the deploy's event stream, drawn as
  a second line per unit group through the same SIM-09 decimation.
  Bounded at 15,001 samples per trace, and it says when it stops.
* A verdict against the **simulated run**, not a golden file: there is no
  filesystem in a browser. It reuses `verdict.rs`'s row shape and its
  three rules, judges the §7.5 trajectory rows and reports the timing
  rows, because the page does not close the loop — the node's payload
  does, at its own cadence.
* A measured round trip, summarised by `aluda_sim::stats::Summary` (moved
  out of `plant.rs`, which re-exports it) so the browser figure uses the
  **same** nearest-rank p95 rule as the C5 and C6 figures in §4.

**No rung is claimed, and none is reserved.** §7 of
`middleware/docs/wsgw.md` measures the endpoint at 1.014 ms mean round
trip, 2.304 ms p99 and 3.261 ms max through a real router and a real
node, release builds both ends, at a 10 ms cadence — which makes a 10 ms
`Ts` *look* sustainable with roughly four times the p99 as headroom. It
has not been run: no closed loop against the goldens has crossed this
endpoint. §10.4's property 5 already says what a rung claimed without
that measurement would be worth — "reporting a trajectory pass while the
latency budget is blown is a failure, not an average" — and §7 upstream
says the same about its own numbers. What is claimed is a signed deploy
and read-only telemetry, and the pane says so in those words.

Also still open upstream, and unchanged by this increment: the PKI's
production ceremony has not been run and nothing is enrolled on the mesh;
the `mw-deploy.js` bundle has to be rebuilt with the mesh exports before
a page can reach the endpoint at all (`docs/middleware-pin.md`); and the
realm, router and ingress deltas in `middleware/docs/wsgw.md` §6 are a
deployment repository's, not this one's.

---

## 10. M9 design proposal: an authenticated endpoint, not a second authority

M9's one architectural choice is what the browser talks to. Four shapes
were considered; three are rejected on evidence already in this
document.

### 10.1 Rejected: zenoh's own `ws` transport behind a reverse proxy

zenoh has a `ws` link type, so the shape is tempting: terminate TLS at
HAProxy, speak zenoh-ws to the router, and give the browser a client
certificate minted from its WebCrypto key.

It fails three ways, each independently fatal:

* **There is no zenoh client for a page.** zenoh's Rust client pulls
  tokio and quinn; neither builds for `wasm32-unknown-unknown` or
  `wasm32-wasip1`, and there are no sockets in a page to give it. The
  in-page `mwctl` (which really does run, under JSPI, in the Wire tab) is
  built *without* the `zenoh` feature for exactly this reason.
* **A browser cannot present a client certificate from a `CryptoKey`.**
  Client-certificate selection is a user-agent and OS decision, not a
  `fetch` parameter, and a non-extractable WebCrypto key cannot be handed
  to the browser's own TLS stack. This is the same wall as §5.3.
* **It would collapse default-deny.** zenohd matches subjects on the
  client certificate's CN over a TLS link. Behind a proxy the router sees
  the *proxy's* certificate, so the ACL would have to grant the proxy
  every operator right and trust it to discriminate — replacing a
  default-deny ACL with "whatever the proxy decides".

### 10.2 Rejected: the in-page mwctl over the mesh

`mwctl` already runs in the page as `wasm32-wasip1` with a hand-written
WASI shim and JSPI-suspended serial imports. Reusing it for the mesh
would keep one implementation of the deploy sequence, which is the right
instinct (§5.1). But `--features zenoh` cannot be built for either wasm
target, and the WASI shim has one preopened directory and a serial port,
not sockets. Recorded because the question will be asked again.

### 10.3 Rejected (for a rung): the node polls an authenticated queue

Invert the direction: the browser POSTs to an authenticated HTTP
endpoint which publishes onto the mesh, and the node picks the work up.
This is §10.4 with the streaming removed, and it loses the thing the
ladder needs: the plant loop is a pose-out/wheels-in round trip inside
`Ts = 10 ms`. A store-and-forward queue cannot carry that. Keep it on
the shelf as a deploy-only fallback; it is not a rung.

### 10.4 Proposed: a server-side terminating endpoint (`mw-wsgw`)

A new middleware service that authenticates the browser by something a
page *can* present, maps that identity onto operator rights under the
**same** router ACL as a `tool-*` mTLS client, and speaks zenoh on the
mesh side.

```
   browser (aluda-app)                 mw-wsgw                    zenohd            mw-posix-node
   ───────────────────                 ───────                    ──────            ─────────────
   WebCrypto P-256 key  ──signs──┐
   OIDC bearer ────WSS───────────┼──▶ introspect token
   {node, key, body} ────────────┘    map identity → operator
                                      key allowlist
                                      zenoh CLIENT session   ──mTLS──▶  ACL by CN  ──▶  verifies the
                                      with its own tool-<id>                             signature
                                      mesh identity                                      against its
                                                                                         pinned key
```

Five properties, in order of weight:

1. **The endpoint is a transport, not an authority.** It never signs
   anything. The 54-byte commit signature and the 29-byte control
   signature are made in the page by the non-extractable key and pass
   through opaque. A compromised endpoint can deny service, read
   telemetry and lie to the operator — it **cannot** change what a node
   runs, because the node still verifies against the key *it* pinned
   (§3.2, and M7's landed change routing the deploy keys straight to the
   node's controller). This is what keeps M8's trust model intact across
   M9, and it is the property every other option loses.
2. **One ACL, not two.** The endpoint holds a normal `tool-<name>` mesh
   identity from the three-layer PKI and is a zenoh **client**, exactly
   like `mwctl` today — client, not peer, because zenoh 1.10 does not
   relay between two peers of one router (§2). So the router's
   default-deny ACL keeps deciding what may be reached, by CN, with no
   new policy surface.
3. **Its own key allowlist, narrower than the ACL.** The endpoint admits
   only the deploy keys (`sys/loader/begin|chunk|commit`,
   `sys/payload/bind|start|stop`) and the read keys a Scope pane needs
   (`sys/info`, `sys/manifest`, `sys/node/status`, `sys/payload/binding`,
   and `app/**`). Never `sys/trust/claim`: claiming needs presence, and
   that is not negotiable (§4). A compromised *page* therefore cannot
   ask for an arbitrary key even where the ACL would allow it.
4. **The endpoint's identity is recorded as asserted.** An evidence
   record from M9 names the endpoint and the OIDC subject as
   *transport-asserted*, with `authenticated_by_node: false`, exactly as
   C6 does for the operator CN (§3.1). The attributable identity stays
   the payload signing key fingerprint. Writing the OIDC subject down as
   though the node had authenticated it would be a lie in an evidence
   record.
5. **It does not claim a rung until it is measured.** C6's numbers are
   0.9–1.2 ms mean pose→wheels on loopback (§4). A WSS hop through a
   browser event loop, a token check and a zenoh session will be worse by
   an unknown factor, and a 10 ms `Ts` lock-step may simply not survive
   it. So M9's first increment is **a signed deploy plus read-only
   telemetry**, with the HIL-04 latency/period/staleness stats reported;
   a new rung (call it C7) is defined only from those measurements, the
   way the C6 profile was. Reporting a trajectory pass while the latency
   budget is blown is a failure, not an average.

### 10.5 Blast radius

**In middleware** — a new subsystem, which is why M9 designs before it
builds:

| Change | Shape |
| --- | --- |
| `tools/mw-wsgw` (new binary) | WSS listener, OIDC introspection (reuse the admin server's RFC 7662 path and `MW_AUTH_ISSUER`), identity→operator mapping, key allowlist, one zenoh client session per authenticated session |
| a `wsgw` cargo feature | pulls tokio, rustls, a WebSocket crate and the zenoh stack; must stay off by default, like `zenoh` and `auth` (§5.1) |
| `web/src/mesh/wsgw.ts` | the browser client: one `WebSocket`, request/response correlation, reconnect, and the `RequestClient` shape `web/src/device/requester.ts` already defines — so `trustedUpload` works over it unchanged, which is the point |
| nix module + image | a service module beside the posix-node and zenohd ones |
| tests | an in-process gateway against the existing `mtls_lite`/zenohd container harness; the browser client against a fake socket, as `web/test/fakeDevice.ts` does for serial |
| docs | `docs/browser-mesh.md` must stop being the only answer to "browser and mesh"; it is WebRTC between tabs and says so, but the names collide |

Note what is *not* needed: no protocol change, no node change, no ABI
change. The node already serves the deploy keys over the mesh gated on
its own signature (§7), and `trustedUpload` already speaks the loader
protocol. M9 is a transport and an authorisation boundary, nothing more.

**In homelab-flux** (realm and cluster config is GitOps there; none of it
is done here):

* a Deployment, Service and route for `mw-wsgw`, terminating TLS;
* a secret holding the gateway's **own** `tool-<name>` mesh identity
  (`cert` as leaf-then-issuing-CA, `ca`, `key`) — the gateway must be
  enrolled like any operator, and its CN added to the router's ACL
  subject list, which §8 of `middleware/docs/pki-three-layer.md` already
  describes as a separate PR;
* Keycloak: the page needs an in-browser sign-in, and the committed
  configuration cannot serve one. The `mwctl` client is public with the
  **device grant only** and has no web origins, so even the device flow
  fails from a page on CORS. Minimum delta: **add the page's origin to
  `webOrigins` for a public client.** If authorization-code + PKCE is
  wanted instead of the device flow, that needs a **new public client**
  with Standard Flow enabled, `redirectUris` for the page, `webOrigins`,
  and PKCE `S256` required — plus the audience mapper so the gateway's
  introspection accepts its tokens, and `offline_access` if long
  sessions are wanted (it is currently an optional scope of `mwctl`
  alone). **Recorded as a follow-up for homelab-flux; not done here, and
  not guessed at.**
* CORS on `$MW_ADMIN_URL/api/enroll` plus an `OPTIONS` handler, and
  acceptance of a `tool-*` CN there — needed by M8's enrolment too
  (`middleware/web/docs/browser-enrolment.md`).

**In aluda** — small, because the seam is already there: the Deploy
pane's `DeployBackend` gains a second implementation that targets the
endpoint instead of a serial port, and the Scope pane gains a live trace
source. The payload generation, the signing and the evidence builder are
unchanged.

---

## 11. What M9 built, and where §10 was wrong

§10 was a proposal. Five things changed when it met the code, and they are
recorded here rather than edited into §10 silently — a design document whose
rejected alternatives quietly become the shipped ones teaches nobody anything.

### 11.1 Not `tools/mw-wsgw`, and not a `middleware` feature

`tools/` in middleware holds operator CLIs (`mwctl`, `mw`, `mw-pki`,
`mw-key`); services are top-level (`service/`, `gateway/`, `posix-node/`,
`updates/`). `updates/` is the precedent this follows exactly: a top-level
tokio+rustls network service depending on `middleware` with zenoh features
and on `mwctl` for its device operations.

So it is a top-level `wsgw/` crate, `mw-wsgw`, with **no new feature on
`middleware` at all** — which is better than §10's "a `wsgw` cargo feature
that must stay off by default", because a separate crate cannot be switched
on by accident.

### 11.2 The protocol is the serial protocol, not a `RequestClient`

§10 proposed the browser client as a `RequestClient` (`request(key, body)`),
on the grounds that `trustedUpload` would then work over it unchanged. That
is the right goal and the wrong seam: `trustedUpload` takes a
`DeviceClient`, which is built over *byte streams*, not over a request
function.

What actually keeps one implementation of upload is carrying the
**frame protocol itself** over the socket as binary messages, and giving the
page a `PortLike` adapter — the shape `deploy({ port })` already injects in
its tests. `DeviceClient`, `trustedUpload` and the published `deploy()` then
run over the mesh with nothing forked, which is more than §10 promised.

It also means the endpoint parses a frame only far enough to read a key and
a correlation id, so the signature bytes pass through opaque. The transport
property §10.4 asked for is a consequence of the protocol choice rather than
a discipline someone has to maintain.

### 11.3 A one-time ticket, because a browser cannot set a header

§10 did not say how the bearer token reaches the endpoint, and the obvious
answer does not exist: `new WebSocket(url)` takes a URL and a subprotocol
list, and there is no `Authorization`. A token in the query string lands in
access logs; a token in `Sec-WebSocket-Protocol` lands in the same places.

So the bearer is checked on a `POST /api/session` — where `fetch` *can* set
a header — and buys a single-use 30-second ticket, bound to the node and to
the token's own expiry, which is what appears in the WebSocket URL. The
reasoning is in `middleware/wsgw/src/ticket.rs`; the point is that a leaked
log line is then worth nothing.

### 11.4 No reconnect

§10's blast-radius table said the browser client would do "reconnect". It
must not, and this is the same lesson as §6.1: a transport that silently
reconnects mid-upload resends a signed commit, and the node refuses a replay.
A dropped connection is reported and the operator reconnects. Retrying a
non-idempotent signed request behind the caller's back is exactly the class
of bug that made the C5 rig look flaky.

### 11.5 Telemetry is two changes, not one

§10.4's key allowlist listed `app/**` as the read side. A zenoh ACL rule
covers a message only if the rule's key expression *includes* it, so a
router rule granting `app/proc/*/state` does not grant `app/**` — and this
rig already knows that, because `tests/support/router_config.rs` widens its
own test router to `app/robot/**` for exactly this reason (§4).

The endpoint's telemetry allowlist is therefore **empty by default**: a
deployment names the expressions it means *and* the router is changed to
grant them to the endpoint's certificate. Defaulting it to all of `app/`
would have made the endpoint's own list wider than the ACL, which is the one
thing §10.4 property 3 says it must not be.

### 11.6 The identity the page learns is an operator, not a subject

§10.4 property 4 says an M9 evidence record names the endpoint and the
**OIDC subject** as transport-asserted. The subject is not what the page
learns, and the record is not built — but the gap is narrower than
"nothing": the `ready` envelope carries `operator`, the verified address
the endpoint's token introspection reported and its `MW_WSGW_ALLOW`
matched (`middleware/web/src/mesh/wsgw.ts` `WsgwReady.operator`).

So the Scope pane shows it and labels it, in words, as asserted by the
endpoint and not by the node (`AL-WEB-20`). That label is the whole
requirement. It sits one line under the node id, which the node itself
answered with, and the two are worth different things: a compromised
endpoint can write any address it likes there, and the node learns
neither the address nor the endpoint's name (§3.5). The attributable
identity is unchanged — the payload signing key the node pinned.

What is still missing for `AL-WEB-14` is therefore not a field but a
record: `aluda_hil::evidence` writes `operator.cn_asserted` with
`authenticated_by_node: false` for a caller that holds a certificate, and
a browser holds none. Reusing that shape from a page is an increment, not
a line to tick.

### 11.7 PKCS#11 for the mesh identity: not possible

`middleware::zenoh::ClientTls` is three PEM file paths and zenoh 1.10 reads
them from the endpoint's own configuration; rustls has no PKCS#11 provider.
The endpoint's mesh identity is therefore a file-backed key, as §6's failure
table already records for `mwctl`. A token key remains right for *payload
signing* — but this endpoint never signs, so it holds no signing key at all,
which is a better answer than a token-held one.

---

## 12. M10: a fleet view, or a PIL rung — decided, and built

M10 offered two shapes and asked for the decision to be made on evidence
from M7–M9 rather than on preference. **The decision is the PIL rung**,
and the fleet half that *is* buildable without blocked external work —
deploying to a selection of nodes, with the evidence coming back from
each member — was built beside it.

Not because a fleet *view* is unwanted: it is the obvious next thing the
app wants. But every way of **listing** the enrolled nodes and the digest
each runs needs a middleware or deployment change that is not this
repository's to make, and a read-only pane over data nobody can produce
is a mock with a progress bar. So the listing is recorded as blocked,
precisely (§12.1); the deploy path learned to target a fleet anyway, with
the selection as an explicit node-id list (§12.6); and the rung the
ladder has never had was built (§12.2–§12.5).

Evidence read against middleware at `8876a14`
(`main-latest-93-g8876a14`) and against the three M7–M9 rigs.

### 12.1 Why the fleet *listing* is blocked, named precisely

**There is no enumeration anywhere a browser or `aluda deploy` can
reach.** Four candidates, each ruled out by reading the code rather than
the intent:

| Candidate | What it actually is | Why it cannot list a fleet |
| --- | --- | --- |
| `mw-wsgw` (M9's transport) | `MW_WSGW_NODE` — **one** node id | Its whole route table is `/api/session`, `/ws`, `/healthz`, `/metrics`. A `POST /api/session` names the node it wants and a `hello` naming any other node is refused (`middleware/docs/wsgw.md` §10). Every forwarded request is `Target::Node(node)`. There is no list frame and no wildcard. |
| the admin server | `/api/enroll`, and nothing else (`middleware/scripts/demo/admin.py`, `tools/mwctl/src/enroll.rs`, `web/src/trust/enroll.ts`) | Enrolment issues a certificate. It keeps no queryable registry of what it issued, so "enrolled nodes" has no endpoint to come from. |
| `mwctl scout` | the one real enumeration: a single wildcard query on `@mw/node/*/sys/info`, merged with multicast `Hello`s and the routers' admin spaces (`middleware/tools/mwctl/src/scout.rs`) | **It cannot run on aluda's mesh.** `scout::shell::run` takes only a duration, scouts with `zenoh::Config::default()`, and keeps only locators starting `tcp/` — so it discards the `tls/` locator and passes no client credentials. There is no `--zenoh-tls-dir` on `scout`, and C6/M9's router is mutual-TLS, default-deny, subjects by certificate CN (§2). |
| `equus-express` | a separate repository (`github.com/jvishnefske/equusferusExpress`), deployed from `homelab-flux` | Its registry holds `device:<id>` identities minted by the *edge* CA — a different PKI and a different identity shape from a `mw-posix-node` id — and it knows nothing about what payload a node runs. It is also not checked out beside this repository, so a client for its API would be written against a guess. |

**And the digest half is blocked separately.** "The digest each node
runs" is `Binding.image_sha256`, read back over `sys/payload/binding`
(`middleware/src/loader.rs`, rendered by `tools/mwctl/src/report.rs`). A
`mw-posix-node` with the default allowlist **does not serve that key**:
the router's ACL permits it, the node declares no responder, and it has
to be added to that node's `MW_GATEWAY_SYS_ALLOW` — at most eight keys —
per node (`middleware/docs/wsgw.md` §8; §7 above already records this as
why a C6 record's `node.payload_sha256_confirmed` can be `null`). So even
with a node list in hand, the digest column would be empty on every node
nobody had reconfigured.

What that leaves of a *read-only fleet view* is a table of the node ids
an operator typed in, with a digest column that mostly says *not served*,
demonstrable only against an mTLS mesh that does not exist yet — the
production PKI ceremony has not been run and nothing is enrolled (§8,
§9). Shipping that under the name "fleet view" would be the kind of claim
§10.4's property 5 exists to prevent.

So the listing is recorded here as blocked, with the two things that
would unblock it, in order of weight:

1. **An enumeration a page can call.** Either `mw-wsgw` grows a
   `GET /api/nodes` answering from one wildcard `@mw/node/*/sys/info`
   query under its own `tool-*` certificate — which is *one* query it
   already has the session for, bounded by the router ACL, and discloses
   nothing a page could not learn by asking for each node in turn — or a
   `--zenoh-tls-dir` on `mwctl scout` for the native side. Both are
   middleware's.
2. **`sys/payload/binding` in each node's `MW_GATEWAY_SYS_ALLOW`.** A
   deployment's change, per node, and the only way a digest column is
   ever anything but `null`.

Neither is faked here, and neither is waited for: §12.6 is the half that
does not need them, and when the first lands the pane is a small
increment on M9's existing `DeployTarget`/wsgw path.

### 12.2 What a PIL rung is, and what makes it one

The ladder's rungs differ in realism (§1). C1 is the reference kernel in
process; C3 runs the real image under `wasm-host`; C5 and C6 put it on a
real node on a wall clock. A **processor**-in-the-loop rung sits between
SIL and HIL: the code runs on the real target processor's own code path
while the plant stays simulated.

| rung | what closes the loop | what is real | equality |
| --- | --- | --- | --- |
| C1 | `aluda-sim` reference kernel | nothing but the arithmetic | bit patterns |
| C3 | the real image under `wasm-host`/wasmi | the image | bit patterns, per tick |
| **C4** | the real image under `wasm-host`/`wasm-micro`, **at a target's limits** | the image, **the target's runtime and budgets** | bit patterns, per tick, **plus the target's memory rows** |
| C5 | a signed payload on a local `mw-posix-node` | the node, the link, the clock | §7.5 wall-clock |
| C6 | the same, remote through an mTLS mesh | and the mesh | C6 tolerances (§4) |

Two halves make C4 a rung rather than a second run of C3.

**The generic model stays the contract.** The plant, the controller,
their connection and the scenarios are the model/IR/sim spine, unchanged
from C1: one scenario source
(`aluda_sim::robot::reference_scenarios`), one golden file
(`golden/robot.toml`), the same lock-step loop, the same per-tick
`to_bits` equality against `aluda_robot_core::controller_step` from
k = 0. That is the "in-the-loop" half — the plant is simulated, and the
question asked of the controller is the same question C1 asked.

**A physical model parameterises the target.** `models/targets/*.toml`
(`aluda_rung::physical`) is the other half: which interpreter that
target's firmware links, the heap arena it gives a payload, the
linear-memory cap it enforces, the largest image its store accepts. Each
number is a fact of middleware's own firmware profiles and each file
cites the file it was read from. A physical model may also overlay the
plant — a real rig's wheel radius is not the model's — and when it does,
`PhysicalModel::golden_applies` is `false` and the golden file is
withdrawn as that run's baseline, because the golden is the generic
model's answer and a re-parameterised plant is a different question.

**Why the interpreter is the thing that moves.** What C3 has never
varied is the interpreter, and `wasm-host` has two:

* **`wasmi`** (its default) — validates and translates each module. This
  is what `mw-posix-node` links, so it is the interpreter C3, C5 and C6
  have all been measuring.
* **`micro`** → the `wasm-micro` crate: `no_std`, no allocator required,
  no validator, interprets the image **in place**, fuel at one unit per
  instruction. It exists because wasmi needs CAS atomics and therefore
  does not build for `thumbv6m-none-eabi` (RP2040) or
  `riscv32imc-unknown-none-elf` (ESP32-C3) — `firmware/Cargo.toml`'s
  `wasm-micro` feature is how those chips get a payload runtime at all,
  and a base firmware comes out 450–800 KB smaller for it.

So the backlog item "additional middleware node targets beyond
`mw-posix-node` (e.g. ARM Cortex-M nodes) up the same determinism ladder"
rested on a premise nobody had run: **that the payload computes the same
bits under the interpreter a small target would run it on**, inside the
budgets that target gives it. Rung C4 is that measurement, and
`docs/middleware-pin.md` already reserved the letter for an in-process
rung ("Rungs C3/C4 stay in-process").

### 12.3 What C4 found

Three answers. The first was hoped for, the second is a number nobody had,
and the third is a margin worth knowing about.

**The bits are identical.** All four reference scenarios pass the same
gate C3 passes — per-tick `w_r`/`w_l` bit-identity against the host
reference from tick 0, TC-1/2/4 equal to `golden/robot.toml` on every
metric and on the FNV-1a trace digest, and TC-3's §4.3 failure signature
reproduced exactly (never converges, clamped at all 1500 samples,
`min_distance` ≥ 2 cm). The image is byte-for-byte the one C3, C5 and C6
run: `aluda-pil` resolves images through the same
`aluda_rung::image_dir_for` the other rungs use, so there is no second
build and nothing to drift.

**The fuel is not, and that matters because RL-019's budget is per
call.** Measured on TC-1, `default` image, 3,003 calls either way
(1 goal + 1500 poses + the `mw_alloc` each delivery needs):

| | wasmi (C3) | `wasm-micro` (C4) | ratio |
| --- | --- | --- | --- |
| `max_call` | 4,004 | 2,316 | 0.58 |
| `total` | 5,350,563 | 3,368,051 | 0.63 |

`wasm-micro` charges about 0.58 of wasmi's fuel for the same work,
because the two count different things: wasmi meters its own translated
bytecode, `wasm-micro` meters the module's instructions as written. So
**a fuel figure is only meaningful beside the name of the interpreter
that produced it**, and C4 reports its own rather than reusing C3's. Both
are two orders of magnitude inside the 1,000,000 per-call budget, so
RL-019 is not what will stop a Cortex-M node — which is the useful form
of that answer.

**The payload fits an RP2040, and one row has no margin at all.** Judged
against `models/targets/rp2040.toml`, which is
`firmware-rp/src/chip.rs`'s `RP2040_RUNTIME` profile as data:

| row | measured | the chip's limit | |
| --- | --- | --- | --- |
| `interpreter` | `micro` | `micro` | pass |
| `image_bytes` | 10,667 | 32,768 | pass |
| `payload_heap_bytes` | 103,403 | 163,840 | pass |
| `linear_memory_bytes` | 65,536 | 65,536 | pass, **exactly** |
| `fuel_per_call` | 2,316 | 1,000,000 | pass |
| `worst_call_us` | unknown | 10,000 | **unknown** |

The heap figure is `wasm_host::Limits::heap_needed` for this image under
that cap — the runtime's own bound, not arithmetic this repository
invented — and it is the measurement only a `micro` build can take for a
`micro` target. The linear-memory row is the one to watch: the payload's
declared memory is one 64 KiB page and `RP2040_RUNTIME` allows exactly
one, so there is no slack. A payload that grew a second page would not
load on that chip, and C4 is where that would now be found. The ESP32-C3
has room (two pages, a 64 KiB image cap, a 246,544-byte heap).

**The gate has teeth, checked rather than assumed.** A rung that only
ever passes is indistinguishable from one that cannot fail, so the C4
check was mutation-tested: one byte of the `default` image's parameter
block nudged by a single ULP (`kv` 0.8 → 0.8000000000000002, the
smallest change expressible). The run fails, and it fails *where*:
`Divergence { k: 393, t_ms: 3930, wheel: "w_l", payload_bits:
4621810535709668546, host_bits: 4621810535709668545 }` — the first
differing sample, with bit patterns one apart. 392 samples of agreement
preceded it, which is exactly why the check is per tick rather than on
the final metrics: a divergence that small takes four seconds of
simulated time to become visible in a trajectory, and the trace digest
would say only that something was wrong somewhere.

**And the row C4 cannot answer.** `worst_call_us` needs
`ns_per_fuel_unit` — how long one interpreted instruction takes on that
processor — and **no physical model declares one**, because nobody has
run this payload on those boards. A fuel unit's cost depends on the chip,
its flash wait states and the interpreter build, so a clock rate is not a
substitute and deriving one would be inventing the answer. The row comes
back as `RowStatus::Unknown` carrying what would resolve it: *one run of
this payload on the board, timing the calls the interpreter has already
counted*. An unknown row does not fail a verdict and does not make it a
pass either; `TargetVerdict::unknowns` counts them so that "nothing
contradicted this" can never be read as "this was checked".

### 12.4 The interpreter row, and why it is judged

A physical model's `interpreter` is not a label. It is the field that
stops a rung claiming more than it measured, and the RP2350 is the case
that shows why: same vendor, same pin map as the RP2040, but it *has* CAS
atomics, so its firmware links wasmi (`firmware-rp/src/chip.rs`
`RP2350`). A C4 measurement is therefore not about it — and
`a_c4_run_is_not_a_verdict_on_a_wasmi_target` asserts that the
`interpreter` row **fails** rather than the memory rows quietly passing.
The reverse holds too: C3 cannot speak for an RP2040, which is why
`aluda-sil` now carries `sil_runs_on_the_wasmi_interpreter`.

That is also why `models/targets` ships four files and not two: both
interpreter families have to be modelled or the row has nothing to
discriminate, and `every_shipped_physical_model_parses_and_cites_its_source`
asserts that both are present, that every file cites a middleware source,
and that none of them has quietly acquired an invented
`ns_per_fuel_unit`.

### 12.5 How C4 avoids testing wasmi by accident

This is the one piece of real engineering in M10, and it is worth
recording because the failure mode is silent.

`wasm-host` picks its interpreter with `#[cfg]`: `wasmi` when that
feature is on, `micro` only `when not(feature = "wasmi")`, and **wasmi
wins when both are enabled** — deliberately, so that enabling `micro`
somewhere in a build never changes a build that already had wasmi. Cargo
unifies features across the packages it builds. So an `aluda-pil` sitting
in this workspace beside `aluda-sil` would, under
`cargo test --workspace`, receive a `wasm-host` built with *wasmi* and
run the C3 rung a second time while reporting it as C4. Nothing would
fail. The rung would simply be worthless, and it would look green.

Three ways out were considered:

1. **A test that skips when `wasm_host::BACKEND != "micro"`.** Rejected:
   the rung would be silently absent from the gate everybody runs, and
   `--workspace` is the gate everybody runs.
2. **Link `wasm-micro` directly and write the ABI host side in
   `aluda-pil`.** Rejected for the reason §5.1 gives for using `mwctl`
   as a subprocess: a harness that reimplements the runtime's own glue
   proves aluda agrees with itself. The thing under test is the
   interpreter, and it should be reached through the runtime a firmware
   reaches it through.
3. **Make `crates/aluda-pil` its own cargo workspace** (and `exclude` it
   from this one). Chosen. A separate resolve means `wasm-host` is built
   with `default-features = false, features = ["micro", "micro-float"]`
   and nothing can add wasmi to it, so the backend is a property of the
   build rather than a discipline. `pil_runs_on_the_micro_interpreter`
   asserts `wasm_host::BACKEND == "micro"` unconditionally — no skip, no
   cfg — so a configuration that lost the property fails instead of
   passing quietly.

Two consequences follow, and both are deliberate:

* **`aluda-rung` must never acquire a `wasm-host` dependency**, directly
  or transitively, or the separate workspace buys nothing. The one crate
  in its graph that touches `wasm-host` (`aluda-codegen-wasm`) does so
  only in its *dev*-dependencies, which a dependency's build does not
  resolve. That is a property of a sibling's manifest, so the assertion
  above is what keeps it true rather than a comment.
* **Rung C4 is a separate binary, `aluda-pil`, not an `aluda`
  subcommand.** A binary that could run both rungs would run C3 twice.
  The rung is a property of the binary, so the binary is the rung.
  `aluda-pil` cannot build images for the same reason — building one
  means driving `cargo` through `aluda-codegen-wasm` — so it reads the
  images `aluda build` produced, which is also what keeps every rung on
  one set of bytes.

What is *not* paid for the separate workspace is a forked harness. The
lock-step engine, the per-tick bit comparison, the fuel rule, the image
resolution and the physical-model layer live once in `aluda-rung`, which
depends on no interpreter at all, and the `wasm-host` session —
`PlantDevice` and the load/deliver sequence — is **one source file**
(`crates/aluda-sil/src/session.rs`) compiled by both rung crates, exactly
as `aluda-robot-core` is one controller compiled by both the simulator
and the payload. `aluda-sil` keeps its whole public API; `aluda-hil` and
`aluda-cli` were not touched by the split. The cost is one extra cargo
invocation in `make test`, `make lint`, `make fmt-check` and CI, which is
cheap and visible.

### 12.6 Deployments to a fleet, and evidence back from it

A PIL rung does not need a mesh, but M10's other half does, and the owner's
direction is explicit: the same deploy path must be able to target a
**fleet** — a selection of enrolled nodes — and results and evidence must
come back **from** the members. That is buildable today; only the
*listing* is blocked (§12.1).

`aluda deploy --node <a> --node <b> --confirm-nodes 2` (or
`--node a,b,c`) is one deploy of one signed image to a selection.
`aluda_hil::fleet` is the whole of it, and four properties define it:

**One deploy path, many nodes.** Nothing is forked per member.
`RemoteFleet` calls the existing `deploy_remote` once per node with only
`node_id` and the evidence tag changed, so the `mwctl` argv a member runs
differs from its neighbour's in **exactly one token** — the value after
`--node`. `one_deploy_path_serves_a_fleet_differing_only_in_the_node_token`
pins that, in the same spirit as `c5_argv_is_unchanged`: a fleet deploy
that drifted into a different verb sequence per node would not be the C6
deploy any more.

**The selection is an explicit, validated, ordered node-id list.** Each
id must be 16 lowercase hex digits — the same check the single-node
preflight runs, and for the same reason: on a shared mesh the id is a
routing key, so it is never defaulted. The operator's order is kept, a
repeat is dropped (a second signed commit of the same image is a replay
the node refuses, §6.1), and an empty selection is an error rather than
"all of them" — there is no enumeration to mean "all" with.

**Confirmation names the member count, not a bare `--yes`.**
`--confirm-nodes N` must equal the selection's size or nothing is
touched, so editing the node list invalidates a stale confirmation
instead of quietly deploying to a different fleet.
`a_fleet_deploy_requires_a_confirmation_naming_the_member_count` asserts
that no node is reached before the count matches.

**A failure is a member's, not the fleet's.** Every member is attempted,
including the ones after a failure: an operator needs to know which nodes
took the image, not which node failed first. Each member's own diagnosis
is kept, and the fleet verdict is the conjunction — eleven of twelve is
not a pass, and the per-member rows are what make the one nameable.

**The evidence comes back per member.** Each member's record is tagged
with its node id (`evidence-c6-<tc>-<node>.json`), because the path is
process-global and twelve members would otherwise leave one record and a
report pointing twelve rows at it. Beside them is a roll-up,
`fleet-c6-<tc>.json`, carrying for each member the node id **asked for**
and the node id **the node reported** (both, so a mismatch is visible
rather than collapsed), the ABI it reported, the digest *it* confirmed,
and its verdict. An absent digest stays `null` with the reason beside it
— a node serves `sys/payload/binding` only when its
`MW_GATEWAY_SYS_ALLOW` lists the key — and is never filled in from the
local file.

### 12.7 What M10 is not, and what is honestly missing

* **C4 is not an MCU.** It runs the interpreter a Cortex-M node would
  run, on a host, in process, under that chip's memory budgets. It says
  the arithmetic travels and the image fits. It says nothing about
  interrupt latency, flash wait states, a real plant or a wall clock.
  Carrying C5's wall-clock verdict onto such a target is still the
  backlog item it was.
* **C4 is not a claim about `wasm-micro`'s correctness in general.** The
  rung exercises the instructions this payload emits. `wasm-micro` has no
  validator by design, and a module wasmi would refuse at load traps or
  computes garbage inside its own sandbox when the bad code runs — so
  "C4 passes" is a statement about this image, which is the only
  statement a rung ever makes.
* **No timing verdict at C4, on any target.** §12.3's `worst_call_us`
  row. What would resolve it is one run of this payload on each board,
  timing the calls; the physical model has the field waiting
  (`ns_per_fuel_unit`, with `provenance = "measured"` and `measured_on`),
  and `a_measured_characterisation_predicts_the_worst_call` already
  tests the arithmetic that would use it.
* **The fleet rig has one node.** `MeshRig` mints one node certificate
  and one ACL subject, so the docker-gated
  `fleet_c6_deploys_to_a_selection_and_evidence_comes_back` proves the
  fleet *path* end to end through a real `zenohd` and a real
  `mw-posix-node` — the production `FleetMember`, the per-member evidence
  tag, the roll-up, the node-confirmed digest — with one member. The
  multi-member behaviours (order, every member attempted after a failure,
  the confirmed count, the conjunction verdict) are pinned offline
  against the `FleetMember` seam. **A second enrolled node is the thing
  nobody can fake**, and a two-node rig — a second certificate, a second
  ACL subject, a second PTY and claim — is the next increment's work.
* **No fleet listing, and no fleet view in the app.** §12.1, with the
  two unblocking items. The app's Deploy pane still names one node; it is
  not pretending to know of others.
* **Nothing in M10 touches the mesh's trust model.** No new key, no new
  signature, no new principal. A fleet deploy is N single-node deploys of
  one image, each verified by the node against the key it pinned, and the
  attributable identity stays what §7 and §11 say it is.
