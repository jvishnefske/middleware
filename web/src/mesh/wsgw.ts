/**
 * `mw-wsgw` from a page: the **zenoh mTLS fleet mesh**, reached over a
 * WebSocket, as a `PortLike`.
 *
 * Which mesh: *not* the WebRTC browser mesh the rest of this directory is
 * about (`mesh.ts`, `rtc.ts`, `signal.ts`, `discovery.ts` — pages in a room
 * forwarding their payloads' publications to each other, design.md BM).
 * This file is the other mesh entirely: the deployment's zenoh mesh of
 * `mw-posix-node` boards behind a server-side terminating endpoint,
 * `mw-wsgw`, which holds a `tool-*` mesh identity and relays to one node
 * named at sign-in. Nothing here touches WebRTC and nothing in the browser
 * mesh touches this.
 *
 * What goes over the socket is **the product's own serial frame protocol**,
 * COBS-delimited `middleware::serial::frame` runs as binary WebSocket
 * messages — byte for byte what a UART carries (M9 brief §2). So this
 * module is a *transport adapter*, not a protocol client: it exposes the
 * endpoint as a `PortLike` and `DeviceClient` (`device/client.ts`),
 * `trustedUpload` (`device/upload.ts`) and `deploy()` (`deploy/index.ts`)
 * run over it unchanged. That is the whole point. There is one
 * implementation of the upload sequence in this codebase, it is signed in
 * the page with a non-extractable WebCrypto key, and the gateway cannot
 * change what a node runs.
 *
 * Two things a browser forces on the design:
 *
 *  * **A one-time ticket, because a page cannot set a header on a
 *    WebSocket handshake.** `new WebSocket(url)` takes a URL and a
 *    subprotocol list and nothing else. So the bearer token is sent where
 *    a header *can* be set — `POST {baseUrl}/api/session` over HTTPS — and
 *    what comes back is a single-use, 30 s, node-bound ticket that is safe
 *    to put in the URL the socket connects to. The token never appears in
 *    a URL, where it would land in access logs, proxy logs and `Referer`
 *    (brief §2.1, which compares this against the two alternatives).
 *  * **A versioned text envelope opens the session** so the page knows
 *    which node it reached and what it may ask for: `hello` out, `ready`
 *    back, and binary frames only after that. An `error` envelope is
 *    terminal and carries the gateway's own code.
 *
 * **No reconnect loop, deliberately.** A dropped connection is reported
 * and the caller reconnects by calling [`wsgwPort`] again. A transport
 * that silently reconnected mid-upload would resend whatever write was in
 * flight — and a resent `sys/loader/commit` or `sys/payload/bind` is a
 * *replay*, which the node refuses by design (`min_version`, the binding
 * version). The page would then see a trust refusal for an operation that
 * had already succeeded. This is the same class of bug as one correlation
 * id per *attempt* instead of per *request* (see `DeviceClient.request`):
 * a retry you did not ask for turns a success into a refusal. Reconnecting
 * is the operator's call, with a fresh ticket and a fresh sequence.
 */

import { DeviceClient, type RequestOptions } from "../device/client";
import type { PortLike } from "../deploy";
import type { Protocol } from "../protocol/wasm";
import { loadProtocol } from "../protocol/wasm";
import { checkUrl, trimTrailingSlashes } from "../trust/oidc";

/** Where the bearer buys a ticket (brief §2.1). */
export const SESSION_PATH = "/api/session";
/** Where the socket connects, with `?ticket=`. */
export const WS_PATH = "/ws";
/** The only envelope version there is. */
export const PROTOCOL_VERSION = 1;
/** Longest session envelope read or sent; a larger one is a protocol error. */
export const MAX_ENVELOPE_BYTES = 4096;
/** `MAX_MESSAGE_BYTES` from brief §3: the endpoint closes on a larger one. */
export const MAX_MESSAGE_BYTES = 64 * 1024;
/** Longest ticket answer read (it is one small JSON object). */
export const MAX_ANSWER_BYTES = 4096;
/** Brief §3: 5 s from the upgrade to a completed handshake. */
export const HANDSHAKE_TIMEOUT_MS = 5000;
/** The ticket: 32 bytes from the OS CSPRNG, hex. */
export const TICKET_LENGTH = 64;
/**
 * The shortest string sent as a bearer. The endpoint refuses anything
 * shorter with 401 `no-token` (brief §4 check 1); refusing it here costs
 * the operator no round trip.
 */
export const MIN_TOKEN_LENGTH = 16;

/** A node id as the mesh writes it: 16 lowercase hex digits. */
const NODE_RE = /^[0-9a-f]{16}$/;
/** A ticket as the endpoint mints it. */
const TICKET_RE = /^[0-9a-f]{64}$/;

/**
 * The one or two fields this adapter reads off a socket event.
 *
 * Structurally a `MessageEvent` (`data`) or a `CloseEvent` (`code`,
 * `reason`); declared here rather than imported from the DOM so that a
 * test can drive the adapter with plain objects and no DOM at all.
 */
export interface WsgwSocketEvent {
  /** A `message` event's payload: a string, or an `ArrayBuffer` / view. */
  readonly data?: unknown;
  /** A `close` event's status code. */
  readonly code?: number;
  /** A `close` event's reason. */
  readonly reason?: string;
}

/**
 * The part of a `WebSocket` this adapter uses, and no more, so a test can
 * inject a fake without a DOM.
 *
 * Either event mechanism will do: `addEventListener` is used when the
 * socket has one, and otherwise the four handler properties are assigned.
 * The socket must be *connecting* when it is handed over — the adapter
 * waits for an `open` event before it sends `hello`.
 */
export interface WebSocketLike {
  /** Set to `"arraybuffer"` before anything is sent. */
  binaryType: string;
  send(data: string | ArrayBufferLike | ArrayBufferView): void;
  close(code?: number, reason?: string): void;
  addEventListener?(type: string, listener: (event: WsgwSocketEvent) => void): void;
  onopen?: ((event: WsgwSocketEvent) => void) | null;
  onmessage?: ((event: WsgwSocketEvent) => void) | null;
  onerror?: ((event: WsgwSocketEvent) => void) | null;
  onclose?: ((event: WsgwSocketEvent) => void) | null;
}

export interface WsgwOptions {
  /** The endpoint's base URL, e.g. "https://wsgw.example.com". */
  baseUrl: string;
  /** The node to reach: 16 lowercase hex digits. */
  node: string;
  /** Supplies a fresh OIDC access token. `OidcSession.token` fits. */
  token(): Promise<string>;
  /** Injected in tests; otherwise `globalThis.fetch`. */
  fetch?: typeof fetch;
  /** Injected in tests; otherwise `new WebSocket(url)`. */
  socket?(url: string): WebSocketLike;
  /**
   * Injected in tests; otherwise [`HANDSHAKE_TIMEOUT_MS`]. Here so no test
   * has to wait out — or race — a real 5 s deadline.
   */
  handshakeTimeoutMs?: number;
}

/** What `ready` reported: use it to tell the operator what they reached. */
export interface WsgwReady {
  node: string;
  abi: number;
  keys: string[];
  telemetry: string[];
}

/**
 * Why a session could not be opened, or why it ended.
 *
 * `code` is the gateway's own code where it gave one (an `error`
 * envelope's `code`), the ticket POST's HTTP status as a string where that
 * is what failed, and one of this module's own names otherwise
 * (`bad-node`, `bad-url`, `no-token`, `unreachable`, `socket`, `timeout`,
 * `unsupported-version`, `protocol`, `closed`).
 */
export class WsgwError extends Error {
  constructor(
    message: string,
    readonly code?: string,
  ) {
    super(message);
    this.name = "WsgwError";
  }
}

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** Registers `fn` for `type`, by whichever mechanism the socket has. */
function listen(socket: WebSocketLike, type: string, fn: (event: WsgwSocketEvent) => void): void {
  if (typeof socket.addEventListener === "function") {
    socket.addEventListener(type, fn);
    return;
  }
  switch (type) {
    case "open":
      socket.onopen = fn;
      return;
    case "message":
      socket.onmessage = fn;
      return;
    case "error":
      socket.onerror = fn;
      return;
    default:
      socket.onclose = fn;
  }
}

/**
 * A message's bytes, owned. The copy is not waste: Node delivers binary
 * frames as a `Buffer` over a pooled allocation, so a view kept past the
 * handler can be overwritten under the stream.
 */
function bytesOf(data: unknown): Uint8Array | null {
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  if (ArrayBuffer.isView(data)) {
    return new Uint8Array(data.buffer, data.byteOffset, data.byteLength).slice();
  }
  return null;
}

/** `node`, checked, because a mistyped id must not cost a sign-in. */
function checkNode(node: string): string {
  if (!NODE_RE.test(node)) {
    throw new WsgwError(`'${node}' is not a node id: 16 lowercase hex digits`, "bad-node");
  }
  return node;
}

/**
 * `base` as the socket's origin: `https:` → `wss:`, and `http:` → `ws:`,
 * which [`checkUrl`] has already restricted to localhost (a token must not
 * cross a plain HTTP hop, and the one exception is a local test).
 */
function wsOrigin(base: string): string {
  if (base.startsWith("https://")) return `wss://${base.slice("https://".length)}`;
  return `ws://${base.slice("http://".length)}`;
}

/** A JSON object, or null for anything else (an empty or HTML answer). */
type Doc = Record<string, unknown> | null;

function asDoc(value: unknown): Doc {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function text(doc: Doc, key: string): string | null {
  const v = doc?.[key];
  return typeof v === "string" && v.length > 0 ? v : null;
}

/** The string members of `doc[key]`, or none: the key list is advisory. */
function strings(doc: Doc, key: string): string[] {
  const v = doc?.[key];
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];
}

/**
 * The sentence for a ticket POST that did not produce one. The three
 * statuses that mean different things are said differently, because
 * "forbidden" tells an operator nothing about what to do next: 401 is a
 * sign-in to redo, 403 is a right they do not have, and 502 is not about
 * them at all (brief §4 keeps `idp-unreachable` distinct from a refusal
 * for exactly this reason).
 */
function ticketRefusal(status: number, node: string, doc: Doc): WsgwError {
  const said = text(doc, "error") ?? text(doc, "code");
  const detail = said === null ? "" : ` — ${said}`;
  let sentence: string;
  switch (status) {
    case 401:
      sentence = `the gateway did not accept this sign-in (HTTP 401${detail}): sign in again`;
      break;
    case 403:
      sentence = `the gateway refused (HTTP 403${detail}): you may not operate node ${node}`;
      break;
    case 502:
      sentence =
        `the gateway could not check the token (HTTP 502${detail}): the identity provider ` +
        `did not answer — this is not a refusal of your sign-in, try again shortly`;
      break;
    default:
      sentence = `the gateway answered HTTP ${status}${detail}`;
  }
  return new WsgwError(sentence, String(status));
}

/**
 * Buys a one-time ticket for `node`. The bearer goes in a header on a
 * normal HTTPS request and is never put in a URL, never logged and never
 * placed in an error message.
 */
async function buyTicket(base: string, node: string, opts: WsgwOptions): Promise<string> {
  const f = opts.fetch ?? fetch;
  let bearer: string;
  try {
    bearer = await opts.token();
  } catch (e) {
    throw new WsgwError(`no access token for ${base}: ${message(e)}`, "no-token");
  }
  if (bearer.length < MIN_TOKEN_LENGTH) {
    throw new WsgwError(
      `the access token for ${base} is too short to be one (the gateway wants at least ` +
        `${MIN_TOKEN_LENGTH} characters): sign in again`,
      "no-token",
    );
  }
  const endpoint = `${base}${SESSION_PATH}`;
  let res: Response;
  try {
    res = await f(endpoint, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${bearer}`,
        "Content-Type": "application/json",
        Accept: "application/json",
      },
      body: JSON.stringify({ node }),
    });
  } catch (e) {
    throw new WsgwError(
      `${endpoint} could not be reached (${message(e)}); a cross-origin session needs CORS on ` +
        `the gateway -- an Access-Control-Allow-Origin header and an OPTIONS handler`,
      "unreachable",
    );
  }
  const bytes = await res.arrayBuffer();
  if (bytes.byteLength > MAX_ANSWER_BYTES) {
    throw new WsgwError(
      `${endpoint} answered ${bytes.byteLength} bytes, more than a ticket is`,
      "protocol",
    );
  }
  let doc: Doc = null;
  try {
    doc = asDoc(JSON.parse(new TextDecoder().decode(bytes)) as unknown);
  } catch {
    doc = null;
  }
  if (res.status < 200 || res.status >= 300) throw ticketRefusal(res.status, node, doc);
  const ticket = text(doc, "ticket");
  if (ticket === null || !TICKET_RE.test(ticket)) {
    throw new WsgwError(
      `${endpoint} answered with no ticket (${TICKET_LENGTH} hex digits)`,
      "protocol",
    );
  }
  // The ticket is bound to the node named at mint time, so an answer for a
  // different node is either a mix-up or a ticket pointed at another board.
  const said = text(doc, "node");
  if (said !== null && said !== node) {
    throw new WsgwError(
      `${endpoint} minted a ticket for node ${said}, not ${node}`,
      "protocol",
    );
  }
  return ticket;
}

/** `new WebSocket(url)`, where there is one. */
function browserSocket(url: string): WebSocketLike {
  // Asserted rather than imported from the DOM: `WebSocketLike` is a
  // narrower surface on purpose (see its doc comment), and a real
  // `WebSocket` provides every member of it.
  const ctor = (globalThis as { WebSocket?: new (url: string) => WebSocketLike }).WebSocket;
  if (!ctor) {
    throw new WsgwError("this environment has no WebSocket", "socket");
  }
  return new ctor(url);
}

/**
 * One session: the socket, the handshake, and the two byte streams the
 * frame protocol runs over.
 */
class WsgwSession {
  /** Binary messages, in order, as the frame protocol's input. */
  readonly readable: ReadableStream<Uint8Array>;
  /** One chunk out as one binary message. */
  readonly writable: WritableStream<Uint8Array>;

  private source: ReadableStreamDefaultController<Uint8Array> | null = null;
  private settle: ((outcome: WsgwReady | WsgwError) => void) | null = null;
  private ready: WsgwReady | null = null;
  private failure: WsgwError | null = null;
  /** We asked for the close, so the close event is not a failure. */
  private shuttingDown = false;
  private socketClosed = false;
  private closing: Promise<void> | null = null;

  constructor(
    private readonly socket: WebSocketLike,
    private readonly node: string,
  ) {
    socket.binaryType = "arraybuffer";
    // A WebSocket gives a page no receive-side flow control -- there is no
    // way to tell the peer to stop -- so the queuing strategy is what
    // bounds this side: one gateway message at most (brief §3's
    // `MAX_MESSAGE_BYTES`), measured in bytes because that is what a frame
    // run costs. The real backpressure is the gateway's bounded outbound
    // queue, which stops reading the mesh subscription when it fills.
    this.readable = new ReadableStream<Uint8Array>(
      {
        start: (c) => {
          this.source = c;
        },
        cancel: () => {
          // The consumer is done with the read side; the socket has no
          // further purpose. Not awaited: `cancel` must not wait on a
          // shutdown that cancels this very stream.
          void this.close();
        },
      },
      new ByteLengthQueuingStrategy({ highWaterMark: MAX_MESSAGE_BYTES }),
    );
    // The default count strategy (high-water mark 1) is right here: a
    // write is handed to the socket as one message, so there is nothing to
    // queue above it.
    this.writable = new WritableStream<Uint8Array>({
      write: (chunk) => {
        this.sendBinary(chunk);
      },
      close: () => {
        void this.close();
      },
      abort: () => {
        void this.close();
      },
    });
    listen(socket, "open", () => this.onOpen());
    listen(socket, "message", (e) => this.onMessage(e));
    listen(socket, "error", () =>
      this.fail(
        new WsgwError(
          "the gateway socket failed (the browser does not say why; check the URL, the " +
            "certificate and whether the ticket had expired)",
          "socket",
        ),
      ),
    );
    listen(socket, "close", (e) => this.onClose(e));
  }

  /** Sends `hello` and resolves with `ready`, or throws. */
  async handshake(timeoutMs: number): Promise<WsgwReady> {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const outcome = await new Promise<WsgwReady | WsgwError>((resolve) => {
      this.settle = resolve;
      timer = setTimeout(
        () =>
          resolve(
            new WsgwError(
              `the gateway did not finish the session handshake within ${timeoutMs} ms`,
              "timeout",
            ),
          ),
        timeoutMs,
      );
      // Already settled while this promise was being built.
      if (this.failure) resolve(this.failure);
      else if (this.ready) resolve(this.ready);
    }).finally(() => {
      clearTimeout(timer);
      this.settle = null;
    });
    if (outcome instanceof WsgwError) {
      await this.close();
      throw outcome;
    }
    return outcome;
  }

  private onOpen(): void {
    try {
      this.socket.send(JSON.stringify({ v: PROTOCOL_VERSION, hello: { node: this.node } }));
    } catch (e) {
      this.fail(new WsgwError(`the hello could not be sent (${message(e)})`, "socket"));
    }
  }

  private onMessage(event: WsgwSocketEvent): void {
    const data = event.data;
    if (typeof data === "string") {
      this.onEnvelope(data);
      return;
    }
    const bytes = bytesOf(data);
    if (!bytes) {
      this.fail(
        new WsgwError(
          "the gateway sent a message that is neither text nor bytes; the socket's binaryType " +
            "must be 'arraybuffer'",
          "protocol",
        ),
      );
      return;
    }
    if (!this.ready) {
      this.fail(
        new WsgwError("the gateway sent frame bytes before the session was ready", "protocol"),
      );
      return;
    }
    try {
      this.source?.enqueue(bytes);
    } catch {
      // The read side is already closed or errored; the bytes are moot.
    }
  }

  /** A text message: an envelope before `ready`, a protocol error after. */
  private onEnvelope(raw: string): void {
    const size = new TextEncoder().encode(raw).byteLength;
    if (size > MAX_ENVELOPE_BYTES) {
      this.fail(
        new WsgwError(
          `the gateway sent a ${size}-byte envelope, over the ${MAX_ENVELOPE_BYTES}-byte limit`,
          "protocol",
        ),
      );
      return;
    }
    if (this.ready) {
      // Nothing in the frame protocol is text: after `ready` every message
      // is a COBS-delimited frame run, so a string here means the peer is
      // not the protocol this adapter carries.
      this.fail(
        new WsgwError(
          "the gateway sent a text message after the session was ready; every message after " +
            "the handshake is binary frame bytes",
          "protocol",
        ),
      );
      return;
    }
    let doc: Doc;
    try {
      doc = asDoc(JSON.parse(raw) as unknown);
    } catch {
      doc = null;
    }
    if (!doc) {
      this.fail(new WsgwError("the gateway sent an envelope that is not a JSON object", "protocol"));
      return;
    }
    if (doc.v !== PROTOCOL_VERSION) {
      this.fail(
        new WsgwError(
          `the gateway speaks envelope version ${JSON.stringify(doc.v)}, this page speaks ` +
            `${PROTOCOL_VERSION}: upgrade whichever is older`,
          "unsupported-version",
        ),
      );
      return;
    }
    const err = asDoc(doc.error);
    if (err) {
      const code = text(err, "code") ?? "error";
      const said = text(err, "message") ?? "no reason given";
      this.fail(new WsgwError(`the gateway refused the session: ${said}`, code));
      return;
    }
    const ready = asDoc(doc.ready);
    if (!ready) {
      this.fail(
        new WsgwError("the gateway's envelope carries neither ready nor error", "protocol"),
      );
      return;
    }
    const node = text(ready, "node");
    if (node === null || !NODE_RE.test(node)) {
      this.fail(new WsgwError("the gateway's ready names no node", "protocol"));
      return;
    }
    if (node !== this.node) {
      this.fail(
        new WsgwError(
          `the gateway connected this page to node ${node}, not ${this.node}`,
          "protocol",
        ),
      );
      return;
    }
    const abi = ready.abi;
    if (typeof abi !== "number" || !Number.isFinite(abi)) {
      this.fail(new WsgwError(`node ${node} reports no ABI version`, "protocol"));
      return;
    }
    this.ready = {
      node,
      abi,
      keys: strings(ready, "keys"),
      telemetry: strings(ready, "telemetry"),
    };
    this.settle?.(this.ready);
  }

  private onClose(event: WsgwSocketEvent): void {
    this.socketClosed = true;
    if (this.shuttingDown || this.failure) return;
    const code = typeof event.code === "number" ? event.code : 0;
    const why = text(asDoc(event), "reason");
    // Reported, not reconnected: see the module comment on why a silent
    // reconnect mid-upload would resend a signed commit the node then
    // refuses as a replay.
    this.fail(
      new WsgwError(
        `the gateway closed the connection (code ${code}${why === null ? "" : `, ${why}`}): ` +
          `reconnect by calling wsgwPort() again`,
        "closed",
      ),
    );
  }

  /** The first failure wins: it is what the handshake and the streams see. */
  private fail(err: WsgwError): void {
    if (this.failure) return;
    this.failure = err;
    this.settle?.(err);
    try {
      this.source?.error(err);
    } catch {
      // Already closed or errored.
    }
    this.closeSocket(1002, err.code ?? "error");
  }

  private sendBinary(chunk: Uint8Array): void {
    if (this.failure) throw this.failure;
    if (this.shuttingDown || this.socketClosed) {
      throw new WsgwError("the gateway connection is closed", "closed");
    }
    // No "not ready yet" check: there is no way to reach this before the
    // handshake. `connect()` hands the streams out only through a
    // `WsgwPort` or a `WsgwMonitor`, and it builds neither until `ready`
    // has been parsed -- a failed handshake throws instead. A check here
    // would be a branch no test could reach.
    if (chunk.byteLength > MAX_MESSAGE_BYTES) {
      throw new WsgwError(
        `a ${chunk.byteLength}-byte write is over the gateway's ${MAX_MESSAGE_BYTES}-byte message limit`,
        "protocol",
      );
    }
    this.socket.send(chunk);
  }

  private closeSocket(code: number, reason: string): void {
    if (this.socketClosed) return;
    this.socketClosed = true;
    try {
      this.socket.close(code, reason);
    } catch {
      // Already gone.
    }
  }

  /** Idempotent: the socket is closed exactly once, locks are released. */
  close(): Promise<void> {
    this.closing ??= this.shutdown();
    return this.closing;
  }

  private async shutdown(): Promise<void> {
    this.shuttingDown = true;
    // End the read side so a reader's loop finishes with `done` instead of
    // waiting for bytes that are not coming.
    try {
      this.source?.close();
    } catch {
      // Already closed or errored.
    }
    this.closeSocket(1000, "done");
    // Release only what is ours. A stream still locked belongs to a
    // `DeviceClient`, whose own `close()` releases it -- `deploy()` awaits
    // both (commit 57a31b0: a `close()` that is not awaited leaves the
    // streams locked and the next deploy over the same port fails). Taking
    // a lock here would be the mirror image of that bug.
    if (!this.readable.locked) await this.readable.cancel().catch(() => {});
    if (!this.writable.locked) await this.writable.close().catch(() => {});
  }
}

/** Signs in, buys a ticket, connects and completes the handshake. */
async function connect(opts: WsgwOptions): Promise<{ session: WsgwSession; ready: WsgwReady }> {
  const node = checkNode(opts.node);
  const base = trimTrailingSlashes(opts.baseUrl);
  try {
    checkUrl(base);
  } catch (e) {
    throw new WsgwError(message(e), "bad-url");
  }
  const ticket = await buyTicket(base, node, opts);
  const url = `${wsOrigin(base)}${WS_PATH}?ticket=${ticket}`;
  let socket: WebSocketLike;
  try {
    socket = (opts.socket ?? browserSocket)(url);
  } catch (e) {
    throw e instanceof WsgwError
      ? e
      : new WsgwError(`the gateway socket could not be opened (${message(e)})`, "socket");
  }
  const session = new WsgwSession(socket, node);
  const ready = await session.handshake(opts.handshakeTimeoutMs ?? HANDSHAKE_TIMEOUT_MS);
  return { session, ready };
}

/**
 * The endpoint as a `PortLike`, so `deploy({ port })` works unchanged.
 *
 * Built by [`wsgwPort`]. `readable` and `writable` are the frame
 * protocol's two directions; `close()` is idempotent and releases whatever
 * locks are this object's to release.
 */
export class WsgwPort implements PortLike {
  readonly readable: ReadableStream<Uint8Array>;
  readonly writable: WritableStream<Uint8Array>;

  constructor(
    private readonly session: WsgwSession,
    readonly ready: WsgwReady,
  ) {
    this.readable = session.readable;
    this.writable = session.writable;
  }

  /** Closes the socket (once) and releases the streams. */
  close(): Promise<void> {
    return this.session.close();
  }
}

/**
 * Signs in, buys a ticket, connects, completes the handshake, and hands
 * back a port whose streams carry the frame protocol.
 *
 * ```ts
 * const port = await wsgwPort({ baseUrl, node, token: () => session.token() });
 * try {
 *   await deploy({ image, binding, port, passphrase });
 * } finally {
 *   await port.close();
 * }
 * ```
 */
export async function wsgwPort(opts: WsgwOptions): Promise<WsgwPort> {
  const { session, ready } = await connect(opts);
  return new WsgwPort(session, ready);
}

export interface WsgwMonitorOptions extends WsgwOptions {
  /** Every publication the gateway forwards (`app/**`, `sys/log`, ...). */
  onPublish(key: string, payload: Uint8Array): void;
  /** The session ended: `error` unless it was [`WsgwMonitor.close`]. */
  onClosed?(error?: unknown): void;
  /** Injected in tests; otherwise the fetched `protocol-wasm` module. */
  protocol?: Protocol;
}

/**
 * A live trace of one node, and a measured round trip to it.
 *
 * This is the Scope pane's view of the mesh: the publications arrive
 * through `onPublish` and [`probe`] says what the path costs. It owns the
 * session's streams for its lifetime, because a `DeviceClient` locks them
 * -- so a monitor and a deploy cannot share one connection, and a deploy
 * over the mesh means closing the monitor first (or opening a second
 * session with a second ticket).
 *
 * The frames are decoded by `DeviceClient`, not here: one implementation
 * of the protocol, the same one the serial console and `deploy()` use.
 */
export class WsgwMonitor {
  constructor(
    private readonly session: WsgwSession,
    private readonly client: DeviceClient,
    readonly ready: WsgwReady,
  ) {}

  /**
   * A `sys/info` round trip, in milliseconds, measured with
   * `performance.now()`.
   *
   * The browser deliberately coarsens that clock -- without
   * cross-origin-isolation it is quantised to the order of 100 µs, and may
   * be clamped to a whole millisecond -- so this figure is a floor on
   * precision, not a high-resolution measurement. Read it as "about this
   * many milliseconds"; for the numbers brief §10 wants, measure on the
   * server side.
   *
   * One attempt by default: a resend would be measured as part of the same
   * round trip and the figure would be a fiction.
   */
  async probe(opts: RequestOptions = {}): Promise<number> {
    const started = performance.now();
    await this.client.info({ retries: 0, ...opts });
    return performance.now() - started;
  }

  /** Releases the streams and closes the socket. Idempotent. */
  async close(): Promise<void> {
    try {
      await this.client.close();
    } finally {
      await this.session.close();
    }
  }
}

/** Opens a session and watches one node's publications through it. */
export async function wsgwMonitor(opts: WsgwMonitorOptions): Promise<WsgwMonitor> {
  const { session, ready } = await connect(opts);
  let proto: Protocol;
  try {
    proto = opts.protocol ?? (await loadProtocol());
  } catch (e) {
    await session.close();
    throw new WsgwError(`the protocol module could not be loaded (${message(e)})`, "protocol");
  }
  const client = new DeviceClient(
    { readable: session.readable, writable: session.writable },
    proto,
    { onPublish: opts.onPublish, onClosed: opts.onClosed },
  );
  client.start();
  return new WsgwMonitor(session, client, ready);
}
