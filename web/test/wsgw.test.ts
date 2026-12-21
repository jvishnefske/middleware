// `mw-wsgw` from a page (`src/mesh/wsgw.ts`): the ticket exchange, the
// session envelope, and -- the test that matters -- the *published* deploy
// API driven over the socket against the in-memory device.
//
// There is no network and no DOM here: `fetch` is a fake gateway and the
// socket is `FakeSocket`, whose binary messages are relayed into a
// `FakeDevice` on the far side of a `serialPair()`. So test 3 below runs
// the real `deploy()` -- real signing key, real `trustedUpload`, the real
// Rust loader on the device end -- with nothing between them but the
// adapter. That is what "one implementation of upload" has to mean.
//
// Nothing here waits on a timer margin. The handshake deadline is injected
// (`handshakeTimeoutMs`), the gateway answers the hello synchronously, and
// the one timer that must fire is a zero-length one with nothing racing it.

import { afterEach, describe, expect, it } from "vitest";

import type { ByteStreams } from "../src/device/client";
import { deploy } from "../src/deploy";
import {
  HANDSHAKE_TIMEOUT_MS,
  MAX_ENVELOPE_BYTES,
  MAX_MESSAGE_BYTES,
  MIN_TOKEN_LENGTH,
  PROTOCOL_VERSION,
  SESSION_PATH,
  TICKET_LENGTH,
  WS_PATH,
  type WebSocketLike,
  type WsgwOptions,
  type WsgwSocketEvent,
  WsgwError,
  WsgwPort,
  wsgwMonitor,
  wsgwPort,
} from "../src/mesh/wsgw";
import { createSigningKey } from "../src/trust/crypto";
import { memoryStorage, storedKey } from "../src/trust/keyStore";
import { parseCommitBody } from "../src/trust/wire";
import { FakeDevice, FakeTrust, protocol, serialPair } from "./fakeDevice";

const proto = protocol();

const BASE = "https://wsgw.example.com";
const NODE = "0a1b2c3d4e5f6071";
/** 32 bytes of hex, as `getrandom` + hex gives the endpoint. */
const TICKET = "9f3c".repeat(16);
/**
 * A bearer that is recognisable in any string: every assertion that it is
 * absent from a URL or a frame is then a real one.
 */
const TOKEN = "eyJhbGciOiJub25lIn0.a-bearer-token-that-must-never-reach-a-url";
const KEYS = [
  "sys/info",
  "sys/manifest",
  "sys/loader/begin",
  "sys/loader/chunk",
  "sys/loader/commit",
  "sys/payload/bind",
  "sys/payload/start",
];
const TELEMETRY = ["app/**"];
const NOW_MS = 1_761_500_000_000;
const NOW_S = NOW_MS / 1000;

/** Three loader chunks' worth, so the upload is several WS messages. */
const IMAGE = Uint8Array.from({ length: 1500 }, (_, i) => (i * 31 + 7) & 0xff);

/* ------------------------------------------------------------------ */
/* the fake gateway                                                    */

interface Seen {
  url: string;
  method: string;
  headers: Headers;
  body: Record<string, unknown>;
}

interface Answer {
  status: number;
  body?: unknown;
  /** A raw body, for what is not JSON at all. */
  text?: string;
}

/** The ticket answer of brief §2.1, with `over` merged in. */
function ticketOk(over: Record<string, unknown> = {}): Answer {
  return { status: 200, body: { ticket: TICKET, expires_in: 30, node: NODE, ...over } };
}

function readyEnvelope(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    v: PROTOCOL_VERSION,
    ready: { node: NODE, abi: 10, keys: KEYS, telemetry: TELEMETRY, ...over },
  };
}

/** The ticket endpoint: records what it was sent, answers as told. */
function fakeFetch(answers: Answer[]): { f: typeof fetch; seen: Seen[] } {
  const seen: Seen[] = [];
  let at = 0;
  const f = (async (input: RequestInfo | URL, init?: RequestInit) => {
    seen.push({
      url: String(input),
      method: init?.method ?? "GET",
      headers: new Headers(init?.headers),
      body: JSON.parse(String(init?.body ?? "null")) as Record<string, unknown>,
    });
    const answer = answers[at++] ?? { status: 500 };
    const text = answer.text ?? JSON.stringify(answer.body ?? null);
    return new Response(text, {
      status: answer.status,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  return { f, seen };
}

/** Bytes of whatever a `send` was handed. */
function bytesOf(data: ArrayBufferLike | ArrayBufferView): Uint8Array {
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  const view = data as ArrayBufferView;
  return new Uint8Array(view.buffer, view.byteOffset, view.byteLength).slice();
}

/**
 * A WebSocket the test drives: it records what was sent, and `open`,
 * `deliver`, `drop` and `fail` raise the four events. With `handlers` it
 * has no `addEventListener` at all, which is the other half of
 * `WebSocketLike`.
 */
class FakeSocket implements WebSocketLike {
  binaryType = "blob";
  readonly sent: (string | Uint8Array)[] = [];
  closeCalls = 0;
  readonly closeCodes: number[] = [];
  opened = false;
  addEventListener?: (type: string, listener: (event: WsgwSocketEvent) => void) => void;
  onopen?: ((event: WsgwSocketEvent) => void) | null;
  onmessage?: ((event: WsgwSocketEvent) => void) | null;
  onerror?: ((event: WsgwSocketEvent) => void) | null;
  onclose?: ((event: WsgwSocketEvent) => void) | null;

  /** Called with each text message sent (the hello). */
  onText?: (text: string) => void;
  /** Called with each binary message sent (one frame run). */
  onBinary?: (bytes: Uint8Array) => void;

  private readonly listeners = new Map<string, ((event: WsgwSocketEvent) => void)[]>();

  constructor(
    readonly url: string,
    handlers = false,
  ) {
    if (!handlers) {
      this.addEventListener = (type, fn) => {
        const list = this.listeners.get(type) ?? [];
        list.push(fn);
        this.listeners.set(type, list);
      };
    }
  }

  send(data: string | ArrayBufferLike | ArrayBufferView): void {
    if (typeof data === "string") {
      this.sent.push(data);
      this.onText?.(data);
      return;
    }
    const bytes = bytesOf(data);
    this.sent.push(bytes);
    this.onBinary?.(bytes);
  }

  close(code?: number, reason?: string): void {
    this.closeCalls += 1;
    this.closeCodes.push(code ?? 0);
    // A real endpoint answers the close with one of its own.
    this.emit("close", { code: code ?? 1000, reason: reason ?? "" });
  }

  open(): void {
    this.opened = true;
    this.emit("open", {});
  }

  deliver(data: unknown): void {
    this.emit("message", { data });
  }

  /** The cable is cut: a close nobody asked for. */
  drop(code = 1006): void {
    this.emit("close", { code, reason: "going away" });
  }

  fail(): void {
    this.emit("error", {});
  }

  /** The text messages sent, parsed. */
  get texts(): Record<string, unknown>[] {
    return this.sent
      .filter((m): m is string => typeof m === "string")
      .map((m) => JSON.parse(m) as Record<string, unknown>);
  }

  get binaries(): Uint8Array[] {
    return this.sent.filter((m): m is Uint8Array => typeof m !== "string");
  }

  private emit(type: "open" | "message" | "error" | "close", event: WsgwSocketEvent): void {
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn(event);
    const direct = {
      open: this.onopen,
      message: this.onmessage,
      error: this.onerror,
      close: this.onclose,
    }[type];
    direct?.(event);
  }
}

/** The socket's far end: a device on the other side of a virtual cable. */
function relay(socket: FakeSocket, host: ByteStreams): void {
  const writer = host.writable.getWriter();
  socket.onBinary = (bytes) => {
    void writer.write(bytes).catch(() => {});
  };
  const reader = host.readable.getReader();
  void (async () => {
    for (;;) {
      const { value, done } = await reader
        .read()
        .catch(() => ({ value: undefined, done: true as const }));
      if (done) return;
      if (value) {
        socket.deliver(value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength));
      }
    }
  })();
}

interface GatewayConfig {
  answers?: Answer[];
  /** What the gateway does with the hello; the default is a `ready`. */
  hello?(socket: FakeSocket): void;
  /** A device reached through the socket's binary messages. */
  device?: ByteStreams;
  /** Give the socket `on*` handlers instead of `addEventListener`. */
  handlers?: boolean;
  baseUrl?: string;
  node?: string;
  token?: string;
  handshakeTimeoutMs?: number;
}

/** A gateway, as the options `wsgwPort` takes, plus what it recorded. */
function gateway(cfg: GatewayConfig = {}) {
  const { f, seen } = fakeFetch(cfg.answers ?? [ticketOk()]);
  const sockets: FakeSocket[] = [];
  const hello = cfg.hello ?? ((s: FakeSocket) => s.deliver(JSON.stringify(readyEnvelope())));
  const opts: WsgwOptions = {
    baseUrl: cfg.baseUrl ?? BASE,
    node: cfg.node ?? NODE,
    token: () => Promise.resolve(cfg.token ?? TOKEN),
    fetch: f,
    socket: (url) => {
      const socket = new FakeSocket(url, cfg.handlers);
      sockets.push(socket);
      socket.onText = () => hello(socket);
      if (cfg.device) relay(socket, cfg.device);
      // Deferred, because the adapter registers its listeners after this
      // factory returns -- and a microtask, so no test waits on a timer.
      queueMicrotask(() => socket.open());
      return socket;
    },
  };
  if (cfg.handshakeTimeoutMs !== undefined) opts.handshakeTimeoutMs = cfg.handshakeTimeoutMs;
  return { opts, seen, sockets, last: () => sockets.at(-1) as FakeSocket };
}

/** Runs `body` with `globalThis.WebSocket` replaced, then puts it back. */
async function withGlobalWebSocket<T>(ctor: unknown, body: () => Promise<T>): Promise<T> {
  const saved: unknown = Reflect.get(globalThis, "WebSocket");
  Reflect.set(globalThis, "WebSocket", ctor);
  try {
    return await body();
  } finally {
    Reflect.set(globalThis, "WebSocket", saved);
  }
}

/** The `WsgwError` `p` rejected with. */
async function refusal(p: Promise<unknown>): Promise<WsgwError> {
  const e: unknown = await p.then(
    () => null,
    (err: unknown) => err,
  );
  expect(e).toBeInstanceOf(WsgwError);
  return e as WsgwError;
}

const devices: FakeDevice[] = [];
const ports: { close(): Promise<void> }[] = [];

afterEach(async () => {
  for (const p of ports.splice(0)) await p.close().catch(() => {});
  for (const d of devices.splice(0)) await d.close().catch(() => {});
});

/** A `FakeDevice` wired to the far end of the gateway's socket. */
function withDevice(trust?: FakeTrust): { host: ByteStreams; device: FakeDevice } {
  const { host, device: devSide } = serialPair();
  const device = FakeDevice.start(proto, devSide, trust ? { trust } : {});
  devices.push(device);
  return { host, device };
}

/* ------------------------------------------------------------------ */

describe("the ticket exchange", () => {
  it("is where the brief says it is", () => {
    // Pinned: the adapter and the endpoint have to agree, and a silent
    // change to either of these is a connection that never happens.
    expect(SESSION_PATH).toBe("/api/session");
    expect(WS_PATH).toBe("/ws");
    expect(TICKET_LENGTH).toBe(64);
    expect(MIN_TOKEN_LENGTH).toBe(16);
    expect(PROTOCOL_VERSION).toBe(1);
    expect(MAX_ENVELOPE_BYTES).toBe(4096);
    expect(MAX_MESSAGE_BYTES).toBe(64 * 1024);
    expect(HANDSHAKE_TIMEOUT_MS).toBe(5000);
  });

  it("sends the bearer in a header and the node in the body, and keeps the token out of every URL", async () => {
    const { opts, seen, last } = gateway();
    const port = await wsgwPort(opts);
    ports.push(port);

    expect(seen).toHaveLength(1);
    expect(seen[0].url).toBe(`${BASE}${SESSION_PATH}`);
    expect(seen[0].method).toBe("POST");
    // The one place the bearer appears: a header on an HTTPS request.
    expect(seen[0].headers.get("Authorization")).toBe(`Bearer ${TOKEN}`);
    expect(seen[0].headers.get("Content-Type")).toBe("application/json");
    expect(seen[0].body).toEqual({ node: NODE });

    // And the socket's URL carries the ticket and nothing else. A bearer
    // in a URL lands in access logs, proxy logs and `Referer`; a ticket is
    // single use, 30 s and bound to this node, so a leaked log line of it
    // is worth nothing.
    expect(last().url).toBe(`wss://wsgw.example.com${WS_PATH}?ticket=${TICKET}`);
    expect(last().url).not.toContain(TOKEN);
    expect(seen[0].url).not.toContain(TOKEN);
    expect(JSON.stringify(last().sent)).not.toContain(TOKEN);
  });

  it("connects over ws:// to localhost, for a local test only", async () => {
    const { opts, last } = gateway({ baseUrl: "http://localhost:8099/" });
    const port = await wsgwPort(opts);
    ports.push(port);
    expect(last().url).toBe(`ws://localhost:8099${WS_PATH}?ticket=${TICKET}`);
  });

  it("sets binaryType to arraybuffer before anything is sent", async () => {
    const { opts, last } = gateway();
    const port = await wsgwPort(opts);
    ports.push(port);
    expect(last().binaryType).toBe("arraybuffer");
  });

  it("refuses a base URL that would carry the token over plain HTTP", async () => {
    const { opts, seen, sockets } = gateway({ baseUrl: "http://wsgw.example.com" });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("bad-url");
    expect(e.message).toMatch(/not an https URL/);
    expect(seen).toHaveLength(0);
    expect(sockets).toHaveLength(0);
  });

  it("refuses a node id that is not 16 hex digits, before any sign-in", async () => {
    const { opts, seen } = gateway({ node: "0A1B2C3D4E5F6071" });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("bad-node");
    expect(e.message).toMatch(/16 lowercase hex digits/);
    expect(seen).toHaveLength(0);
  });

  it("refuses a token too short to be one without spending a round trip", async () => {
    const { opts, seen } = gateway({ token: "short" });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("no-token");
    expect(seen).toHaveLength(0);
  });

  it("reports a 401 as a sign-in to redo", async () => {
    const { opts, sockets } = gateway({ answers: [{ status: 401, body: { error: "inactive" } }] });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("401");
    expect(e.message).toBe(
      "the gateway did not accept this sign-in (HTTP 401 — inactive): sign in again",
    );
    expect(sockets).toHaveLength(0);
  });

  it("reports a 403 as a right this operator does not have", async () => {
    const { opts } = gateway({ answers: [{ status: 403, body: { error: "not-an-operator" } }] });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("403");
    expect(e.message).toBe(
      `the gateway refused (HTTP 403 — not-an-operator): you may not operate node ${NODE}`,
    );
    expect(e.message).not.toMatch(/sign in again/);
  });

  it("reports a 502 as the identity provider, not as a refusal", async () => {
    const { opts } = gateway({
      answers: [{ status: 502, body: { error: "idp-unreachable" } }],
    });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("502");
    expect(e.message).toMatch(/the identity provider did not answer/);
    expect(e.message).toMatch(/not a refusal of your sign-in/);
    expect(e.message).not.toMatch(/you may not operate/);
  });

  it("reports any other status with its number", async () => {
    const { opts } = gateway({ answers: [{ status: 503, text: "<html>down</html>" }] });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("503");
    expect(e.message).toBe("the gateway answered HTTP 503");
  });

  it("refuses an answer that carries no ticket", async () => {
    const { opts } = gateway({ answers: [ticketOk({ ticket: "not-a-ticket" })] });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("protocol");
    expect(e.message).toMatch(/no ticket/);
  });

  it("refuses a ticket minted for a different node", async () => {
    const other = "ffeeddccbbaa9988";
    const { opts } = gateway({ answers: [ticketOk({ node: other })] });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("protocol");
    expect(e.message).toBe(
      `${BASE}${SESSION_PATH} minted a ticket for node ${other}, not ${NODE}`,
    );
  });

  it("refuses an answer far larger than a ticket", async () => {
    const { opts } = gateway({ answers: [{ status: 200, text: `"${"x".repeat(5000)}"` }] });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("protocol");
    expect(e.message).toMatch(/more than a ticket is/);
  });

  it("reports a gateway that cannot be reached at all, with the CORS hint", async () => {
    const { opts } = gateway();
    opts.fetch = (() => Promise.reject(new TypeError("Failed to fetch"))) as typeof fetch;
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("unreachable");
    expect(e.message).toMatch(/could not be reached \(Failed to fetch\)/);
    expect(e.message).toMatch(/CORS/);
  });

  it("reports a token provider that cannot supply one", async () => {
    const { opts, seen } = gateway();
    opts.token = () => Promise.reject(new Error("the sign-in has expired: sign in again"));
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("no-token");
    expect(e.message).toMatch(/the sign-in has expired/);
    expect(seen).toHaveLength(0);
  });
});

describe("the session envelope", () => {
  it("uses the page's own WebSocket when none is injected", async () => {
    const { opts } = gateway();
    delete opts.socket;
    const made: FakeSocket[] = [];
    class PageSocket extends FakeSocket {
      constructor(url: string) {
        super(url);
        made.push(this);
        this.onText = () => this.deliver(JSON.stringify(readyEnvelope()));
        queueMicrotask(() => this.open());
      }
    }
    const port = await withGlobalWebSocket(PageSocket, () => wsgwPort(opts));
    ports.push(port);
    expect(made).toHaveLength(1);
    expect(made[0].url).toBe(`wss://wsgw.example.com${WS_PATH}?ticket=${TICKET}`);
    expect(port.ready.node).toBe(NODE);
  });

  it("says plainly when there is no WebSocket to use", async () => {
    const { opts } = gateway();
    delete opts.socket;
    const e = await refusal(withGlobalWebSocket(undefined, () => wsgwPort(opts)));
    expect(e.code).toBe("socket");
    expect(e.message).toBe("this environment has no WebSocket");
  });

  it("sends hello and reads ready", async () => {
    const { opts, last } = gateway();
    const port = await wsgwPort(opts);
    ports.push(port);

    expect(port).toBeInstanceOf(WsgwPort);
    expect(last().texts).toEqual([{ v: 1, hello: { node: NODE } }]);
    expect(port.ready).toEqual({ node: NODE, abi: 10, keys: KEYS, telemetry: TELEMETRY });
    // Nothing binary before `ready`, and the hello went after the open.
    expect(last().binaries).toHaveLength(0);
    expect(last().opened).toBe(true);
  });

  it("works over a socket that has only on* handlers", async () => {
    const { opts, last } = gateway({ handlers: true });
    const port = await wsgwPort(opts);
    ports.push(port);
    expect(last().addEventListener).toBeUndefined();
    expect(port.ready.node).toBe(NODE);
  });

  it("takes a ready with no key lists as a ready with no keys", async () => {
    const { opts } = gateway({
      hello: (s) => s.deliver(JSON.stringify({ v: 1, ready: { node: NODE, abi: 10 } })),
    });
    const port = await wsgwPort(opts);
    ports.push(port);
    expect(port.ready).toEqual({ node: NODE, abi: 10, keys: [], telemetry: [] });
  });

  it("reports an error envelope with the gateway's own code and message", async () => {
    const { opts, last } = gateway({
      hello: (s) =>
        s.deliver(
          JSON.stringify({
            v: 1,
            error: { code: "rate-limited", message: "64 requests a second, burst 128" },
          }),
        ),
    });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("rate-limited");
    expect(e.message).toBe("the gateway refused the session: 64 requests a second, burst 128");
    expect(last().closeCalls).toBe(1);
  });

  it("refuses an envelope version it does not implement", async () => {
    // The ready the gateway would send, at a version this page does not
    // implement: refused before any frame is read.
    const { opts, last } = gateway({
      hello: (s) => s.deliver(JSON.stringify({ ...readyEnvelope(), v: 2 })),
    });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("unsupported-version");
    expect(e.message).toBe(
      "the gateway speaks envelope version 2, this page speaks 1: upgrade whichever is older",
    );
    expect(last().closeCalls).toBe(1);
  });

  it("refuses frame bytes sent before ready", async () => {
    const { opts } = gateway({ hello: (s) => s.deliver(new Uint8Array([0, 1, 2]).buffer) });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("protocol");
    expect(e.message).toMatch(/frame bytes before the session was ready/);
  });

  it("refuses an envelope over the size limit", async () => {
    const { opts } = gateway({ hello: (s) => s.deliver("x".repeat(MAX_ENVELOPE_BYTES + 1)) });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("protocol");
    expect(e.message).toBe(
      `the gateway sent a ${MAX_ENVELOPE_BYTES + 1}-byte envelope, over the ${MAX_ENVELOPE_BYTES}-byte limit`,
    );
  });

  it("refuses an envelope that is not JSON", async () => {
    const { opts } = gateway({ hello: (s) => s.deliver("<html>no</html>") });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("protocol");
    expect(e.message).toMatch(/not a JSON object/);
  });

  it("refuses a ready for a node other than the one asked for", async () => {
    const other = "ffeeddccbbaa9988";
    const { opts } = gateway({ hello: (s) => s.deliver(JSON.stringify(readyEnvelope({ node: other }))) });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("protocol");
    expect(e.message).toBe(`the gateway connected this page to node ${other}, not ${NODE}`);
  });

  it("refuses a ready with no ABI version", async () => {
    const { opts } = gateway({ hello: (s) => s.deliver(JSON.stringify(readyEnvelope({ abi: "ten" }))) });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("protocol");
    expect(e.message).toBe(`node ${NODE} reports no ABI version`);
  });

  it("gives up on a handshake that is never answered, and closes the socket", async () => {
    // The deadline is injected and zero-length: the gateway answers
    // nothing, so there is nothing for the timer to race.
    const { opts, last } = gateway({ hello: () => {}, handshakeTimeoutMs: 0 });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("timeout");
    expect(e.message).toBe("the gateway did not finish the session handshake within 0 ms");
    expect(last().closeCalls).toBe(1);
  });

  it("reports a socket that fails without saying why", async () => {
    const { opts } = gateway({ hello: (s) => s.fail() });
    const e = await refusal(wsgwPort(opts));
    expect(e.code).toBe("socket");
    expect(e.message).toMatch(/the gateway socket failed/);
  });

  it("errors the read side on a text message after ready", async () => {
    const { opts, last } = gateway();
    const port = await wsgwPort(opts);
    ports.push(port);
    const reader = port.readable.getReader();
    last().deliver(JSON.stringify({ v: 1, note: "hello again" }));
    const e = await refusal(reader.read());
    expect(e.code).toBe("protocol");
    expect(e.message).toMatch(/text message after the session was ready/);
  });

  it("errors the read side on a message that is neither text nor bytes", async () => {
    const { opts, last } = gateway();
    const port = await wsgwPort(opts);
    ports.push(port);
    const reader = port.readable.getReader();
    last().deliver({ not: "a message" });
    const e = await refusal(reader.read());
    expect(e.code).toBe("protocol");
    expect(e.message).toMatch(/binaryType must be 'arraybuffer'/);
  });

  it("reports a dropped connection and does not reconnect", async () => {
    const { opts, last, seen } = gateway();
    const port = await wsgwPort(opts);
    ports.push(port);
    const reader = port.readable.getReader();
    last().drop(1006);

    const e = await refusal(reader.read());
    expect(e.code).toBe("closed");
    expect(e.message).toBe(
      "the gateway closed the connection (code 1006, going away): reconnect by calling wsgwPort() again",
    );
    // No reconnect loop: no second ticket was bought and no second socket
    // opened. A silent reconnect mid-upload would resend a signed commit,
    // which the node refuses as a replay.
    expect(seen).toHaveLength(1);
    expect(last().closeCalls).toBe(0);
    // And a write after the drop is refused rather than silently dropped.
    const writer = port.writable.getWriter();
    const w = await refusal(writer.write(new Uint8Array([1])));
    expect(w.code).toBe("closed");
    writer.releaseLock();
  });

  it("refuses a frame larger than the gateway's message limit", async () => {
    const { opts } = gateway();
    const port = await wsgwPort(opts);
    ports.push(port);
    const writer = port.writable.getWriter();
    const e = await refusal(writer.write(new Uint8Array(MAX_MESSAGE_BYTES + 1)));
    expect(e.code).toBe("protocol");
    expect(e.message).toMatch(/over the gateway's 65536-byte message limit/);
  });
});

describe("deploy over a WsgwPort", () => {
  /**
   * The test this whole module exists for: the *published* `deploy()`,
   * unchanged, over the socket. Nothing is stubbed between the page's
   * signing key and the Rust loader on the device end -- the adapter
   * carries the same frame bytes a UART would, so the deploy sequence a
   * tool tests is the deploy sequence an operator runs over the mesh.
   */
  it("signs and installs every byte through the socket", async () => {
    const trust = new FakeTrust();
    const made = await createSigningKey("a long enough passphrase", { algorithm: "p256" });
    trust.key = made.publicKey;
    const { host, device } = withDevice(trust);
    const { opts, last } = gateway({ device: host });

    const port = await wsgwPort(opts);
    const storage = memoryStorage();
    await storage.save(await storedKey(made.privateKey, made.publicKey, made.backup));

    const outcome = await deploy({
      image: IMAGE,
      port,
      protocol: proto,
      storage,
      now: () => NOW_MS,
    });

    expect(outcome.signed).toBe(true);
    expect(outcome.version).toBe(NOW_S);
    expect(outcome.fingerprint).toMatch(/^[0-9a-f]{16}$/);

    // The device did the loader's work: every byte written, activated with
    // the right length and CRC, and started.
    expect(device.image).toHaveLength(IMAGE.length);
    expect(Uint8Array.from(device.image)).toEqual(IMAGE);
    expect(device.activated).toEqual({ len: IMAGE.length, crc: proto.crc32(IMAGE) });
    expect(device.started).toBe(true);

    // Signed once, at this version, and the device's replay floor moved.
    const commits = device.received.filter((r) => r.key === proto.constants.keys.commit);
    expect(commits).toHaveLength(1);
    expect(parseCommitBody(commits[0].body)?.version).toBe(NOW_S);
    expect(parseCommitBody(commits[0].body)?.signature).toHaveLength(64);
    expect(trust.minVersion).toBe(NOW_S);

    // It crossed as binary messages -- several of them, since the image is
    // three loader chunks -- and the only text was the hello.
    expect(last().texts).toHaveLength(1);
    expect(last().binaries.length).toBeGreaterThan(IMAGE.length / 512);
    for (const m of last().binaries) expect(m.byteLength).toBeLessThanOrEqual(MAX_MESSAGE_BYTES);

    // `deploy()` closed the port in its `finally`, exactly once.
    expect(last().closeCalls).toBe(1);
    expect(port.readable.locked).toBe(false);
    expect(port.writable.locked).toBe(false);
  });

  it("refuses a device claimed by another key, over the mesh as over a cable", async () => {
    const trust = new FakeTrust();
    const stranger = await createSigningKey("a different long passphrase", { algorithm: "p256" });
    trust.key = stranger.publicKey;
    const { host, device } = withDevice(trust);
    const { opts } = gateway({ device: host });

    const port = await wsgwPort(opts);
    const storage = memoryStorage();
    const made = await createSigningKey("a long enough passphrase", { algorithm: "p256" });
    await storage.save(await storedKey(made.privateKey, made.publicKey, made.backup));

    await expect(
      deploy({ image: IMAGE, port, protocol: proto, storage, now: () => NOW_MS }),
    ).rejects.toThrow(/the device trusts a different key/);
    expect(device.received.some((r) => r.key === proto.constants.keys.begin)).toBe(false);
    expect(device.image).toHaveLength(0);
  });

  it("ends a reader that is still holding the lock, instead of leaving it waiting", async () => {
    const { host } = withDevice();
    const { opts, last } = gateway({ device: host });
    const port = await wsgwPort(opts);
    // A `DeviceClient` holds both locks for a deploy's duration, and
    // `deploy()` runs its close and the port's at the same time. So
    // `close()` cannot cancel the streams -- cancelling one somebody else
    // has locked is not allowed -- and must end the read side itself, or
    // the client's read loop waits for bytes that are never coming.
    const reader = port.readable.getReader();
    const writer = port.writable.getWriter();
    await port.close();
    expect(await reader.read()).toEqual({ value: undefined, done: true });
    expect(last().closeCalls).toBe(1);
    reader.releaseLock();
    writer.releaseLock();
  });

  it("closes twice harmlessly, closing the socket once and leaving no lock held", async () => {
    const { host } = withDevice();
    const { opts, last } = gateway({ device: host });
    const port = await wsgwPort(opts);

    await port.close();
    await port.close();

    expect(last().closeCalls).toBe(1);
    expect(port.readable.locked).toBe(false);
    expect(port.writable.locked).toBe(false);
    // The read side ended rather than being left waiting for bytes.
    const reader = port.readable.getReader();
    expect(await reader.read()).toEqual({ value: undefined, done: true });
    reader.releaseLock();
  });
});

describe("WsgwMonitor", () => {
  it("delivers a publication and measures a sys/info round trip", async () => {
    const { host, device } = withDevice();
    const { opts, last } = gateway({ device: host });

    const published: { key: string; payload: Uint8Array }[] = [];
    let arrived: () => void = () => {};
    const first = new Promise<void>((r) => {
      arrived = r;
    });
    let ended: unknown = "not called";
    const monitor = await wsgwMonitor({
      ...opts,
      protocol: proto,
      onPublish: (key, payload) => {
        published.push({ key, payload });
        arrived();
      },
      onClosed: (error) => {
        ended = error;
      },
    });

    expect(monitor.ready).toEqual({ node: NODE, abi: 10, keys: KEYS, telemetry: TELEMETRY });

    await device.publish("app/level", new Uint8Array([7, 8, 9]));
    await first;
    expect(published).toEqual([{ key: "app/level", payload: new Uint8Array([7, 8, 9]) }]);

    // A real round trip through the adapter: `DeviceClient` encoded the
    // request, the device answered, and the figure is a number of
    // milliseconds (`performance.now()` is coarsened in a browser, so only
    // its finiteness is asserted -- a margin here would be a flake).
    const ms = await monitor.probe();
    expect(Number.isFinite(ms)).toBe(true);
    expect(ms).toBeGreaterThanOrEqual(0);
    expect(device.received.filter((r) => r.key === proto.constants.keys.info)).toHaveLength(1);

    await monitor.close();
    await monitor.close();
    expect(last().closeCalls).toBe(1);
    expect(ended).toBeUndefined();
  });

  it("reports a dropped connection through onClosed", async () => {
    const { host } = withDevice();
    const { opts, last } = gateway({ device: host });
    let ended: unknown = "not called";
    let reported: () => void = () => {};
    const done = new Promise<void>((r) => {
      reported = r;
    });
    const monitor = await wsgwMonitor({
      ...opts,
      protocol: proto,
      onPublish: () => {},
      onClosed: (error) => {
        ended = error;
        reported();
      },
    });

    last().drop(1006);
    await done;
    expect(ended).toBeInstanceOf(WsgwError);
    expect((ended as WsgwError).code).toBe("closed");
    await monitor.close();
  });
});
