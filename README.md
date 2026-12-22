# middleware

A Rust library for writing an application once and deploying it on a
microcontroller, in a POSIX process and in an Istio mesh. The application
is written against a small set of traits: publish/subscribe,
request/response, discovery, a key-value store and a clock. Each deployment
chooses the backends behind those traits with cargo features. None is on by
default, and the embedded and host feature sets share no dependencies.

The first half of this file is that workflow, on a working example. The
second half is reference: [cargo features](#cargo-features),
[what each backend does](#what-each-backend-does),
[building and testing](#building-and-testing), [security](#security),
persistence, the service binaries, the tools and the firmware.

## One application, three deployments

`examples/thermostat` is a thermostat in one crate. It publishes a
temperature reading on a period. It takes a new set point as a request,
checks it, and keeps it in a store.

| part | file | builds for |
|---|---|---|
| messages | `src/messages.rs` | every target |
| application | `src/app.rs` | every target: `no_std`, no heap |
| microcontroller wiring | `src/board.rs`, feature `board` | `no_std`, no heap |
| POSIX wiring | `src/posix.rs`, feature `posix` | `std`, tokio |
| Istio wiring | `src/mesh.rs`, feature `mesh` | `std`, tokio |

CI builds and runs all of it. To see the wirings work, run them in one
process on loopback, each asked for a set point above what its sensor
reads:

```sh
cargo run -p mw-example-thermostat --example three_wirings --all-features
```

```
serial board set point 295150 mK acked at revision 1; reading 294000 mK, heating true
zenoh board  set point 295150 mK acked at revision 1; reading 294000 mK, heating true
posix        discovered as thermostat.v1.Thermostat/SetPoint posix-1
posix        set point 295150 mK acked at revision 1; reading 294000 mK, heating true
mesh         set point 295150 mK acked at revision 1; another identity refused: true
```

The code blocks below are excerpts of that crate.
`examples/thermostat/tests/readme.rs` fails when one of them no longer
matches its file. The one block that is not compiled is marked as a sketch.

### 1. Define the messages

A message is a Rust struct with `prost` field tags:

<!-- excerpt: examples/thermostat/src/messages.rs -->
```rust
/// The request on [`SET_POINT`](crate::app::SET_POINT): a new target.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "prost", derive(prost::Message))]
#[cfg_attr(not(feature = "prost"), derive(Debug, Default))]
#[cfg_attr(feature = "postcard", derive(serde::Serialize, serde::Deserialize))]
pub struct SetPoint {
    /// The target temperature, in millikelvin.
    #[cfg_attr(feature = "prost", prost(uint32, tag = "1"))]
    pub millikelvin: u32,
}
```

The repository has no `.proto` files and no code generation step. The tags
are the schema. A peer written in another language compiles the equivalent
proto3 file, which you keep in step by hand. For the example it is this
(from the docs of `src/messages.rs`; `tests/app.rs` pins the encoded
bytes):

```proto
syntax = "proto3";
package thermostat.v1;

message Reading  { uint32 millikelvin = 1; bool heating = 2; }
message SetPoint { uint32 millikelvin = 1; }
message Ack      { uint32 millikelvin = 1; uint64 revision = 2; }

service Thermostat { rpc SetPoint(SetPoint) returns (Ack); }
```

The request key is `thermostat.v1.Thermostat/SetPoint`. The gRPC backend
calls it as the path `/thermostat.v1.Thermostat/SetPoint`, the path
generated gRPC code uses for that method, with the encoded message as the
gRPC message.

The same struct is a serde type with the `postcard` feature. Boards need
that: see [Protobuf on a microcontroller](#protobuf-on-a-microcontroller).

A codec is anything that implements `Codec<T>`: `codec::prost::Prost`,
`codec::postcard::Postcard`, `codec::Raw` for byte arrays, or your own. The
middleware carries bytes and does not say which codec wrote them, so both
ends of a key use the same one.

### 2. Write the application against the traits

| trait | module | what it is |
|---|---|---|
| `Publisher` | `transport` | sends a payload on a key |
| `Subscriber`, `Subscribe` | `transport` | receives payloads; `Subscriber::DELIVERY` declares what happens when the application falls behind |
| `Requester` | `transport` | one request, one reply, with a timeout and a target in `RequestOptions` |
| `Gather` | `transport` | one request, every reply |
| `Handler` | `transport` | a synchronous function from a request to a response |
| `Responder` | `transport` | waits for one request and runs a `Handler` on it |
| `Announce`, `Browse` | `discovery` | makes a service known, finds services |
| `Codec<T>` | `codec` | turns a message into bytes and back |
| `KvStoreSync`, `KvStore` | `kv` | a key-value store with revisions and compare-and-swap, blocking or async |
| `Clock` | `clock` | milliseconds and waiting |

Every method takes buffers the caller owns, so none of the traits needs a
heap. Keys are validated paths such as `app/thermostat/reading`
(`key::Key`). `typed::Client` pairs a transport with a codec for typed
calls; the example's tests use it as the operator.

The thermostat's request handling is a `Handler`. It names no transport,
so every `Responder` can run it, and a unit test can call it without a
runtime:

<!-- excerpt: examples/thermostat/src/app.rs -->
```rust
impl<C, S> Handler for Thermostat<C, S>
where
    C: Codec<SetPoint> + Codec<Ack>,
    S: KvStoreSync,
{
    fn handle(&mut self, req: &Request<'_>, response: &mut [u8]) -> Result<usize, HandlerError> {
        if req.key != SET_POINT {
            return Err(HandlerError::NotFound);
        }
        let request: SetPoint = self
            .codec
            .decode(req.body)
            .map_err(|_| HandlerError::InvalidRequest)?;
        let ack = self.apply(&request, &req.meta)?;
        self.codec
            .encode(&ack, response)
            .map_err(|_| HandlerError::BufferTooSmall)
    }
}
```

`req.meta` is what the transport knows about the caller: a sender id, an
authenticated principal, the time left of the caller's deadline, a trace
context. Which of them are present depends on the deployment
([table](#what-differs-per-target)).

The node's loop is generic over the node, the clock, the codec and the
store:

<!-- excerpt: examples/thermostat/src/app.rs -->
```rust
pub async fn run<N, K, C, S, F>(
    node: &mut N,
    clock: &K,
    app: &mut Thermostat<C, S>,
    mut sensor: F,
    period_ms: u64,
    scratch: &mut [u8],
) -> Result<Infallible, RunError<<N as Publisher>::Error, <N as Responder>::Error>>
where
    N: Publisher + Responder,
    K: Clock,
    C: Codec<SetPoint> + Codec<Ack> + Codec<Reading>,
    S: KvStoreSync,
    F: FnMut() -> u32,
{
    loop {
        let report_at = clock.now_ms().saturating_add(period_ms);
        while let Some(served) = until(clock, report_at, node.serve_one(app, scratch)).await {
            served.map_err(RunError::Serve)?;
        }
        let reading = app.reading(sensor());
        publish_reading(node, &app.codec, &reading)
            .await
            .map_err(|e| match e {
                PublishError::Encode => RunError::Encode,
                PublishError::Transport(e) => RunError::Publish(e),
            })?;
    }
}
```

`until` is the example's own race of a future against the `Clock`. Every
transport future is cancel safe, so dropping `serve_one` at the deadline
loses no request.

### 3. Wire it for each target

#### Microcontroller

Enable `serial` or `zenoh-lite` and a codec. Nothing from `std` is
compiled. A serial link (a UART, a USB CDC port) is one value that is a
`Publisher`, a `Subscriber`, a `Requester` and a `Responder`, so the link
is the node. This is the body of `board::serial`:

<!-- excerpt: examples/thermostat/src/board.rs -->
```rust
    let mut link: SerialLink<IO> = SerialLink::new(io);
    let mut app = Thermostat::new(codec, Store::new());
    let mut scratch = [0u8; RECV_BUF_LEN];
    run(&mut link, &clock, &mut app, sensor, period_ms, &mut scratch).await
```

`board::zenoh` does the same with `zenoh_lite::ZenohLite`, the heap-free
Zenoh 1.x client, over one TCP stream to a router. `mtls-lite` adds mutual
TLS to that stream.

Your firmware's `main` brings the hardware up and awaits one of the two.
A sketch, not compiled here, after `firmware-nrf52/src/main.rs`, which
builds its link from the same UART halves:

<!-- sketch: not compiled -->
```rust
#[embassy_executor::main]
async fn main(_spawner: Spawner) {
    let p = embassy_nrf::init(Default::default());
    let uart = Uarte::new(p.UARTE0, p.P1_08, p.P0_06, Irqs, uarte::Config::default());
    let (tx, rx) = uart.split_with_idle(p.TIMER0, p.PPI_CH0, p.PPI_CH1);
    // `Rx` adapts the receive half to embedded-io-async; `EmbassyClock` is a
    // `Clock` over embassy-time (firmware-imxrt/src/app/zenoh.rs has one).
    let stopped =
        board::serial(Duplex::new(Rx(rx), tx), EmbassyClock, Postcard, read_sensor, 1_000).await;
    // Log `stopped`, then reset.
}
```

The base firmwares in this repository (`firmware-rp`, `firmware-stm32`,
`firmware-nrf52`, `firmware-imxrt`, `firmware/`) are not applications of
this kind. They serve the system protocol and run WASM payloads. Read them
for how each board's UART, USB or Ethernet is brought up under a
`SerialLink` or a `ZenohLite`.

What is checked: `scripts/check-features.sh` builds the example with
`--features board,postcard` for `thumbv6m-none-eabi`,
`thumbv7em-none-eabihf` and `thumbv8m.main-none-eabihf`, and fails if that
build pulls in `std`, a host feature, a cloud crate or `prost`.
`three_wirings` runs both board functions on the host, over an in-memory
pipe and over TCP against a `zenoh` 1.10 session. The wiring has not been
linked into a firmware image or run on hardware.

#### POSIX process

Enable `zenoh`, and `kv-file` for a store that survives a restart. A Zenoh
session publishes, and hands out its responder as a separate value, so the
wiring pairs the two into one node. This is the body of `posix::zenoh`:

<!-- excerpt: examples/thermostat/src/posix.rs -->
```rust
    let responder = session
        .responder(SET_POINT)
        .await
        .map_err(RunError::Serve)?;
    // The handle holds the announcement, so it lives as long as the loop.
    let mut discovery = session.discovery();
    announce(&mut discovery, instance)
        .await
        .map_err(RunError::Serve)?;
    let mut node = Pair {
        publisher: session,
        responder,
    };
    let mut app = Thermostat::new(codec, store);
    let mut scratch = [0u8; SCRATCH];
    run(
        &mut node,
        &TokioClock::new(),
        &mut app,
        sensor,
        period_ms,
        &mut scratch,
    )
    .await
```

`thermostat-posix` is the daemon around it. It keeps the set point in a
`kv::file::FileKv` and reads the temperature from a Linux thermal zone
file:

```sh
MW_ZENOH_ROUTER=tcp/192.0.2.10:7447 THERMOSTAT_STATE=/var/lib/thermostat/kv \
  cargo run -p mw-example-thermostat --bin thermostat-posix --features posix,prost
```

A POSIX process can use the other host backends the same way: gRPC without
a mesh (`grpc`: `GrpcTransport`, `GrpcServer`), mDNS on a LAN (`mdns`),
unicast DNS-SD (`dns-sd`). `examples/discover_and_call.rs` runs them
together on loopback. For tests there is `memory`, an in-process backend
that implements every trait ([Testing without a deployment](#testing-without-a-deployment)).

#### Istio mesh

In the mesh the `mw-service` runner (`service/`) owns the listener and the
serve loop. The application hands it the same `Handler` and does not call
`run`:

<!-- excerpt: examples/thermostat/src/mesh.rs -->
```rust
pub fn service<C>(codec: C, operator: &'static str) -> Result<Service, SpecError>
where
    C: Codec<SetPoint> + Codec<Ack> + Send + 'static,
{
    let app = Thermostat::new(codec, Store::new()).with_operator(operator);
    Service::builder("thermostat")
        .serve(SET_POINT.as_str(), app)
        .allow_callers([operator])
        .build()
}
```

The runner serves gRPC over cleartext HTTP/2 on port 50051. The pod's
Istio sidecar terminates mutual TLS in front of it and passes the caller's
SPIFFE ID in `x-forwarded-client-cert`; the handler sees it as
`req.meta.principal`. The application configures no TLS and holds no key.
`allow_callers` becomes an Istio AuthorizationPolicy, and the runner checks
it again per request. The runner also serves `grpc.health.v1.Health`,
which is the service's readiness and its announcement, and it continues
trace context to downstream calls.

A service that calls another declares it with `.calls(kind)`. The runner
then finds that kind's pods through cluster DNS (unicast DNS-SD) and their
health, and the handler reaches them with `Ctx::client`, a `Requester` and
`Gather` (`service/examples/demo_caller.rs`). Pub/sub in the mesh is
Zenoh: each service's session connects to a Zenoh router that checks
per-service credentials and an ACL (`deploy/zenoh/`).

The binary prints its own Kubernetes and Istio objects: a ServiceAccount,
two Services, a Deployment, an AuthorizationPolicy and two
DestinationRules.

```sh
cargo run -p mw-example-thermostat --bin thermostat-mesh --features mesh,prost -- \
  --print-manifests --namespace apps --image registry.example.com/thermostat:1
```

The `mw` tool, described further down, builds the image and applies them.
What was run for this example: the service on a loopback listener with no
sidecar, with the caller's identity supplied by the test in the header
Envoy would set. It was not applied to a cluster.

The mesh wiring does not publish readings. The runner lends a handler a
publisher only while it answers a request (`Ctx::publisher`), so a
periodic report needs a task of the application's own.

### What differs per target

The application code is the same. These are the properties it cannot
assume, per wiring of the example. The
[backend matrix](#what-each-backend-does) has the other backends.

| | microcontroller, serial | microcontroller, Zenoh | POSIX, Zenoh | Istio, `mw-service` |
|---|---|---|---|---|
| `middleware` features | `serial` | `zenoh-lite` (`mtls-lite` for TLS) | `zenoh` | `grpc`, `istio`, `dns-sd`, `zenoh` (through `mw-service`) |
| allocation | none | none | heap (`std`, tokio) | heap (`std`, tokio) |
| codec in the example | postcard | postcard | protobuf | protobuf |
| the node `run` takes | the `SerialLink` | the `ZenohLite` client | `Pair` of session and responder | not used: the runner takes the `Handler` |
| a subscriber that falls behind | newest dropped | newest dropped | publisher blocks (back-pressure) | as POSIX: the runner's session is the same Zenoh backend |
| request timeout when the caller sets none | none: the caller bounds the call | 5 s | 5 s | 5 s (`MeshClient`) |
| handler sees the caller's deadline | no | yes | yes | yes (`grpc-timeout`) |
| `Target::Node` | ignored: the link has one peer | yes | yes | yes through `MeshClient` when the directory names the node, as it does for `mw-service` pods; a bare `GrpcTransport` refuses it |
| `Gather` | no | yes | yes | yes (`MeshClient`) |
| sender id the handler sees | the peer the link was told (`with_peer`), else none | the caller's claim | the caller's claim | the caller's claim (`mw-client`) |
| authenticated principal | none | none | none | the SPIFFE ID from the sidecar |
| trace context reaches the handler | no | trace yes, request id no | yes | yes |
| who secures the link | nobody: it is a cable | mutual TLS to the router with `mtls-lite` | mutual TLS to the router (`SessionConfig::client_tls`) and the router's ACL | the sidecar: mutual TLS, AuthorizationPolicy |
| announce and browse | `PubSubDiscovery` beacons over the link | none | `ZenohDiscovery` | the Kubernetes Service and gRPC health; `MeshBrowse` |
| request keys | any | any | any | exactly two segments, `Service/Method` |

Portable code has to allow for two of these rows. Check a caller's
`principal` only where the transport authenticates one:
`Thermostat::with_operator` is used by the mesh wiring alone, and on the
other three it would refuse every request. Bound every request yourself if
the code may run on a serial link.

### Protobuf on a microcontroller

The `prost` feature is `no_std` but needs `alloc`, and its `bytes`
dependency needs atomic compare-and-swap.

| target | boards here | `prost` |
|---|---|---|
| `thumbv6m-none-eabi` | Pico (RP2040), EBB42 (STM32G0B1) | does not compile |
| `thumbv7em-none-eabihf` | RT1050-EVKB, micro:bit v2 (nRF52833) | compiles; the firmware must provide a global allocator |
| `thumbv8m.main-none-eabihf` | Pico 2 (RP2350) | compiles; the firmware must provide a global allocator |

`scripts/check-features.sh` checks all three rows. Of the firmwares here,
`firmware-rp` and `firmware-imxrt` define an allocator (for the WASM
runtime); `firmware-nrf52` and `firmware-stm32` do not. No heap-free
protobuf codec is in the library.

A heap-free board therefore uses `postcard`, as the example's board
wirings do when CI builds them. The message types are the same structs,
and the application code does not change, because it is generic over the
codec. The bytes on the wire do change: postcard is not protobuf
(`tests/app.rs` shows both encodings of one reading). Every peer of a
postcard board then speaks postcard on those keys, or something in between
decodes with one codec and encodes with the other. Nothing in this
repository does that translation: `mw-gateway` relays payload bytes
unchanged.

### Testing without a deployment

The `memory` feature is an in-process backend that implements every
transport and discovery trait, with timeouts on tokio's timer. The
example's `tests/app.rs` runs the whole loop over it with both codecs, and
tests the handler as a plain function:

```sh
cargo test -p mw-example-thermostat --all-features
```

`tests/conformance/` holds the contract of each trait as test cases.
`tests/memory.rs`, `tests/zenoh.rs`, `tests/grpc.rs`, `tests/serial.rs`,
`tests/smbus.rs`, `tests/mdns.rs` and `tests/dns_sd.rs` run them against
their backends, and `tests/zenoh_lite.rs` checks the board client against
a `zenoh` 1.10 session.

### Gaps

These are the places one codebase does not reach yet. Each shows up in
the example.

1. No `.proto` files and no code generation. Messages are hand-tagged
   `prost` structs, and a `.proto` for another language is written by hand
   to match.
2. No protobuf on `thumbv6m`, and none without an allocator anywhere
   ([above](#protobuf-on-a-microcontroller)). A heap-free board speaks
   postcard.
3. Nothing translates between codecs. A protobuf mesh and a postcard board
   need a relay that you write.
4. A serial board reaches the cluster only through `mw-gateway`, which
   relays `app/**` publications, `disc/*` beacons and an allowlist of
   `sys/*` requests. It does not forward application requests to the
   device, and it asks the device for `sys/info` at start, which the
   example board does not serve. The example board has not been run behind
   it.
5. On a board one value publishes and answers. On the host backends those
   are two values. The library has no adapter, so the example defines
   `Pair`.
6. The library has no portable timeout or select. A request on a serial
   link has no bound of its own. The example defines `until`.
7. The only host `Clock` in the library is `mdns::host::TokioClock`, behind
   the `mdns` feature, and the only embassy one is behind `mdns-embassy`.
   The example defines its own.
8. A `Handler` is synchronous, so portable request handling cannot await:
   it cannot use an async `KvStore` such as `kv::remote::RemoteKv`, or call
   another service. The async forms are host only
   (`GrpcResponder::next_call`, `mw-service`'s `ServiceHandler`). The mesh
   example therefore keeps its set point in RAM per pod and declares one
   replica.
9. The mesh runner shares the handler, not the loop. It has no hook for
   periodic work and delivers subscriptions to a synchronous `on_sample`
   hook, not as a `Subscriber`.
10. Discovery differs most. `zenoh_lite` implements neither `Announce` nor
    `Browse` (no liveliness tokens), so a `ZenohDiscovery` browser does not
    see a board on it; the example addresses that board by its node id.
11. Only the mesh authenticates a caller to the handler. Zenoh sender ids
    are the sender's claim, and a serial link carries none.
12. The board wirings are compiled for three Cortex-M targets and run on
    the host. No firmware crate here hosts a native application, and the
    example has not run on hardware or in a cluster.

## Cargo features

| feature    | what                                              | builds on                    |
|------------|---------------------------------------------------|------------------------------|
| `ble`      | BLE GATT and BLE advertising                      | `no_std`, no heap (RP2040)   |
| `serial`   | COBS-framed link over any byte stream             | `no_std`, no heap            |
| `espnow`   | ESP-NOW broadcast pub/sub                         | `no_std`, no heap            |
| `smbus`    | SMBus multi-master message passing over I2C       | `no_std`, no heap (embedded-hal 1.0) |
| `zenoh`    | Zenoh pub/sub, get/queryable, liveliness discovery | `std` + tokio               |
| `zenoh-otel` | OpenTelemetry spans and metrics of the Zenoh backend, optional W3C trace context on the wire (off unless enabled) | `zenoh` + `opentelemetry` API |
| `grpc`     | gRPC unary calls, a bus service, health           | `std` + tokio + tonic        |
| `istio`    | Istio mesh helpers and `grpc::mesh` for `grpc`    | `std`                        |
| `mdns`     | mDNS browse (`MdnsSocket`) and announce (`MdnsAnnouncer`) | `std` + tokio        |
| `mdns-core` | the mDNS shells generic over a UDP and a clock seam (`datagram::Datagram`, `clock::Clock`); `mdns` enables it | `no_std`, no heap |
| `mdns-embassy` | the mDNS shells over embassy-net (`mdns::embassy_seam`) for boards | `no_std`, no heap + embassy-net |
| `dns-sd`   | unicast DNS-SD browse against cluster DNS         | `std` + tokio                |
| `memory`   | in-process backend for tests and examples         | `std` + tokio                |
| `kv-file`  | durable key-value store (`kv::file::FileKv`), an append-only log | `std`          |
| `zenoh-lite` | heap-free Zenoh 1.x client (`zenoh_lite`) for boards: pub/sub, queryables, requests over one byte stream | `no_std`, no heap |
| `mtls-lite` | mutual TLS 1.3 to the mesh router for a board running `zenoh_lite` (`mtls_lite`): a PKCS#10 request made on the board, the installed chain checked against its key and name, the mesh CA pinned and only server certificates taken from the router | `no_std`, no heap |
| `trust`    | signed payload checks (SHA-256; Ed25519 and ECDSA P-256 verify) | `no_std`, no heap |
| `postcard` | serde codec                                       | `no_std`                     |
| `prost`    | protobuf codec                                    | `no_std` + `alloc`           |

None are on by default. Firmware enables `ble,postcard` or `serial,espnow`;
services enable `zenoh` and/or `grpc,istio,prost`, with `mdns` or `dns-sd`
for discovery. The embedded and host sets share no dependencies
(`scripts/check-features.sh`). The crate documentation (`src/lib.rs`) lists
the modules that are always built.

## What each backend does

The traits are in `transport` (`Publisher`, `Subscriber`, `Requester`,
`Gather`, `Responder`) and `discovery` (`Announce`, `Browse`); every
`Subscriber` declares its `DELIVERY` (what happens when it falls behind).
The rustdoc of each backend is the authority; this is a summary of it.

| backend | pub/sub | `DELIVERY` | `request_with` timeout | `Target::Node` | `Gather` | caller identity (sender / principal) | `Announce` | `Browse` | gaps |
|---|---|---|---|---|---|---|---|---|---|
| `transport::memory` | yes | drop oldest, per-sender order | honoured (tokio timer) | yes | yes | node id / set per node | `MemoryDiscovery` (beacons) | `MemoryDiscovery` | reported |
| `zenoh` | yes | block (back-pressure), per-sender order | query timeout, default 5 s | yes (per-node queryables) | yes | session id / none | `ZenohDiscovery` (liveliness) | `ZenohDiscovery` | reported, per key |
| `grpc` (`GrpcTransport`, `GrpcResponder`) | yes (bus service) | drop oldest, per-sender order | `grpc-timeout` plus local deadline | no (`UnsupportedTarget`) | no | `mw-client` id / SPIFFE ID from the sidecar's XFCC (`istio`, opt-in) | `GrpcAnnouncer` (health `SERVING`) | `MeshBrowse` (wraps a DNS-SD browser, checks health) | reported |
| `grpc::mesh::MeshClient` (`istio`) | no | — | `grpc-timeout`, default 5 s | yes, if the directory record names the node | yes | client id / as above | — | — | — |
| `serial::link` | yes | drop newest (inbox), per-sender order | no clock: caller bounds the call | ignored (one peer) | no | configured peer / none | `PubSubDiscovery` beacons | `PubSubDiscovery` | none |
| `smbus` | yes (broadcast, general call) | drop newest (inbox), per-sender order | honoured (node clock), default 1 s; deadline carried | yes (SMBus address) | no | node address / none | `PubSubDiscovery` beacons | `PubSubDiscovery` | reported, per sender |
| `espnow` | yes | drop newest, per-sender order | — (no request/response) | — | no | MAC / none | `PubSubDiscovery` beacons | `PubSubDiscovery` | none |
| browser mesh (`web/src/mesh`, WebRTC data channels between pages) | yes (channel data only: no `sys/`, `ch/`, `drv/` keys) | reliable, ordered per peer | three read-only hello keys, 5 s | — | no | the node the peer's id names, self-asserted / none | its id on a PeerJS-compatible server | the server's listing, or a rendezvous peer | none |
| `ble` GATT | server notifies, client subscribes | drop newest, per-sender order | no clock: caller bounds the call | ignored (one peer) | no | server sees the link's peer / none | — | — | none |
| `ble::advert` | yes | drop newest, no per-sender order | — | — | no | advertiser address / none | `PubSubDiscovery` beacons | `PubSubDiscovery` | none |
| `mdns` | — | — | — | — | — | — | `MdnsAnnouncer` | `MdnsSocket` (exact kinds) | — |
| `dns::unicast` (`dns-sd`) | — | — | — | — | — | — | — (the Kubernetes Service is the announcement) | `UnicastDnsSd` (exact or prefix) | — |

`zenoh_lite` is not in the table. It follows `zenoh`, with these
differences: its subscriber drops the newest sample, it has no discovery,
its handler gets no request id, and it is one stream, so samples that
arrive while it waits for a reply are dropped and counted
([What differs per target](#what-differs-per-target)).

The DNS-SD browsers report no node id. `MeshBrowse` fills it in from the
`mw-node` header of an endpoint's health service when that service sends
one (`HealthService::with_node`, as `mw-service` pods do), and then
`Target::Node` through a `MeshClient` reaches that endpoint. For records
without a node id it does not.

### Trace context

A W3C `traceparent` and an `x-request-id` set in `RequestOptions` reach the
handler's `RequestMeta` unchanged over the memory backend, Zenoh (in the
query attachment) and gRPC, including every call of a `MeshClient` gather
(as headers). `zenoh_lite` carries both and hands its handler the trace
context without the request id. The serial link, ESP-NOW and BLE carry
neither; their handlers see `None`.

### The mesh service runner

The workspace crate `mw-service` (in `service/`) is the mesh service
runner: a service is declared with `Service::builder(name)`, and the same
declaration produces its Kubernetes manifests (`--print-manifests`). Its
API, the runner (serving, drain, OTLP traces, discovery of called kinds,
node ids, the Zenoh session) and the manifest rendering are implemented;
design.md, "Mesh service runner", lists each requirement and its test.

`examples/discover_and_call.rs` puts the host backends together on
loopback: one service kind announced over Zenoh, mDNS and a stub cluster
DNS, every event fed into one `discovery::Directory`, then `request_with`
and `Gather` over Zenoh and the gRPC mesh client
(`cargo run --example discover_and_call --features zenoh,grpc,istio,dns-sd,mdns`).

## Building and testing

Requirements and the tests that cover them are listed in `design.md`.
CI (`.github/workflows/ci.yml`) runs these on every pull request:

| job | command |
|---|---|
| Format | `cargo fmt --all --check` in every workspace of the tree |
| Clippy | `cargo clippy --workspace --all-targets --all-features -- -D warnings`, and the RP firmware per chip |
| Workspace tests | `cargo test --workspace --all-features` |
| Coverage | the same tests under `cargo llvm-cov`, with a line coverage floor |
| Feature isolation | `bash scripts/check-features.sh` |
| No deployment site named | `bash scripts/check-site-agnostic.sh` |
| No fuse or OTP writes | `bash scripts/check-no-fuse-writes.sh` |
| Mesh PKI | `scripts/mesh-pki-rehearsal.sh` |
| RP and STM32 base firmware | `cargo build --locked --release` per chip |
| Web | `bash web/check.sh` |

The ESP firmwares need the espup toolchain and are built locally. The host
workspace needs a C compiler: it links through `cc`, and `ring` and
`aws-lc-sys` build C. On NixOS:
`nix-shell -p gcc cmake pkg-config perl --run 'cargo test --workspace --all-features'`.
The firmware workspaces link their host programs with `scripts/host-ld`
and need none. The flake builds the service binaries and images
([Containers and the robot VM](#containers-and-the-robot-vm-nix)).

## Security

- Who a handler can trust, per backend: the "Trust model" sections of
  `src/zenoh.rs` and `src/zenoh/discovery.rs`, and "Request metadata" in
  `src/grpc/responder.rs`.
- The mesh PKI (an offline root, an issuing CA, leaves):
  `docs/pki-three-layer.md` and `docs/pki-ceremony.md`. Enrolling a
  machine: [A mesh certificate](#a-mesh-certificate-mwctl-enroll).
- Mutual TLS from a board: the `mtls-lite` feature (module `mtls_lite`).
- Signed payloads and firmware updates: the `trust` feature
  (`loader::trust`, `fw_ota`) and
  [Updating a device through the gateway](#updating-a-device-through-the-gateway).
- The browser endpoint and what it may not do: `docs/wsgw.md`.

## Persistence

`kv` puts a key-value store behind one trait, `KvStore`. It has a blocking
twin, `KvStoreSync`, because request handlers are synchronous; `Blocking`
adapts one to the other. Keys are ordinary middleware keys. Every write is
stamped with a revision, and a put or delete can be made conditional with
`Expect` (compare-and-swap). Scans return keys in order, in pages.

| store | where | durability | builds on |
|---|---|---|---|
| `kv::table::KvTable` | RAM, fixed capacity | none | `no_std`, no heap |
| `kv::file::FileKv` | append-only log file, CRC per record | every acknowledged write survives power loss (`Durability::Sync`), or after `flush()` (`Batched`) | `kv-file` |
| `kv::remote::RemoteKv` | any store, served by `kv::remote::KvHandler` over any `Requester` / `Responder` | the served store's | `no_std`, no heap |

`tests/kv_conformance.rs` is the contract as tests. `tests/kv.rs` runs it
against the table and against the remote store over the in-process bus, and
`tests/kv_file.rs` runs it against the file store in both durability modes.

## Containers and the robot VM (nix)

The flake at the top of the repository builds the service binaries as
static executables with no libc (`*-unknown-linux-none`, the real
std from jvishnefske/rust-std) and wraps each in a minimal OCI image. `nix build
.#hello` gives the binary; `nix build .#image-hello` gives `result`, an
uncompressed docker-archive tarball of the image `localhost/mw/hello:<tag>`,
where the tag is the commit's short hash for a clean tree and `dev` for a
dirty one. The image holds the binary, CA certificates and zoneinfo, no
shell, and runs as uid 65532. Load it with `docker load -i result`,
`podman load -i result`, or on a k3s node with `k3s ctr images import
result` (containerd reads docker-archive tarballs), then run it with
`imagePullPolicy: Never`. `nix build .#image-zenohd` is the Zenoh router,
built from the zenoh release that `Cargo.lock` pins.

Every binary is one line in `nix/binaries.nix`: the attribute name (also
the output name, the installed executable and the image name), the cargo
package and its directory, and either `example` or `bin`, optionally with
`features`. Adding that line is all it takes to get `packages.<name>`,
`packages.image-<name>` and its image check.

### Robot VM

`nix/robot.nix` is a NixOS module for a Linux robot: a SPIRE agent with
the join-token attestor, spiffe-helper keeping the robot's SVID in
`/run/spiffe`, a local Envoy that carries the robot's traffic over mTLS to
the cluster's ingress gateway, and the robot app (`mw-robot`) running as
uid 1000. The app speaks
plain h2c to `127.0.0.1:15001` and Zenoh TCP to `127.0.0.1:17447`; Envoy's
admin is on `127.0.0.1:15000`. The h2c listener keeps the request's
`:authority`, which must match the robot VirtualService's host. The Zenoh
listener opens TLS to the gateway with the SNI in `MW_ZENOH_SNI` (the
Zenoh router's host name at the site), so the gateway needs a TLS server
for that host that routes TCP to zenohd.

Nothing site specific or secret is built in. The robot reads it at boot
from `/var/lib/mw-robot`: `join-token` (from `just helm::robot-join <name>
unix:uid:1000`), `bundle.spiffe` (the SPIFFE-format trust bundle from
ConfigMap `spire-system/spire-bundle`), and optionally `robot.env`, whose
`KEY=value` lines override `MW_SPIRE_SERVER_ADDRESS`, `MW_GATEWAY_ADDRESS`,
`MW_GATEWAY_PORT`, `MW_GATEWAY_SNI`, `MW_ZENOH_GATEWAY_PORT` and
`MW_ZENOH_SNI`. The module has no default for any of these six server
settings (`services.mw-robot.environmentDefaults` defaults to `{ }`). A
system either sets all six there, or sets
`services.mw-robot.serverFromEnvFile = true` and leaves them to `robot.env`;
one that does neither fails an assertion that names what is missing. The
robot VM and the Raspberry Pi image in this repository set
`serverFromEnvFile`, so on them `robot.env` is required (`mw cluster robot enroll`
writes it with all six).

The SPIRE agent starts only once the token and bundle are there. When an
Envoy setting is left to `robot.env`, `mw-envoy` starts only once that file
exists, so an unprovisioned image boots with the app up, Envoy and the agent
held back, and no failed unit. A setting that is still unset when
`spire-agent` or `mw-envoy` starts stops that unit with exit status 78 and a
log line that names the variable; the unit is not restarted.

`nix run .#robot-vm` boots the module as a QEMU guest with the console on
the terminal (root logs in automatically). The host directory given by
`--state` (default `./robot-state`) becomes the guest's `/var/lib/mw-robot`,
so put the three files there before booting. To put the robot on the lab
network, give it a tap device on the lab bridge, the same way the lab's own
nodes are attached. Create the tap once, as root: `ip tuntap add dev
tap-mwrobot mode tap user $USER`, then `ip link set tap-mwrobot master
br-infra up`. After that, `nix run .#robot-vm -- --tap tap-mwrobot` adds a
second NIC with MAC 52:54:00:66:00:21, which the guest addresses statically
as 192.168.66.21/24. `--bridge br-infra` uses QEMU's bridge helper instead,
which needs the setuid helper and an `allow br-infra` line in
`/etc/qemu/bridge.conf`. `--dry-run` prints the QEMU command line without
running it.

`nix flake check` builds every image and checks its contents, runs clippy
on `mw-service`, builds the VM, and runs `checks.robot-boots`. That is a
NixOS test which boots the robot next to a SPIRE server and an
mTLS-checking stand-in gateway inside the nix sandbox. It follows the
robot from attestation through to an accepted request.

### Raspberry Pi image

The same robot runs on a Raspberry Pi Zero 2 W or a Pi 3, which is also
the gateway for one Pico running the RP base firmware on its USB port and
the host of `mw-posix-node`, the Linux payload runner (design.md MS49–MS56).
Each `robot-pi-v<version>` release carries `mw-robot-pi-<tag>.img.zst` and
its `.sha256`, cross-built on a stock x86_64 runner by
`.github/workflows/release-robot-pi.yml`. To build it yourself, `nix build
.#sd-image-robot-pi` on an x86_64 machine cross compiles it (the first
build compiles the base system for aarch64 and takes a long time; the
kernel and Envoy come prebuilt from the NixOS cache), and the same
attribute on an aarch64 machine builds it natively. The image is in
`result/sd-image/`.

To flash it, check the download against its `.sha256` with `sha256sum
-c`, then either open Raspberry Pi Imager, choose "Use custom" and pick
the `.img.zst` file (Imager decompresses it, and its own "OS
customisation" settings do not apply to this image, so leave them off),
or decompress it with `zstd -d` and write the `.img` with `dd` to the
whole card device (for example `/dev/sdX`, not a partition), with
`bs=4M conv=fsync status=progress`. Check the device name twice with
`lsblk` first: `dd` overwrites whatever it is given. The root partition
grows to fill the card on first boot.

The image holds no network, name, key or token. After flashing, the
card's small FAT partition (labelled FIRMWARE) is readable from any
computer: make a folder `mw-robot` on it and put in any of these files.
On every boot the Pi moves them into `/var/lib/mw-robot`, readable by
root only, and deletes them from the FAT partition.

- `wpa_supplicant.conf`, the Wi-Fi networks in wpa_supplicant's own
  format (a `network` block with `ssid` and `psk` per network, and a
  `country=` line for your regulatory domain). Without it Wi-Fi stays
  off; a Pi 3 can use its Ethernet port instead.
- `authorized_keys`, OpenSSH public keys allowed to log in as root.
  Without it SSH does not run; it never accepts passwords, and root has
  none.
- `join-token` and `bundle.spiffe`, the robot's SPIRE join token and the
  trust bundle, exactly as for the robot VM above.
- `robot.env`, `KEY=value` lines. Besides the robot VM's settings it
  takes `MW_ROBOT_NAME`, the gateway's `MW_GATEWAY_*` variables (except
  the port, which is fixed) and a static address: `MW_NET_ADDRESS` in
  CIDR form (for example 192.168.66.30/24), with optional
  `MW_NET_INTERFACE` (default wlan0), `MW_NET_GATEWAY` and `MW_NET_DNS`
  (space separated). Without `MW_NET_ADDRESS` both eth0 and wlan0 use
  DHCP.

Files already on the Pi can be replaced the same way, or over SSH in
`/var/lib/mw-robot`, followed by a reboot.

Plug the Pico in at any time. Udev recognises the RP base firmware by its
USB identity (vendor 2e8a, product 000a on an RP2040 or 0009 on an
RP2350, manufacturer "middleware", product "rp-base"), names its port
`/dev/mw-pico` and starts `mw-gateway` on exactly that port; unplugging
it stops the gateway. Other Pico SDK boards share those ids but not the
strings, so they are left alone. Connect one such board per Pi. The
gateway, the robot app and `mw-posix-node` each run as their own
unprivileged user; only the gateway's is in the `dialout` group.

The Zero 2 W has 512 MiB of RAM, so the image runs Envoy with one worker
thread, caps each service's memory, limits the Go heaps of spire-agent and
spiffe-helper, and keeps half the RAM as compressed swap (zram). The Pi
has no clock battery: certificates are only valid once the network time
has been set, so the robot gets its identity a little after the network
comes up.

`nix flake check` covers the Pi without hardware: `robot-pi-eval`
evaluates both system variants and checks their configuration,
`robot-pi-boots` boots the same role in an x86_64 VM with 512 MiB and no
Pico, provisioning it from a FAT disk, `robot-pi-image` takes the cross
built image apart (and so builds it), and `aarch64-static` checks the
cross compiled binaries.

## Robots and the MCU gateway

Two `mw-service` binaries connect things outside the cluster (design.md,
"Robots and MCU gateway").

`mw-robot` (`robot/`) is the Linux robot application. It never handles
TLS: the robot's spire-agent and spiffe-helper give a local Envoy the SVID
`spiffe://infra.local/robot/<name>`, and the application talks plaintext
to that Envoy on loopback, gRPC (h2c) to `127.0.0.1:15001` and its Zenoh
session to `127.0.0.1:17447`. Every tick it calls `demo/echo` with a fresh
trace and publishes its state on `app/robot/<name>/state`. Off cluster
there is no cluster DNS, so called kinds resolve through
`MW_STATIC_ENDPOINTS` (dial address and `:authority` per kind); without
it the robot defaults to the Envoy listener and the kind's
`<name>.apps.svc.cluster.local:50051` authority. Set `MW_ROBOT_NAME`; the
other variables are in the crate docs.

`mw-gateway` (`gateway/`) bridges one serial-attached device running the
ESP base firmware to the Zenoh fabric. The device's `app/...`
publications go to Zenoh under the same keys (or under `app/<ns>/...`
with `MW_GATEWAY_NAMESPACE`), its `disc/<kind>` beacons become Zenoh
discovery records whose node is the device's MAC, and the cluster reaches
`sys/info` and the device log through the gateway's served kind `gw/sys`.
Signed updates go through `gw/sys` too, for the callers listed in
`MW_GATEWAY_UPDATERS` and nobody else (the list is empty by default, so
updates are off).

### Updating a device through the gateway

The gateway reaches its device over the serial port, where the device
treats every request as coming from someone holding the board. So the
gateway applies the device's over-the-air rules to mesh callers before
it forwards anything. The caller must be in `MW_GATEWAY_UPDATERS`, as
the SPIFFE ID the gateway's sidecar reports. The device must already be
claimed (`mwctl trust claim` on the serial port; a claim never goes
through the gateway). One transfer runs at a time, owned by the caller
that began it. Commits must be signed, and the device checks the
signature. `start` and `stop` must be signed control requests, which
the gateway verifies against the device's pinned key, the device's MAC
and a counter above the last one it accepted. A payload `begin` through
the gateway is a serial `begin`, so the running payload stops while the
new one loads.

The client is `mw-update` (`cargo run -p mw-gateway --bin mw-update --`).
It finds the gateway the way an off-cluster service does, through a
static endpoint: `--endpoint gw/sys=<dial host:port>@<authority host:port>`,
or the `gw/sys` entry of `MW_STATIC_ENDPOINTS`. Usually that is the
local Envoy, which presents the caller's SVID. The commands mirror
mwctl's: `info`, `upload <FILE.wasm> --key <KEYFILE> [--version N]
[--start]`, `start|stop --key <KEYFILE>`, and on a Pico 2 `fw info`,
`fw update <IMAGE> --key <KEYFILE> [--no-reboot]`, `fw reboot`,
`fw confirm` and `fw abort`. Every request carries an `x-request-id`,
and a request that timed out is resent with the same id, which the
gateway answers from its replay cache rather than acting twice.
`MW_GATEWAY_UPDATE_TIMEOUT_MS` (default 20 s) is how long the gateway
waits for the device to answer an update request. `MW_GATEWAY_STATE`
(default `/var/lib/mw-gateway`, which must be writable and persistent)
holds the highest signed start/stop counter the gateway has accepted,
written before each one is forwarded. A Pi has no real-time clock, so
until either that file exists or the clock has synced (it counts only
from 2026-01-01 on), signed `start` and `stop` are refused as
unavailable, and so is any whose counter cannot be written. Uploads
still work, because the device checks a signed commit's version itself. After `fw update`
reboots a Pico 2, its USB serial device re-enumerates and the gateway's
stream closes. The gateway then exits and its supervisor restarts it,
while `mw-update` keeps retrying the confirm.

The `mw-gateway` binary answers `gw/sys` through the `mw-service` runner
(`gateway/src/main.rs`). A process that embeds the gateway can serve it
with `mw_gateway::serve_sys` instead, which is how the tests run
`mw-update` end to end.

### Running the gateway against the ESP32-CAM (documented, not yet run)

On a workstation with the ESP32-CAM on `/dev/ttyUSB0`, the gateway needs
a Zenoh router to connect to: `MW_ZENOH_ROUTER` names it, for example
the cluster's zenohd reached through a port-forward or the robot Envoy's
`tcp/127.0.0.1:17447`. The port defaults to `/dev/ttyUSB0` at 115200
baud (`MW_GATEWAY_SERIAL`, `MW_GATEWAY_BAUD`); the gateway opens exactly
that path, never searches for ports, and leaves DTR and RTS deasserted
so opening it does not reset the board. Run `cargo run -p mw-gateway`
with those variables set. Close `mwctl monitor` or any other program on
the port first, since only one program can hold it.

On start the gateway asks the device for `sys/info` and binds to the
node id in the reply (the MAC, zero padded). From then on, a
`disc/cam/jpeg` beacon from the device shows up in the cluster as an
`Up` for instance `cam-xxxxxx` (the MAC's last three bytes) with that
node, and it is withdrawn when the camera route stops or the record
expires. Any `ZenohDiscovery` browser on `cam/jpeg` sees it, including a
`Directory` fed from one. Camera chunks published on `app/cam/jpeg` arrive
on Zenoh unchanged.

The RP base firmware (Pico, Pico 2) already announces itself on its USB
serial link (design.md V21–V24): `disc/mw/node` with its chip unique id and
one record per key its payload serves, so a Pico behind the gateway shows
up in Zenoh discovery without further setup.

One gap is known for the ESP32-CAM before its first run. Its firmware sends its camera
beacon only over ESP-NOW (`firmware/src/shell/radio.rs`), and its serial
port carries `sys/log` and payload publications. So the `Up` appears only
once the firmware also publishes the beacon on its serial link, a
firmware change outside this crate. Until then the gateway shows the
device's `sys/log` lines through `gw/sys`, including the `disc: up ...`
lines of beacons the device hears on the radio.

## Linux payload host (Raspberry Pi, Kria KD240)

`mw-posix-node` (`posix-node/`; `mw-pi-node` before it hosted more than
Pis) runs WASM payloads on a Linux host, a Pi Zero 2 W or Pi 3 in the
first place and the Kria KD240 after it, with the base firmware's own loader, trust
rules and two-slot store (esp-base's pure core, as the RP firmware uses
it), and joins the cluster through an MCU gateway inside the same
process. To the cluster it is a USB-attached board: its payloads'
`app/...` publications reach Zenoh, the gateway binds its node id and
serves `gw/sys`, and `sys/info` reports chip `linux-aarch64`, the node id
and `Caps::SERVE`; its `sys/manifest` names the board from the device
tree (`ZynqMP KD240 revA/B/1`). Payloads get log, publish, subscribe, ticks, the
clocks, four timers, `serve` and `node_id`; GPIO, SPI, I2C, ADC, UART,
PWM and routes answer `Unsupported` for now (design.md, "Linux payload
host", PN12).

The old `MW_PI_NODE_*` names still work, with a warning, and an existing
`/var/lib/mw-pi-node` is kept; node ids do not change with the rename.

State lives in `MW_POSIX_NODE_STATE` (default `/var/lib/mw-posix-node`): one
file per 4 KiB flash sector under `flash/`, each replaced atomically and
synced, so a power cut leaves the old or the new payload and trust
record. The directory is locked while the node runs. The node id comes
from `MW_POSIX_NODE_NODE_ID` (16 hex digits) or, by default, a hash of
`/etc/machine-id` (`MW_POSIX_NODE_MACHINE_ID` names another file). Other
settings: `MW_POSIX_NODE_MEMORY_BYTES` (a payload's memory cap, default
1 MiB), `MW_POSIX_NODE_LOCAL_SERIAL` (a serial port served beside the
gateway, such as a USB gadget's `/dev/ttyGS0`, for `mwctl`), the
gateway's `MW_GATEWAY_*` (`MW_GATEWAY_SERIAL` and `MW_GATEWAY_BAUD` are
unused) and `MW_ZENOH_ROUTER` (required).

Payload updates through the cluster go through the gateway's update
gate, as for any board behind `mw-gateway`: list the updaters' SPIFFE
IDs in `MW_GATEWAY_UPDATERS` and use `mw-update`. Claim the node with
your key over the local port first (`mwctl --port <local port> trust
claim --key ...`); a claim never passes `gw/sys`. After that the gateway
forwards only signed commits and signed start/stop requests (each with
an `x-request-id`), so the cluster can deliver updates but not forge
them. The gateway keeps its control counter floor in `MW_GATEWAY_STATE`,
by default `<MW_POSIX_NODE_STATE>/gateway`. A payload's served `app/...`
keys are not reachable through `gw/sys`; requests on them go over the
local port.

For a local try without a Pi, run the node on any Linux machine with a
PTY pair as the local port (`socat -d -d pty,raw,echo=0 pty,raw,echo=0`
prints two paths; give one to `MW_POSIX_NODE_LOCAL_SERIAL` and the other to
`mwctl --port`), a writable `MW_POSIX_NODE_STATE` and a zenohd to connect
to. This mode is documented, not covered by the tests, which run the
node, the gateway and Zenoh in one process on loopback.

### Native payloads

A payload whose work is not a WASM module's (a recorder that runs ffmpeg
and writes files, anything that needs sockets or devices) can be a
**native payload**: one signed executable the node stores, verifies and
runs as a supervised child process beside the WASM payload. Its data path
is its own native code; its publications and served `app/...` keys go
through the node, over frames on its stdin and stdout (the
`mw-native-payload` crate, `native-payload/`).

```sh
MW_POSIX_NODE_NATIVE=1 mw-posix-node ...                  # off unless asked for
mwctl --port <local port> trust claim                     # native code never runs unsigned
mwctl --port <local port> native install ./my-payload --start
mwctl --zenoh tcp/router.example.com:7447 --node <ID> native install ./my-payload --start
mwctl --port <local port> native info | native stop | native start
```

- Native code is not confined, so there is no trust on first use: an
  unclaimed node refuses every native request but `info`, on every link.
  An install is the signer's release for the node's chip (`MW_SIGNER`);
  the node checks it at commit and again before every start.
- The executable lives in `<MW_POSIX_NODE_STATE>/native/` (two slots, so
  an install that fails leaves the old one), up to
  `MW_POSIX_NODE_NATIVE_MAX_BYTES` (default 64 MiB). Build it static: the
  node supplies no libraries. `mwctl` refuses an executable built for
  another architecture before sending it.
- The payload gets `PATH`, `MW_NODE_ID`, `MW_PAYLOAD_DATA` (its own
  directory, also its working directory), `MW_PAYLOAD_VERSION` and the
  node's variables named in `MW_POSIX_NODE_NATIVE_ENV` (comma separated),
  which is how an operator configures it. Its stderr goes to `sys/log`.
  One that ends is started again (after 1 s, doubling to 60 s); `native
  stop` keeps it stopped across restarts.
- It runs as the node's user: confinement is the service's (the system
  user, systemd hardening), not the node's.

design.md, "Native payloads (Linux)" (NP1 to NP12), has the protocol and
what was tested.

## A browser onto the mesh (`mw-wsgw`)

A page cannot be a mesh peer: there are no sockets to give a zenoh client,
a non-extractable `CryptoKey` cannot be handed to the browser's own TLS
stack, and a reverse proxy in front of the router would replace a
default-deny ACL with whatever the proxy decides. `mw-wsgw` (`wsgw/`)
terminates the browser's WebSocket instead and speaks the mesh on its own
behalf, as a zenoh **client** holding a normal `tool-<name>` identity.

**It never signs anything.** The page signs with a key it cannot itself
read and the node verifies against the key *it* pinned, so a compromised
endpoint can deny service, read telemetry and lie to the operator but
cannot change what a node runs. `sys/trust/**` is refused by
classification, not by being left off a list: claiming a node needs
physical presence.

The socket carries the product's own serial frame protocol as binary
messages, so the page reuses `web/src/device/client.ts` and
`web/src/device/upload.ts` unchanged behind the `PortLike` adapter in
`web/src/mesh/wsgw.ts` — one implementation of the upload sequence, not
two. A browser cannot set a header on a WebSocket handshake, so the bearer
token is checked on a `POST /api/session` and buys a single-use 30-second
ticket bound to the node; the token never appears in a URL.

Configuration, the eight token checks, every bound, the measured
latencies, the two silent gates a key has to pass, and the list of what a
deployment must add — a `tool-` identity, a router entry, an audience
mapper, a browser sign-in, an ingress — are all in `docs/wsgw.md`.
`nixosModules.wsgw` is the service and `packages.image-mw-wsgw` the image.

Measured on loopback through a real `zenohd` 1.10.1 and a real
`mw-posix-node`, release builds both ends: a round trip through the
endpoint is 1.014 ms mean and 2.304 ms at p99, and the WebSocket hop's own
share of that is 0.366 ms. No control rung is claimed from those numbers —
`docs/wsgw.md` says what was and was not measured.

## The `mw` multicall binary

`tools/mw` builds the one executable the GitHub release ships per Linux
architecture (`mw-x86_64-linux`, `mw-aarch64-linux`, static and libc-free,
with a `.sha256` sidecar and a build-provenance attestation). Every host
program is a subcommand — `mw node`, `mw gateway`, `mw wsgw`, `mw updates`,
`mw updater`, `mw release`, `mw robot`, `mw key`, `mw pki`, `mw otel`,
`mw scraper`, `mw ctl` (the whole mwctl surface), `mw zenohd` (a router in
process) and `mw cluster` (below) — and `mw --help`, like every
subcommand's `--help`, prints usage. A symlink named after an old binary
(`mw-posix-node`, `mwctl`, `zenohd`, …) selects that command through
argv[0], so existing images and units keep working. PKCS#11 options need
`dlopen` and therefore the dynamic build (`cargo build -p mw` or
`nix build .#mw-gnu`), the same exception as `mw-posix-node-gnu`.
Planned subcommands (`mw flash`, `mw provision`, `mw daemon`) are stubs
that point at `docs/home-infra.md`.

## Ops with `mw cluster`

`mw cluster` (run it as `cargo run -p mw -- cluster <command>`; `--help`
lists the commands and options) takes an `mw-service` binary from source
to the lab cluster and back. `mw cluster build` builds the binary and its
container image with nix into `target/mw/bin/` and `target/mw/images/`.
`mw cluster load` copies each image to every lab node and imports it into
k3s's containerd, and `mw cluster apply` renders the binary's own
manifests for the locally loaded image (pull policy `Never`) and applies
them, optionally scaling the Deployment. `mw cluster status`,
`mw cluster logs` (every pod, the application and its `istio-proxy`
sidecar) and `mw cluster down` find what apply created by its
`app.kubernetes.io/managed-by=mw-service` and `app.kubernetes.io/name`
labels. `mw cluster trace` takes a trace id or an `x-request-id`, asks
Tempo through a temporary port-forward (or `MW_TEMPO_URL`), and prints the
spans as a tree.

Two commands provision identity. `mw cluster zenoh apply <svc>…` gives each
service its own Zenoh user with a password drawn from the operating
system's random source; the passwords go straight to cluster Secrets (the
router's dictionary `zenohd-auth` and one `zenoh-<svc>` per service, in
`mw-service`'s credentials format) and are never written to disk. The
dictionary and the router's ACL are rendered from the services named, so
name every Zenoh service of the namespace each time.
`mw cluster robot enroll <name>` asks the lab's SPIRE server for a single-use join
token and installs it, the trust bundle and a `robot.env` with the server
and gateway addresses where the robot VM reads them (`/var/lib/mw-robot`;
`robot.env` is replaced whole): a shared folder (`--robot-dir`),
the VM itself over ssh (`--robot-host`), or a staging directory under
`target/mw/robot/`.

Every command is planned before anything runs, and `--dry-run` prints the
plan instead of running it. Each step is one program with its argument
vector, never a shell line, and the first failing step stops the run.
`MW_LAB_NODES` (comma-separated node addresses, server first) has no
default. `mw cluster load` and `mw cluster robot enroll` need it and fail at
plan time, with exit status 2 and `mw cluster: MW_LAB_NODES is not set: set
it to the comma-separated node addresses, server first`; every other command
runs without it.
`mw cluster robot enroll` also needs `MW_GATEWAY_SNI` and `MW_ZENOH_SNI` (the host
names the mesh gateway serves the robots' h2c and the Zenoh router under)
and writes them to `robot.env`. The other defaults follow the lab: the `apps` namespace, and
the lab repository in `~/src/k8s-logstash-logging`, whose kubeconfig is
fetched once into `target/mw/lab.yaml`. `MW_REPO`, `MW_LAB_DIR`,
`MW_KUBECONFIG`, `MW_TEMPO_URL`, `MW_IMAGE_TAG` and `MW_SSH_USER` override
them. SSH to lab nodes never
prompts and, like the lab's own scripts, does not pin host keys, because
the VMs are rebuilt on an isolated bridge.

## Commands (`just`)

The root `justfile` has seven commands. `just` with no argument lists them, and
each prints its usage for an argument it does not know. Three of them are the
steps a board goes through, and `just` prints those first:

```
just discover                    # 1. what is plugged in or on the LAN, and what each board needs next
just provision [index]           # 2. firmware where it is missing or old (flash <index> for a first one)
just push lan <file>|hello [index]   # 3. a payload (.wasm; hello is a built-in one) or a firmware image
```

Each ends by printing the next command for each board, with its index filled
in, so the usual way through is to run what the last one printed. A KD240
whose SD card holds a released image, with its console's USB cable plugged in:

```
$ just discover usb
USB: 1 board(s)
    1  usb   /dev/ttyUSB1   linux-aarch64  26.11.21 ABI v10 payload empty
         board: ZynqMP KD240 revA/B/1
         next: just push lan hello 1   (no payload yet; hello is the built-in test payload, or name a .wasm file; unclaimed: an unsigned payload is accepted over this cable)
         mesh: just provision 1   (after: just remote router <tls/host:port>; gives it a mesh identity, kd240-<node id>)
```

`next:` is a board in its ROM bootloader (`just provision flash <i>`), silent
or on another ABI (`just provision <i>`), or current with no payload (`just
push lan hello <i>`); `ready:` is a board with a payload, and `mesh:` is a
Linux board's identity, a separate step that needs a router.

A KD240's console is also U-Boot's, and a byte that arrives during U-Boot's
countdown stops the boot at its prompt; a probe's request is such a byte. A
console that does not answer is checked for that prompt, and the line is then
`next: just provision boot <i>`, which types `boot` there.

| command | what it does |
|---|---|
| `just discover [lan\|usb] [seconds]` | Lists the boards, numbered: USB boards (sysfs, then each board's `sys/info`), and LAN nodes found by Zenoh scouting, DNS-SD (`_mw-node._tcp`) and `MW_HIL_LAN`. No argument scans both. `seconds` is the LAN scan window, a whole number, 1 by default; it may be given alone (`just discover 4`). |
| `just provision [index]` | Installs the current base firmware on every board that needs it. With an index it installs on that board, also when it is already current. Arguments that start with `--` go to `tests/hil/provision.py` (`--build`, `--all`, `--no-lan`, `--no-mdns`, `--env-only`, `--enroll-lan`, `--mwctl`, `--scout-seconds`). Sub-commands: `udev` (udev rules for picotool and espflash, uses sudo), `wasm [--no-xtensa]` (both interpreter backends for every platform), `build <chip> [variant]` (build one chip's firmware; no chip lists them), `erase <index>` (remove a board's pinned key; an index or a name, and none lists the boards), `os <image> <cert> <version>` (a Linux root onto the KD240 over the LAN), `check [pytest args]` (the hardware-in-the-loop tests), `image` (the Raspberry Pi SD image), `x86 <target> [--reboot]` (the generic x86_64 system onto a machine's USB stick), `flash [index] [--chip <chip>] [--build] [--all] [--dry-run]` (a board's first firmware through whatever USB shows of it: RP BOOTSEL, the ESP ROM, the STM32 ROM's DFU, or a debug probe over SWD; nothing of ours has to be on the board, and `--dry-run` lists what would be done). |
| `just remote [auth <issuer-url>] [admin <url>] [router <tls/host:port>] [tls <dir>] [clear]` | Stores the remote servers in `~/.config/mwctl/remote.env`. No argument prints what is in effect and where each value came from. |
| `just auth [login [--short]\|status\|token\|logout]` | `mwctl auth ...` against `MW_AUTH_ISSUER`. The default is `login`, which asks for an offline session: a sign-in that outlives the browser session that approved it (30 days where the realm sets that cap). `--short` asks for the browser-length one instead; see below. |
| `just push lan <file> [index]` and `just push remote <file> <node>` | Sends a file to a board. A `.wasm` file is a payload (`mwctl upload --start`); a `.uf2`, `.bin` or `.slot` file is a firmware image (`mwctl fw update`). Both are signed by the signer (`MW_SIGNER`, see [The signer](#the-signer-mwctl-signer)). `remote` reaches node `<node>` through `MW_ZENOH_ROUTER` over mutual TLS. |
| `just key [--help]` | Keys in an HSM or PKCS#11 token through `tools/mw-key`. |
| `just demo [all\|up\|provision\|verify\|down\|updates]` | The end-to-end demo (`docs/demo.md`); no argument runs all of it. `updates` is the updates channel demo (`scripts/updates-demo.sh`). |

The per-chip install steps are private recipes (`_install-<chip>`) that
`just provision` calls. They are not for direct use.

One `mwctl` serves every command: it is built once, with the features
`zenoh,auth`, when a command first needs it. `MWCTL` names a binary to use
instead of building one.

### The index

A board has one index, the number `just discover` prints in front of it.
`just provision <index>`, `just provision erase <index>` and
`just push lan <file> <index>` take it. USB boards come first (ttys in name
order, then boards in BOOTSEL), then the LAN boards by node id. A board
found on both is listed once, under USB. `just discover lan` shows only the
LAN rows, each with the index it has in the whole list. A KD240 row is
followed by its board (from its manifest) and its `os info`.

`just discover` prints this list only. `mwctl scout` prints the raw scouting
table and `scripts/mdns-browse.py` the DNS-SD answers. A scout that fails is
reported on stderr; the boards the other sources found are still listed, and
the command exits 1.

Find the boards, then install the firmware on one of them:

```sh
just discover            # USB and LAN, numbered
just discover usb        # only USB
just discover lan 3      # only the LAN, listening for 3 s
just provision 2         # board 2 of that list, even if it is current
just provision           # every board that needs it
```

Push a payload or a firmware image to a discovered board, on USB or the LAN:

```sh
export MW_SIGNER=pkcs11:mw-release       # or a key file: MW_SIGNER=~/keys/release.key
just push lan blink.wasm 2               # upload and start on board 2
just push lan rp-base-rp2350-0.61-update.uf2 2
```

With no index and exactly one board, `push lan` takes that board; with
several it lists them and sends nothing. It refuses, before anything is
sent, an unsigned push to a board reached over Zenoh, a firmware image for a
board reached over UDP, and a board that sits in BOOTSEL (install its
firmware first with `just provision <index>`).

Set the remote servers once, sign in, and push through the router:

```sh
just remote auth https://sso.example.org/realms/site \
            admin https://admin.example.org \
            router tls/zenoh.example.org:7447 \
            tls ~/.config/mwctl/tls
just remote              # what is in effect, and from where
just auth                # sign in (device login); just auth status shows who
just push remote blink.wasm 310441d265f82484
```

`push remote` needs a router of the form `tls/host:port`, a signer
(`MW_SIGNER` or `signer` in `config.toml`) and a node id of 16 hex digits.

### The signer (`mwctl signer`)

A claimed board takes payload and firmware commits, bindings and, over
ESP-NOW or Zenoh, control requests only signed by the key it pinned at
`trust claim`. That key is named once, not on every command:

1. `--key <KEYFILE>` or `--pkcs11 <LABEL>` on the command, for that command;
2. else `MW_SIGNER`;
3. else `signer` in `$XDG_CONFIG_HOME/mwctl/config.toml`, else
   `~/.config/mwctl/config.toml` (beside `auth.json`).

The value is `pkcs11:<LABEL>` (a key in a PKCS#11 token; module, token and PIN
from `PKCS11_MODULE`, `PKCS11_TOKEN`, `PKCS11_PIN`), `file:<PATH>` or a path (a
32-byte Ed25519 seed file). An empty `MW_SIGNER` is unset. A mesh identity key
(`p256:`, `--p256`) is refused: it signs certificate requests, not payloads.
Any other `<word>:` prefix is refused too; a path with a colon is
`file:<PATH>`. A bad value is a usage error that names `MW_SIGNER` or the file,
reported only by a command that needs a signer.

```sh
mkdir -p ~/.config/mwctl
echo 'signer = "pkcs11:mw-release"' >> ~/.config/mwctl/config.toml
mwctl signer             # signer, from, kind, public key (as `key pub` prints it)
mwctl --port /dev/ttyACM0 trust claim
mwctl --port /dev/ttyACM0 upload blink.wasm --start
```

`mwctl signer` exits 1 when nothing names a signer. Over a serial port or UDP
`start` and `stop` are not signed, so they do not use it. When a claimed board
refuses a signed request, `mwctl` reads its `sys/trust/info` (after the
refusal, never before) and adds the line
`this board trusts <hex>; your signer pkcs11:mw-release is <hex>`, or that the
board requires a signer when none was named. `MW_HIL_PKCS11` and
`MW_HIL_KEY` are deprecated names for `MW_SIGNER`; the justfile and
`tests/hil` use them only when `MW_SIGNER` is unset.

### A sign-in that lasts: `auth login`

`mwctl auth login` asks for an **offline session**: the refresh token keeps
working after the browser session that approved the device login has gone, so
`mwctl auth token` renews unattended for as long as the provider allows.

```sh
mwctl auth login                # or: just auth login
mwctl auth status
# signed in to https://auth.example.org/realms/site as client mwctl:
# the access token expires in 284 s, offline session, refresh valid until 2027-01-04
```

It gets there by asking for one scope beyond the ones the services need,
`offline_access`, which is what an offline session is on Keycloak. The
provider sets the limit and mwctl only reports it — on a realm configured the
way the deployment repository configures this one it is **30 days, idle or
not**, a hard maximum lifespan rather than a lease that renewing extends, and
`auth status` prints the date. After it, sign in again.

That is the default because this sign-in exists to be used unattended: a
machine that keeps enrolling boards, driven over SSH, should not stop to ask
the operator for their passkey in the middle of the work the sign-in was
meant to authorise.

```sh
mwctl auth login --short        # or: just auth login --short
```

`--short` asks for the session this command used to get by default: one that
dies with the browser session that approved it, 30 minutes idle where the
realm's SSO idle timeout is that. It is the choice for a machine that should not hold a
weeks-long bearer credential in `auth.json`. `--offline`, which used to be
how the long session was asked for, is still accepted and now does nothing,
because it names today's default — a script that passes it keeps working and
keeps meaning what it meant.

The store file is the same one either way, mode 0600, with the session's kind
and that expiry date recorded beside the tokens.

`mwctl auth logout` revokes the token at the provider **before** it forgets
it locally, because an offline session outlives the file it was forgotten
from and the stored refresh token is the only thing that can end it. If the
provider refuses or cannot be reached, logout says so and names the date the
session runs to, rather than reporting a clean exit:

```
signed out of https://auth.example.org/realms/site (forgotten here, but the
provider did NOT revoke the offline session: it lives on until 2027-01-04
unless it is ended in the provider's account console)
```

The provider has to offer the scope to the client. In the deployment this was
measured against, `offline_access` is an *optional* client scope of `mwctl`
and of no other client, so a provider that has not been set up for it refuses the whole
request with `invalid_scope` instead of quietly handing back a short session.
Since the long session is what a plain `login` asks for, that refusal is now
what every sign-in against such a provider gets, and it says so plainly:
grant the scope to the client, or sign in with `--short`.

### Remote servers

No server address is built in. Four variables name the remote servers:
`MW_AUTH_ISSUER` (the OpenID Connect issuer), `MW_ADMIN_URL` (the enrolment
server), `MW_ZENOH_ROUTER` (the router, `tls/host:port`) and
`MW_ZENOH_TLS_DIR` (the directory with the client certificate, key and CA).
Each is taken from the process environment first (an empty value counts as
unset), then from `remote.env`, the file `just remote` writes:
`$XDG_CONFIG_HOME/mwctl/remote.env`, else `~/.config/mwctl/remote.env`,
beside `auth.json`, mode 0600. Only `NAME=value` lines for those four names
are read from the file; it is never sourced as shell. A command that needs a
variable that is set in neither place fails with an error that names the
variable and `just remote`, for example
`MW_ZENOH_ROUTER is not set: export it, or store it with: just remote router <tls/host:port>`.

`MW_AUTH_AUDIENCE`, when set, is a client id that `mwctl auth login` asks the provider to add to the access token's audience (the scope `audience:server:client_id:<id>`; Dex needs the target client to list mwctl under `trustedPeers`).

`MW_AUTH_CA`, when set in the environment, is a PEM file of the only CA
certificates `mwctl auth` and `just provision` trust for the issuer and the
enrolment server (a private CA, like the demo's); unset, the platform's roots
are. It is not stored by `just remote`.

`just remote` checks a value before it stores it: the two URLs are
`https://<host>` (plain `http` only to localhost or 127.0.0.1, no `user@`),
the router is `tls/host:port`, and the TLS directory exists and is stored as
an absolute path. An empty value is refused. `just remote clear` removes the
stored values; `clear` together with new values keeps only those.

### A mesh certificate (`mwctl enroll`)

Mutual TLS to the mesh router needs a certificate from the mesh CA for a key
that never leaves the machine it is used on. `mwctl` does the whole exchange,
with the sign-in as the only gate on who may enrol:

```sh
mkdir -m 700 -p ~/.config/mwctl/tls/laptop
mwctl key new --p256 ~/.config/mwctl/tls/laptop/key   # a P-256 key, mode 0600
mwctl auth login                                      # the device login, once
mwctl enroll --profile tool --cn tool-laptop \
      --key ~/.config/mwctl/tls/laptop/key \
      --out-dir ~/.config/mwctl/tls/laptop
# enrolled tool-laptop as tool (serial 4f...): .../cert, .../ca, .../serial
mwctl --zenoh "$MW_ZENOH_ROUTER" --zenoh-tls-dir ~/.config/mwctl/tls/laptop scout
```

`enroll` makes the request (`mwctl key csr`), takes a bearer token (`mwctl
auth token`'s own code path), POSTs both to `$MW_ADMIN_URL/api/enroll` and
writes `cert`, `ca` and `serial` into `--out-dir`, mode 0600. `cert` is the
chain the holder presents -- its own certificate, then every CA certificate
the server sent -- and `ca` is what the server says to trust. Under the
mesh's three layers (`docs/pki-three-layer.md`) that makes `cert` three deep,
leaf then issuing CA then root, which is what a verifier trusting the root
alone needs in order to build the path. It prints neither the token nor the key. The request and its id
stay in `--out-dir`, so running the same command again after a lost answer
returns the certificate that was already issued instead of signing a second
one.

The profiles are the admin server's: `--profile node` for a board
(`kd240-<16 hex digits>`), `tool` for an operator (`tool-<id>`) and `router`
for the router's own TLS identity, which also takes the names it is reached
by and which the server issues only for the names in its own allowlist:

```sh
mwctl key new --p256 router.key
mwctl enroll --profile router --cn mesh.updates.example.org \
      --dns mesh.updates.example.org --key router.key --out-dir .
```

The key is a file here; `--pkcs11 <LABEL>` uses a key in a TPM or an HSM
instead, and then nothing but the signature ever leaves the token. `mwctl
key csr` alone writes just the request, for a CA that is reached some other
way (`mw-pki client`/`mw-pki server` sign one directly; docs/pki-ceremony.md).

### Timeouts

The commands wait as long as a board on a desk or a LAN needs and no longer.

| what | default | override |
|---|---|---|
| LAN scan window of `just discover`, `mwctl scout`, `scripts/mdns-browse.py`, the HIL tests | 1 s | the `seconds` argument, `--seconds`, `--scout-seconds`, `--mw-scout-seconds` |
| scout settle, connect timeout, query wait | 50 ms, 50 ms, 500 ms (a default scan ends within 2.6 s) | |
| one request over a serial port or UDP | 300 ms | `mwctl --timeout`; from the recipes `MW_USB_TIMEOUT_MS` (serial) and `MW_NET_TIMEOUT_MS` (UDP) |
| one Zenoh query | 2 s from `mwctl`; the recipes pass 300 ms | `mwctl --timeout`, `MW_NET_TIMEOUT_MS` |
| first `sys/info` over Zenoh | asked again for 5 s | `--timeout` above 5000 lengthens it; nothing shortens it |
| KD240 console in discovery | one 300 ms probe | `MW_HIL_KD240_WAIT_S` waits for a board that is still booting |
| waiting for BOOTSEL (a person holding a button) | 30 s | `MW_HIL_BOOTSEL_WAIT_S` (seconds; `BOOTSEL_WAIT` is the older name and still read) |

A request the board answers only after some work has a floor. `--timeout`
and the two variables can lengthen a floor and never shorten it:

| requests | serial and UDP | Zenoh |
|---|---|---|
| payload start and bind, `sys/net/addr`, fw abort and reboot, `sys/peer/*` | 1 s | 1 s |
| fw chunk | 1 s | 8 s |
| loader begin and commit, trust claim, fw begin and confirm | 5 s | 8 s |
| fw commit (hashes the whole image) | 15 s | 8 s |
| every `sys/os/*` request except info | (Zenoh only) | 8 s |

`--timeout` applies on `--zenoh` routes as on serial and UDP; it does not
apply with `--espnow`, which has its own timing. The recipes pass no
`--timeout` on a zenoh-listen route, where the board connects to the host.
Waits for a board to come back after an install or an erase, `os update`,
and the ceilings on subprocesses are not shortened.

## Device platform

| path                 | what                                                         |
|----------------------|--------------------------------------------------------------|
| `firmware/`          | ESP base firmware (ESP32, ESP32-S3, ESP32-C3; ESP-NOW for `app/...` keys and DMA routes on ESP32/ESP32-S3): `./build.sh <chip>` |
| `firmware-esp8266/`  | ESP8266 base firmware, protocol only, signed payloads: `./build.sh`, `./flash.sh` |
| `firmware-rp/`       | RP base firmware over USB CDC-ACM: Raspberry Pi Pico (RP2040, stores payloads only) and Pico 2 (RP2350, runs them): `./build.sh rp2040` or `./build.sh rp2350` (ELF and UF2) |
| `firmware-imxrt/`   | i.MX RT1050-EVKB base firmware: A/B bootloader in HyperFlash, the protocol on LPUART1 and USB CDC, a Zenoh node on Ethernet, WASM payloads with IMU and microphone source routes (`tests/payloads/{imu,mic_levels,mic_pcm}.wat`; `mwctl monitor --samples`, `tools/mic_capture.py`), `mwctl fw update`: `./build.sh image`, `./build.sh flash boot a` (SWD) |
| `gateware-5a75b/`    | Colorlight 5A-75B v7.0 (ECP5) gateware, no CPU: two Ethernet links, frame core, bridge engine, WASM core (`nix develop ./gateware-5a75b`, `pytest tests`, `python soc.py`); work in progress, see design.md CL… |
| `wasm-hdl-ref/`      | the gateware WASM core as a no_std Rust model, tested against wasmi; writes the gateware's golden vectors |
| `tools/mwctl/`       | host CLI for one serial port: `cargo run -p mwctl -- --port /dev/ttyUSB0 info`, or one UDP node with `--udp <host>[:port]`; over the air through the bridge with `--espnow <MAC>` (claimed devices, signed uploads); over Zenoh with `--features zenoh` and `--zenoh[-listen] <ENDPOINT> --node <ID>`; `scout` (`just discover lan`) lists the Zenoh nodes on the LAN; signs with the signer named once in `MW_SIGNER` or `~/.config/mwctl/config.toml` (`mwctl signer`), or per command with a key file (`--key`) or a key in a PKCS#11 token such as the TPM (`--pkcs11 mw-release`) |
| `keys/`              | public halves of the release keys (`mw-release.pub`: P-256 in the release workstation's TPM) |
| `tools/espnow-bridge/` | ESP8266 USB↔ESP-NOW bridge sketch for `mwctl --espnow` (`check.sh`: codec test and build; upload with `arduino-cli upload --fqbn esp8266:esp8266:generic -p <port>`) |
| `wasm-host/`         | WASM payload runtime (wasmi) implementing `wasm_abi`          |
| `tools/mw-otel/`     | OTLP export for running middleware: `init()` for host services, `mw-otel-bridge` (boards' `sys/log` as logs, `sys/info` as `mw.node.up`, traffic as spans and metrics; `cargo run -p mw-otel -- --listen tcp/0.0.0.0:7447`), a Grafana dashboard (`grafana/`) and a collector config (`deploy/`) |
| `tools/payload-sim/` | run a payload on the desktop: `cargo run -p payload-sim -- x.wasm` |
| `tools/jpeg-fixtures/` | regenerate (or `--check`) the fake camera's baked JPEG frames in `fixtures/cam/` (8 frames at 240×240 and 120×120, baseline 4:2:0): `cargo run -p jpeg-fixtures` |
| `payloads/`          | Rust payload SDK, examples, WAT and AssemblyScript templates |
| `native-payload/`    | `mw-native-payload`: the payload side of a native payload's link to `mw-posix-node` (frames on stdin and stdout; `serve`, `Outbound`, `Inbound`), and the demo payload `mw-native-demo` ([Native payloads](#native-payloads)) |
| `web/`               | Start guide (try Blink in the simulator, per-board setup), flasher, device console/uploader, editor, Blocks visual editor and simulator, and the browser mesh: payload channels between browsers in a room (`docs/browser-mesh.md`) (`npm run dev`; `web/check.sh`) |

Flash the base firmware once from the web page (Chrome or Edge, Web Serial),
then load payloads over the same USB port, whether it is a CP2102/CH340
bridge or the chip's native USB-Serial-JTAG. A Pico or Pico 2 takes the UF2
from `firmware-rp/build.sh` in BOOTSEL mode (the web page's Start tab offers
it as a checked download when the site was built after
`firmware/build-images.sh`, which builds the ESP images and the Pico UF2s),
then speaks the same protocol on its USB CDC port. The ESP32-C3, ESP8266 and RP2040 builds have no WASM
runtime (the C3 and the RP2040 lack the atomics wasmi needs; the ESP8266
lacks the RAM), so they store payloads but cannot run them.

Board support packages: each ESP firmware describes its pins on `sys/board`
(`mwctl board`; the RP firmware answers `NotFound`), and `cargo run --example bsp_export -- <chip>` (in
`firmware/`) prints the same description as `mw-bsp/1` JSON. A tag
`esp-base-v<version>` makes `.github/workflows/release.yml` attach the images,
BSPs and an ESP Web Tools `manifest.json` to a release and mirror them to
GitHub Pages under `firmware/<version>/` and `firmware/latest/`, where
browsers (the web flasher, Skygraph) can fetch them.

Every base firmware (ESP, RP, i.MX RT, the Linux node) and both simulators
also answer `sys/manifest`: what the node offers payloads, as records an
older host skips when it does not know them: the import groups it serves,
its I2C and SPI buses, each source with the rates, ranges and modes it
takes (the RT1050-EVKB's IMU at 50–800 Hz, 50–400 Hz with the
magnetometer; its microphone at 8–48 kHz), its links and limits
(`mwctl manifest`, the web Device page; design.md MF1–MF5). The `sys/info`
capability bits are derived from it.

Payloads (ABI 8) can name their data instead of keys and routes: they
declare channels in the image (`mw_payload::channels!`) and open them by
name, and a separately signed binding decides what each channel is on a
given node (a local source such as the microphone at 16 kHz levels, a key,
or a key from one other node). `mwctl bind payload.wasm
audio=mic:16000:levels level=key:lab/level`, the web Device page's Channel
binding panel, or `payload-sim --bind` install one; the payload is rebound
without being uploaded again (design.md CH1–CH6, BD1–BD7; example
`payloads/examples/level_meter`).
