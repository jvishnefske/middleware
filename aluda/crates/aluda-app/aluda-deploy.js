// The boundary between aluda's egui app and middleware's browser deploy
// code. It is deliberately the thinnest thing that can be called a
// boundary: it contains **no protocol**. Every byte that goes down the
// wire -- the loader's begin/chunk/commit framing, the 54-byte commit
// message, the signature, the trust-state decision -- comes from
// middleware, because there must be exactly one implementation of the
// deploy sequence and it must be the one an operator runs
// (docs/fleet-rung.md 5.1, the same argument that makes `aluda deploy`
// shell out to `mwctl` rather than linking it).
//
// Why a file in this repository at all, rather than importing middleware
// from the Rust side directly:
//
//   * wasm-bindgen's `module = "..."` import is resolved by the browser
//     at page load, with no bundler in trunk's pipeline, so the module it
//     names must exist and must have no bare specifiers. A file that is
//     always present and loads middleware *lazily* keeps the page
//     working when the bundle is absent, which matters because the
//     bundle is built from the sibling `../middleware` checkout and a
//     plain `trunk build` does not build it.
//   * the two functions the Rust side imports are shaped for the egui
//     frame loop (fire-and-forget plus a callback), not for TypeScript.
//     Adapting that here keeps middleware's API free of aluda's needs.
//
// The bundle is `mw-deploy.js` beside this file: an ES module built from
// middleware's `web/src/deploy/index.ts` by its own vite lib build, so it
// is middleware's tested code and not a copy of it. Expected exports:
//
//   capabilities() -> { webSerial, jspi, secureContext }
//   deploy({ image, binding, onEvent, passphrase, algorithm })
//       -> Promise<{ version, fingerprint, nodeId, bumped, signed, boundDigest }>
//
// where `deploy` prompts for a serial port, loads or creates the
// non-extractable P-256 signing key, reads the device's trust state,
// installs the binding, signs the commit and uploads; `onEvent` receives
// the records this file forwards unchanged. See middleware
// `web/src/deploy/index.ts` for the authoritative types.

// M9 adds the endpoint (`mw-wsgw`) as a second destination, and not one
// byte of protocol with it. What reaches a remote node is middleware's own
// `wsgwPort`, which presents the endpoint as the byte-stream `PortLike`
// that `deploy({ port })` already injects in its own tests -- so
// `trustedUpload` and the published `deploy()` run over the mesh
// unchanged, and there is still exactly ONE implementation of the upload
// sequence. An upload written here would be the second, which is the whole
// thing this file exists to avoid.
//
// The sign-in is middleware's `OidcSession` for the same reason: a device
// grant has a polling interval, a `slow_down` rule and an expiry, all of
// which are already written and tested there.
//
// The mesh exports therefore have to come out of the same bundle:
//
//   wsgwPort({ baseUrl, node, token })    -> PortLike + { ready }
//   wsgwMonitor({ baseUrl, node, token, onPublish, onClosed })
//                                         -> { ready, probe(), close() }
//   OidcSession({ issuer, clientId })     -> { signIn(show), token() }
//
// A bundle that predates them is reported exactly like a missing one: a
// terminal `failed` event naming what to rebuild. It is a property of how
// the page was built, never of what the browser can do, so it never
// appears in a capability.

const BUNDLE = "./mw-deploy.js";

/** The loaded bundle, or the reason it could not be loaded. */
let bundle = null;
let bundleError = null;

/**
 * Loads middleware's deploy bundle once, lazily.
 *
 * A missing bundle is a normal state, not a crash: the page still runs,
 * the Deploy pane says what is missing, and everything that does not
 * need a device (generating and hashing the payload) keeps working.
 */
async function middleware() {
  if (bundle) return bundle;
  if (bundleError) throw bundleError;
  try {
    bundle = await import(BUNDLE);
    return bundle;
  } catch (e) {
    bundleError = new Error(
      `middleware's deploy bundle (${BUNDLE}) is not beside this page, so ` +
        `signing and uploading are unavailable. Build it from the sibling ` +
        `middleware checkout (npm run build:deploy in its web/) and copy ` +
        `mw-deploy.js next to index.html. Cause: ${e?.message || e}`,
    );
    throw bundleError;
  }
}

/**
 * What this browser can do, as the Rust side's `Capabilities` reads it.
 *
 * **Synchronous, pure, and it never throws** -- the pane calls it every
 * frame, so it may not touch the network, may not import anything, and
 * reports an absent API as `false` rather than as an exception.
 *
 * Whether middleware's bundle is beside the page is deliberately *not*
 * reported here. It is not a property of the browser, it is a property of
 * how the page was built, and conflating the two would show "unsupported
 * browser" for a missing file. A missing bundle surfaces where it
 * matters: as `aludaDeploy`'s terminal `failed` event, with a message
 * saying how to build it.
 *
 * Web Serial and JSPI are Chrome and Edge desktop only; neither Safari
 * nor Firefox nor iOS has either. Web Serial also needs a secure context,
 * so on plain http from anywhere but localhost `navigator.serial` is
 * simply absent, and "not a secure context" is the useful half of that.
 */
export function aludaCapabilities() {
  const nav = typeof navigator === "object" && navigator ? navigator : {};
  const wasm = typeof WebAssembly === "object" && WebAssembly ? WebAssembly : {};
  return {
    webSerial: typeof nav.serial === "object" && nav.serial !== null,
    jspi:
      typeof wasm.Suspending === "function" && typeof wasm.promising === "function",
    secureContext: typeof isSecureContext === "boolean" ? isSecureContext : false,
  };
}

/**
 * Signs `image` with the page's non-extractable P-256 key and uploads it
 * over Web Serial, reporting progress through `onEvent`.
 *
 * `passphrase` is used only when this browser holds no key yet: the key
 * is generated extractable inside middleware's `createSigningKey`, an
 * encrypted backup is made under that passphrase, and what is stored is
 * a non-extractable re-import. An empty passphrase means "do not create
 * one", and middleware refuses rather than storing a key with no backup
 * -- losing it means a trip to the board with BOOT held.
 *
 * `onEvent` is called with plain objects:
 *   { kind: "progress", done, total }
 *   { kind: "note", text }
 *   { kind: "done", version, fingerprint, nodeId }
 *   { kind: "failed", text }
 * Exactly one terminal event ("done" or "failed") is delivered, so the
 * Rust side's poll loop always reaches an end state -- including when
 * the bundle is missing or the user dismisses the port chooser, which are
 * both ordinary outcomes rather than exceptions to propagate.
 */
export async function aludaDeploy(image, binding, onEvent, passphrase) {
  return run(onEvent, async (mw, emit) => {
    if (typeof mw.deploy !== "function") {
      throw new TypeError("the deploy bundle exports no deploy()");
    }
    return mw.deploy({
      image,
      binding,
      onEvent: emit,
      algorithm: "p256",
      ...(passphrase ? { passphrase } : {}),
    });
  });
}

/* ------------------------------------------------------------------ *
 * M9: the authenticated endpoint. Still no protocol -- see the header.
 * ------------------------------------------------------------------ */

/**
 * What this browser can do about a *remote* node.
 *
 * **Synchronous, pure, and it never throws**, exactly like
 * `aludaCapabilities`: the pane calls it every frame. It reports the
 * browser and nothing else -- not whether the bundle is beside the page,
 * not whether an endpoint is configured, and not whether anyone is signed
 * in. Those are properties of the page and of the session; conflating any
 * of them with a capability would report "this browser cannot" for a
 * missing file or an empty text field.
 *
 * A remote deploy needs neither Web Serial nor JSPI: the frames cross a
 * WebSocket and the suspending the loader sequence needs is JavaScript's
 * own. It does need a secure context, because the commit is signed in the
 * page with `crypto.subtle`.
 */
export function aludaRemoteCapabilities() {
  return {
    webSocket: typeof WebSocket === "function",
    secureContext: typeof isSecureContext === "boolean" ? isSecureContext : false,
  };
}

/** The page's one sign-in, held for the life of the page (never stored). */
let session = null;

/**
 * Signs in to `issuer` with the device grant, reporting the prompt and
 * then the outcome through `onPrompt`.
 *
 * `onPrompt` is called with plain objects:
 *   { kind: "prompt", userCode, verificationUri }
 *   { kind: "signedIn" }
 *   { kind: "failed", text }
 * Exactly one terminal record ("signedIn" or "failed") is delivered, so
 * the Rust side's state machine always leaves "starting".
 *
 * Nothing is persisted: middleware's `OidcSession` keeps the access token
 * in memory and no refresh token at all, because a credential in web
 * storage is readable by any script on this origin. A reload is a new
 * sign-in, and saying so is better than a silent one that fails later.
 */
export async function aludaSignIn(issuer, onPrompt) {
  const tell = (record) => {
    try {
      onPrompt(record);
    } catch {
      // A throwing callback must not strand the sign-in.
    }
  };
  try {
    const mw = await middleware();
    if (typeof mw.OidcSession !== "function") {
      throw new TypeError(
        `the deploy bundle (${BUNDLE}) exports no OidcSession, so this page cannot sign ` +
          `in to the endpoint's provider. Rebuild it from the sibling middleware checkout ` +
          `with the mesh exports (npm run build:deploy in its web/, with src/deploy/index.ts ` +
          `re-exporting OidcSession, wsgwPort and wsgwMonitor) and copy mw-deploy.js next ` +
          `to index.html.`,
      );
    }
    const next = new mw.OidcSession({ issuer });
    await next.signIn((prompt) =>
      tell({
        kind: "prompt",
        userCode: prompt.userCode,
        verificationUri: prompt.verificationUriComplete ?? prompt.verificationUri,
      }),
    );
    session = next;
    tell({ kind: "signedIn" });
  } catch (e) {
    session = null;
    tell({ kind: "failed", text: e?.message || String(e) });
  }
}

/** The bearer for the endpoint, or a refusal worded as a sign-in to redo. */
function token() {
  if (!session) {
    throw new Error("not signed in to the endpoint's provider: sign in first");
  }
  return session.token();
}

/**
 * Signs `image` in the page and uploads it to `node` through the endpoint
 * at `baseUrl`, reporting progress through `onEvent`.
 *
 * The same event shape and the same terminal-event rule as `aludaDeploy`,
 * because it is the same `deploy()`: the only difference is the `port` it
 * is handed, which here is middleware's `wsgwPort` adapter over the
 * endpoint's WebSocket. The image, the binding, the key, the commit
 * signature and the trust decision are all unchanged, and the endpoint
 * never sees anything but opaque frames.
 *
 * The port is closed in a `finally`, awaited: a `close()` that is not
 * awaited leaves the streams locked and the next deploy over the same
 * port fails (middleware commit 57a31b0). Nothing reconnects: a resent
 * signed commit is a replay the node refuses, so a dropped connection is
 * reported and the operator retries.
 */
export async function aludaDeployRemote({
  image,
  binding,
  onEvent,
  passphrase,
  baseUrl,
  node,
}) {
  return run(onEvent, async (mw, emit) => {
    if (typeof mw.deploy !== "function") {
      throw new TypeError("the deploy bundle exports no deploy()");
    }
    if (typeof mw.wsgwPort !== "function") {
      throw new TypeError(meshMissing("wsgwPort"));
    }
    const port = await mw.wsgwPort({ baseUrl, node, token });
    emit({ kind: "note", text: `endpoint session open to node ${port.ready?.node ?? node}` });
    // The deploy's own `ready` is *not* forwarded as an event. It would
    // be the input to an evidence record, and there is no record to
    // write: AL-WEB-14 is still planned (`design-rust.md`). An event the
    // Rust decoder does not know is shown to the operator as
    // "unrecognised deploy event" (`deploy::web::parse_event`), so
    // emitting one ahead of its consumer would put a line of contract
    // drift in the pane of every real deploy. The monitor's `ready` is
    // forwarded, because the Scope pane consumes it
    // (`aludaMonitor`, `live::Session`).
    try {
      return await mw.deploy({
        image,
        binding,
        port,
        onEvent: emit,
        algorithm: "p256",
        ...(passphrase ? { passphrase } : {}),
      });
    } finally {
      await port.close();
    }
  });
}

/**
 * Watches `node`'s publications through the endpoint.
 *
 * Returns a handle with `probe()` and `close()` synchronously -- the Rust
 * side holds it across frames -- while the session opens in the
 * background. Until it is open, `probe()` is a no-op rather than a queued
 * request: a probe measures a round trip, and one that waited for a
 * handshake would measure the handshake.
 *
 * `onSample` receives `{ key, payload, atMs }` with the publication's
 * bytes **undecoded**: what those bytes mean is the payload's channel
 * layout, which is aluda's own (raw little-endian f64s), so decoding them
 * here would put a second definition of the wire format in a file that is
 * meant to contain no protocol.
 *
 * `onClosed` is called exactly once, with the reason as a string or
 * nothing for a clean close. There is no reconnect: see `aludaDeployRemote`.
 */
export function aludaMonitor({ baseUrl, node, onSample, onReady, onProbe, onClosed }) {
  const handle = { monitor: null, closed: false };
  const tell = (fn, value) => {
    try {
      fn?.(value);
    } catch {
      // A throwing callback must not strand the session.
    }
  };
  const fail = (e) => {
    if (handle.closed) return;
    handle.closed = true;
    tell(onClosed, e?.message || String(e));
  };

  (async () => {
    try {
      const mw = await middleware();
      if (typeof mw.wsgwMonitor !== "function") {
        throw new TypeError(meshMissing("wsgwMonitor"));
      }
      const monitor = await mw.wsgwMonitor({
        baseUrl,
        node,
        token,
        onPublish: (key, payload) =>
          tell(onSample, { key, payload, atMs: performance.now() }),
        onClosed: (error) => {
          if (handle.closed) return;
          handle.closed = true;
          tell(onClosed, error ? (error.message ?? String(error)) : undefined);
        },
      });
      if (handle.closed) {
        // Closed while the handshake was in flight.
        await monitor.close();
        return;
      }
      handle.monitor = monitor;
      tell(onReady, {
        node: monitor.ready?.node ?? node,
        abi: monitor.ready?.abi ?? 0,
        operator: monitor.ready?.operator ?? "",
        keys: monitor.ready?.keys ?? [],
        telemetry: monitor.ready?.telemetry ?? [],
      });
    } catch (e) {
      fail(e);
    }
  })().catch(fail);

  return {
    probe() {
      const monitor = handle.monitor;
      if (!monitor) return;
      monitor.probe().then(
        (ms) => tell(onProbe, ms),
        // A failed probe is not a failed session, and it is not a figure
        // either: nothing is reported, so no fiction enters the summary.
        // A link that has actually gone arrives through `onClosed`.
        () => {},
      );
    },
    close() {
      if (handle.closed) {
        return;
      }
      handle.closed = true;
      const monitor = handle.monitor;
      handle.monitor = null;
      tell(onClosed, undefined);
      if (monitor) {
        void monitor.close();
      }
    },
  };
}

/** `aludaMonitor`'s handle, called from the Rust side. */
export function aludaMonitorProbe(handle) {
  handle?.probe?.();
}

/** `aludaMonitor`'s handle, called from the Rust side. */
export function aludaMonitorClose(handle) {
  handle?.close?.();
}

/** The refusal for a bundle too old to carry the mesh adapter. */
function meshMissing(name) {
  return (
    `the deploy bundle (${BUNDLE}) exports no ${name}, so this page cannot reach a node ` +
    `through the endpoint. Rebuild it from the sibling middleware checkout with the mesh ` +
    `exports (npm run build:deploy in its web/, with src/deploy/index.ts re-exporting ` +
    `wsgwPort, wsgwMonitor and OidcSession) and copy mw-deploy.js next to index.html.`
  );
}

/**
 * The shared shape of both deploy entry points: load the bundle, run
 * `body`, and emit exactly one terminal event whatever happens.
 *
 * One function so the two destinations cannot drift in their event
 * contract -- the Rust side's poll loop depends on exactly one `done` or
 * `failed` arriving before the promise settles, for either of them.
 */
async function run(onEvent, body) {
  const emit = (event) => {
    try {
      onEvent(event);
    } catch {
      // A throwing callback must not strand the upload; the Rust side
      // has already been handed every earlier event.
    }
  };
  try {
    const mw = await middleware();
    const outcome = await body(mw, emit);
    emit({
      kind: "done",
      version: outcome?.version ?? null,
      fingerprint: outcome?.fingerprint ?? null,
      nodeId: outcome?.nodeId ?? null,
    });
    return outcome;
  } catch (e) {
    emit({ kind: "failed", text: e?.message || String(e) });
    return null;
  }
}
