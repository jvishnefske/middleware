# `mw-wsgw` — the browser's way onto the mesh

A page cannot be a mesh peer. It has no sockets to give a zenoh client, it
cannot present a client certificate from a non-extractable `CryptoKey`, and
putting a reverse proxy in front of the router would replace a default-deny
ACL with "whatever the proxy decides". So `mw-wsgw` terminates the browser's
connection and speaks the mesh on its own behalf, as a zenoh **client**
holding a normal `tool-<name>` identity.

The alternatives that were considered and rejected, with the reason for each,
are in aluda's `docs/fleet-rung.md` §10.1–10.3. This document is what the
service *is*, how it is configured, and what a deployment has to add.

## 1. The property the whole design is for

**It never signs anything.**

The commit signature and the binding signature are made in the page, by a key
the page itself cannot read, and they pass through this endpoint opaque — it
parses a frame only far enough to read a key and a correlation id. A
compromised endpoint can deny service, read telemetry and lie to the operator.
It **cannot** change what a node runs, because the node verifies every deploy
against the key *it* pinned.

Two consequences:

* The attributable identity in an evidence record stays the payload signing
  key's fingerprint. The OIDC subject and this endpoint's name are
  *transport-asserted*, with `authenticated_by_node: false` — the node never
  learns either. Writing the OIDC subject down as though the node had
  authenticated it would be a lie in an evidence record.
* `sys/trust/**` is refused **by classification**, not by being left off an
  allowlist (`mw_wsgw::policy::classify`). Claiming a node needs physical
  presence, and no configuration mistake should be able to open it.

## 2. The protocol is the product's own

After the upgrade the socket carries COBS-delimited
`middleware::serial::frame` runs as **binary** messages — byte for byte what a
UART carries. The endpoint cuts frames with a `Splitter`, decodes each
`Frame::Request { id, key, payload }`, checks the key, forwards it as a zenoh
query with `Target::Node(node)`, and writes the answer back as
`Frame::Response` under the same id. Node publications arrive as
`Frame::Publish`.

That choice is what makes the page reuse `web/src/device/client.ts` and
`web/src/device/upload.ts` **unchanged**, behind the `PortLike` adapter in
`web/src/mesh/wsgw.ts`. There is therefore exactly one implementation of the
upload sequence, in one place, tested on both sides — and no second protocol
to get wrong inside an authorisation boundary.

(`web/src/mesh/` also holds the *WebRTC browser* mesh, which is an unrelated
thing with an unfortunately similar name. Each file says which it is about.)

A small versioned envelope opens the session, so the page learns which node it
reached and what it may ask for:

```
client → {"v":1,"hello":{"node":"<16 hex>"}}
server → {"v":1,"ready":{"node":"<16 hex>","abi":10,"keys":[...],"telemetry":[...]}}
          ... binary serial frames both ways from here ...
server → {"v":1,"error":{"code":"...","message":"..."}}   then close
```

### 2.1 Why a one-time ticket, and not the token in the URL

A browser cannot set a header on a WebSocket handshake. `new WebSocket(url)`
takes a URL and an optional subprotocol list and nothing else. So:

```
POST /api/session    Authorization: Bearer <token>    {"node":"<16 hex>"}
  → 200 {"ticket":"<64 hex>","expires_in":30,"node":"<16 hex>"}
GET  /ws?ticket=<64 hex>                               (the upgrade)
```

`fetch` *can* set a header, so the bearer is checked on an ordinary HTTPS
request and never appears in a URL. What does appear in one is 32 bytes from
the OS CSPRNG that is single-use, lives 30 seconds, is bound to the node named
when it was minted, and cannot outlive the token that bought it. A query
parameter carrying the bearer itself, or the token in
`Sec-WebSocket-Protocol`, would both put a long-lived credential somewhere
intermediaries log; this is the only one of the three where a leaked log line
is worth nothing. `mw_wsgw::ticket` has the full reasoning.

The ticket store is in memory, so **two replicas behind one ingress need
sticky routing between the `POST` and the upgrade**, or a shared store. One
replica is what this deploys; a shared store would be a new failure mode for
no gain yet.

## 3. Configuration

Every address comes from the environment; nothing here names a deployment.

| variable | meaning |
| --- | --- |
| `MW_WSGW_LISTEN` | `host:port` to serve on. Loopback by default: something in front terminates TLS. |
| `MW_AUTH_ISSUER` | the OIDC issuer. Introspection goes to `<issuer>/protocol/openid-connect/token/introspect`, and a token whose `iss` is not exactly this is refused. |
| `MW_AUTH_CA` | optional: a PEM file of the CA certificates that sign the issuer's TLS certificate. When set, **only** these are trusted for introspection (a private CA, like the demo's and the test rig's); unset, the platform's roots are. A file with no certificate stops `mw-wsgw` at start. |
| `MW_WSGW_INTROSPECT_CLIENT` | `<id>:<secret>` for the resource server that may introspect. **From an `EnvironmentFile` only.** |
| `MW_WSGW_AUDIENCE` | the audience a token must carry. |
| `MW_WSGW_CLIENTS` | the client ids whose tokens are accepted (`azp` or `client_id`). Empty accepts none. |
| `MW_WSGW_ALLOW` | the verified email addresses that may operate a node. Empty allows nobody. |
| `MW_WSGW_ALLOW_KEYS` | the request keys a page may reach. **Unset** takes the default set (the six deploy keys and four read-only ones); set-but-empty allows none, because `KeyAllow` itself never substitutes a default for an empty list. |
| `MW_WSGW_ALLOW_TELEMETRY` | the telemetry **prefixes** a page may subscribe to and publish on. Empty means none — see §5. |
| `MW_ZENOH_ROUTER` | a `tls/` locator for the mesh router. |
| `MW_ZENOH_TLS_DIR` | a directory holding `ca`, `cert`, `key`. |

`cert` is the leaf **followed by its issuing CA**, and `ca` is the root. A bare
leaf is refused by a router that holds only the root and cannot build the path.

The token check, in order, each with its own refusal and its own metric label:

1. a bearer header at all → `401 no-token`
2. introspection answered → else **`502 idp-unreachable`** (a different thing
   from a refusal, and logged as one)
3. `active` → `401 inactive`
4. `iss` matches → `401 wrong-issuer`
5. `azp`/`client_id` listed → `403 wrong-client`
6. audience present → `403 wrong-audience`
7. `email_verified` → `403 email-unverified`
8. email allowed → `403 not-an-operator`

**No token, no part of one, and no client secret is ever logged**, at any
level. What is logged is the decision, the subject, the node, the key and a
per-connection id, one JSON object per line.

### PKCS#11: not possible here, and not needed

`middleware::zenoh::ClientTls` is three PEM file paths, and zenoh 1.10 reads
them from the endpoint's own configuration; rustls has no PKCS#11 provider. So
this endpoint's **mesh identity** is a file-backed key and cannot be a token
key. A token key remains right for *payload signing* — but this endpoint never
signs, so it holds no signing key at all. The same limitation is recorded in
aluda's `docs/fleet-rung.md` §6 for `mwctl`.

## 4. Bounds

Every limit has a name and a number, because an endpoint on the public side of
an ingress with unnamed limits has none.

| control | value |
| --- | --- |
| max WebSocket message | 64 KiB; larger closes the connection |
| max frame run | `MAX_WIRE_FRAME` (≈1 KiB); longer is counted and skipped, and the stream survives |
| requests in flight, per connection | 8 |
| request rate, per connection | 64/s, burst 128; over it the connection closes |
| outbound queue, per connection | 64 frames; when full the mesh subscription stops being read — telemetry is dropped and counted, never buffered without bound |
| idle | 60 s with no inbound message |
| session | 15 min, or the token's `exp`, whichever is sooner (a longer deadline is clamped, never trusted) |
| tickets outstanding | 1024 overall, **8 per subject** — so one caller's flood costs its own quota and nobody else's |
| handshake | 5 s from upgrade to `hello` |

`middleware::loader::CHUNK_MAX` is 512 bytes, so a loader chunk is always one
WebSocket message with room to spare.

`GET /healthz` reports liveness and whether the mesh session is open.
`GET /metrics` is Prometheus text; the counters are in `mw_wsgw::metrics`.

## 5. Telemetry needs two changes, not one

The endpoint's allowlist says what a *page* may subscribe to. The router's ACL
says what *this endpoint's certificate* may subscribe to. Both must agree, and
the router is the outer one.

A zenoh ACL rule covers a message only if the rule's key expression
**includes** the message's key, so a rule granting `app/proc/*/state` does not
grant `app/**`. The committed test router
(`deploy/zenoh/mtls/zenohd.json5`) grants a `tool` subject
`app/proc/*/state`, `app/telemetry/**` and `app/log/**`, and nothing else.

An entry is a **key prefix**, matched segment-wise: `app/robot` admits
`app/robot` and everything below it, and does **not** admit `app/robotics/x`
— which is what anyone writing that entry meant, and what the subscription
the endpoint declares (`KeyFilter::Prefix`) will actually mean. `app/robot/**`
and `app/robot/` are accepted as spellings of the same prefix, because
`app/robot/**` is how a router rule spells it and nobody should have to
remember which form this side wants. A middle wildcard like
`app/proc/*/state` is **not** expressible: it is not a key prefix, and a
subscription on `app/proc` would be wider than such a rule grants and would
therefore deliver nothing. A deployment that needs it widens the router rule
to a prefix instead.

There is a decision for every frame kind a page can send — request,
subscribe and publish — so none of them reaches the mesh gated only by the
router. A page may publish exactly where it may read.

That is why `MW_WSGW_ALLOW_TELEMETRY` is **empty by default**: a deployment
states what it means, and the router is changed to match. Defaulting it to all
of `app/` would have been an allowlist wider than the ACL, which is the one
thing it must not be.

## 6. Deploying it

The image is one line in `nix/binaries.nix`, which yields
`packages.<system>.image-mw-wsgw` (`localhost/mw/mw-wsgw:<rev>`) the way every
other binary here does. The service is `nixosModules.wsgw` (`nix/wsgw.nix`),
whose options are the table in §3 and whose assertions refuse a configuration
that accepts nobody, a `tcp/` router locator, or a missing introspection
secret.

### What a deployment repository has to add

Named precisely, because none of it is this repository's to change and
guessing at it would be worse than listing it:

1. **An identity.** A `tool-<name>` leaf for this endpoint, enrolled like any
   operator — `POST /api/enroll` with `profile: "tool"` already issues that
   shape. Delivered as `ca`, `cert`, `key` at `MW_ZENOH_TLS_DIR`, with `cert`
   as leaf-then-issuing-CA.
2. **The router.** The endpoint's CN admitted as an operator. Where a
   deployment gates CNs at a TLS front end rather than in the zenoh ACL, this
   is one line in that front end's operator list and **no change to the router
   config at all**; where the ACL lists `cert_common_names` (as the committed
   test config does), it is a subject entry. Either way: one change, in one
   file, and it rolls the router — so every open mesh link reconnects.
3. **The router's telemetry rules**, if a page is to see telemetry (§5): the
   key expressions added to the rules the `tool` subject holds.
4. **An audience mapper** in the realm, naming `MW_WSGW_AUDIENCE`, or check 6
   above fails for every token. An audience mapper is per-client, and one
   mapper yields one audience.
5. **A browser sign-in.** The smaller delta is the page's origin added to
   `webOrigins` on the existing public client, which is enough for the device
   grant to be driven from a page. The larger one is a new public client with
   Standard Flow, `redirectUris`, `webOrigins` and PKCE `S256` required. Note
   that where clients are created by an idempotent "create if absent" script,
   editing the existing client's definition changes nothing live — converging
   it needs its own update step.
6. **An ingress** terminating TLS for the endpoint's host, with the
   WebSocket's own rate and in-flight limits if the ingress offers them, since
   §4's limits are per-connection and an ingress limit is per-source.
7. **CORS** on the enrolment endpoint, for M8's in-page enrolment: a preflight
   needs an `OPTIONS` answer and `Access-Control-Allow-*`, and an
   enrolment server that defines only `GET` and `POST` answers a preflight
   with a status the browser treats as a failure.
8. **The image preloaded** wherever a cluster pulls images by policy `Never`.

Items 4–7 are not in this repository and are not guessed at here.

## 7. Measured

Loopback, mutual TLS through a real `eclipse/zenoh:1.10.1` with the shipped
`deploy/zenoh/mtls/zenohd.json5`, a real `mw-posix-node`, **release builds of
both ends**, 10 ms between requests (an idle link between them, which is the
honest cadence for a control loop rather than a hot loop):

| path | n | min | mean | p50 | p95 | p99 | max |
| --- | --- | --- | --- | --- | --- | --- | --- |
| page → endpoint → router → node → back, separate processes | 400 | 0.600 | **1.014** | 0.905 | 1.847 | 2.304 | 3.261 |
| the same query with **no WebSocket hop** | 400 | 0.506 | **1.024** | 0.867 | 1.809 | 2.373 | 2.952 |
| the WebSocket hop alone (answered in the endpoint) | 400 | 0.133 | **0.366** | 0.379 | 0.439 | 0.541 | 0.587 |
| node publication → endpoint → page, **one way** | 300 | 0.283 | **1.065** | 1.010 | 1.687 | 1.862 | 1.963 |
| a 516-byte `sys/loader/chunk` frame, hot loop | 1000 | 0.151 | **0.434** | 0.341 | 0.800 | 1.133 | 1.864 |

All in milliseconds.

**The endpoint is not the cost.** With and without the WebSocket hop are the
same within noise, and the hop measured on its own is 0.37 ms at this cadence
(0.05 ms in a hot loop). A 10 ms `Ts` has roughly four times the p99 round trip
as headroom.

Two things that figure does **not** license:

* **Debug builds are a four-times trap.** The same measurement against debug
  binaries reads 3.2 ms direct and 4.1 ms through the endpoint. It is codegen,
  not the transport — forcing zenoh's tx batch time limit to zero changed
  nothing (3.235 ms against 3.186 ms). Any latency claim from this endpoint
  must name the profile it was built with.
* **No rung is claimed yet.** The one-way figure above was measured with a
  synthetic publisher holding a node certificate, not with a payload actually
  running on the node, and a full `begin`→`chunk`→`commit`→`start` sequence
  through the endpoint was not timed. A rung means a closed loop against the
  goldens within a stated tolerance, and that measurement has not been made.
  What is claimed is what was measured: **a signed deploy and read-only
  telemetry**, with the numbers above. Reporting a trajectory pass while the
  latency budget is unmeasured would be the failure §10.4 of aluda's
  `docs/fleet-rung.md` warns about.

At 0.434 ms per chunk a full 258048-byte payload is 504 chunks, about 0.22 s of
transfer.

## 8. Two gates, both silent — so the endpoint says so on startup

A key reaches a node only if **both** are true, and neither failure logs
anything anywhere:

1. the router's ACL admits it for this endpoint's certificate;
2. the node *serves* it — `mw_posix_node::sysnode::keys_served` is the
   gateway's allowlist (`MW_GATEWAY_SYS_ALLOW`, at most 8 keys) plus the six
   deploy keys plus the two provisioning keys.

Measured consequence worth knowing before it is debugged the hard way: of the
keys a page wants, a posix-node with the default allowlist serves `sys/info`,
`sys/manifest`, `sys/node/status` and the six deploy keys — but **not
`sys/payload/binding`**, which the ACL permits and the node declares no
responder for. Reading a binding back therefore needs
`sys/payload/binding` added to that node's `MW_GATEWAY_SYS_ALLOW`. Nothing in
this repository can do that for a node it does not run.

A denial at either gate looks identical from here: a query that times out. So
the endpoint probes its configured node once at startup and logs, per key,
whether it answered — which turns "wrong port or baud rate" into a sentence
naming the key and the two things that could be refusing it.

Likewise for telemetry: `declare_subscriber("app/**")` **succeeds and then
receives nothing** when the ACL grants only narrower expressions. Measured:
220 samples in 30 s on `app/telemetry/**`, 0 on `app/**`, same publisher, same
window. The endpoint therefore declares the exact expressions it was
configured with and logs them, rather than one wide one that would look fine
and deliver nothing.

## 9. What this endpoint deliberately does not do

* **It does not retry.** A dropped or timed-out query is reported to the page
  as `Unavailable`, and the page's own `DeviceClient` — which holds one
  correlation id across its attempts — retries if the request is safe to
  retry. An endpoint-side retry would resend a signed `sys/loader/commit`
  that the node then refuses as a replay, and report that refusal as a
  failure of a deploy that had in fact succeeded. That is exactly the defect
  fixed in "A resend reuses its request's correlation id"; adding it back one
  layer up would be a poor way to honour it.
* **It does not carry `sys/os/*` or `sys/cert/*`.** Beyond being refused by
  `policy::classify`, they *cannot* cross this protocol: `MAX_RAW_FRAME` is
  1024 bytes and a root chunk is 64 KiB. The policy refusal and the framing
  agree, which is the comfortable case.
* **It does not reconnect.** See `web/src/mesh/wsgw.ts` — same reasoning as
  the retry.

## 10. What the integration test proves, and what it does not

`wsgw/tests/endpoint.rs` runs the endpoint in process against a real
`eclipse/zenoh:1.10.1` with the shipped mutual-TLS ACL, a real
`mw-posix-node` behind it, the three-layer test PKI minted by
`wsgw/tests/support/pki.rs`, and `scripts/demo/idp.py` as the identity
provider. It skips loudly when docker is unreachable rather than failing.

Proved there, end to end:

* a page buys a ticket, upgrades, completes the handshake, and `ready`
  names the node, the node's **own** ABI (asked for, not invented) and
  the allowlist verbatim;
* `sys/info` through the socket reports the same facts `mwctl` reports
  through the router, including the node id — so the endpoint reached the
  node it was configured for and no other;
* **`sys/trust/claim` is refused, and the node is still unclaimed with
  nothing pinned afterwards** — asserted out of band through `mwctl`, so
  it does not depend on the thing under test. This is the property the
  whole design exists for;
* a key the allowlist does not carry is refused **in band** as `Denied`,
  and the next request on the same connection still works;
* a ticket is single use (a replay does not upgrade) and bound to its
  node (a `hello` naming another node is refused);
* every way of failing the token check has its own status and label: no
  header → 401 `no-token`, an unknown token → 401 `inactive`, a real
  sign-in by an account whose address the provider never verified → 403
  `email-unverified`, a node this endpoint does not serve → 404;
* a real `begin`/`chunk`/`commit` carried through the endpoint installs a
  payload on the node, with the signature made in the test and passed
  through opaque.

Not proved there, and worth stating rather than implying:

* **An unsigned upload refused by a *claimed* node.** The rig's node has
  no local serial, and claiming is never a mesh operation
  (`docs/fleet-rung.md` §4), so the rig's node cannot be claimed and
  starts unclaimed — where `TrustState::accept_commit` takes any commit
  on trust and *ignores* the signature ("an unclaimed device is as open
  as one without this feature"). A signed commit therefore does **not**
  pin a key; only `sys/trust/claim` does. Closing this needs a `socat`
  PTY on the rig's node and a claim over it, the way aluda's C6 rig does
  it. Until then the node's half is covered by
  `middleware::loader::trust`'s own tests and the endpoint's half — that
  it forwards the node's refusal unchanged rather than producing one — by
  `session::tests::the_node_s_own_refusal_reaches_the_page_as_itself`.
* **Telemetry arriving from a running payload.** The payload is installed
  but not started: an image the node's wasm host will instantiate is a
  `wasm-host` fixture, and a test built on one would be testing that
  rather than this endpoint. The telemetry path is covered at the unit
  level (`session::tests::telemetry_is_framed_towards_the_page_only_where_the_allowlist_named_it`)
  and the one-way latency through it was measured (§7), with a synthetic
  publisher holding the node's credential — which §7 says.
