// Host side of the serial protocol over a pair of byte streams.
//
// `DeviceClient` owns a reader loop that feeds the protocol-wasm decoder,
// matches responses to requests by correlation id, and reports console text,
// publications and rejected segments through callbacks. It knows nothing
// about Web Serial or the DOM: it takes a ReadableStream/WritableStream pair,
// which is a SerialPort's `readable`/`writable` in the browser and an
// in-memory pipe in the tests.
//
// Trust (U13): `trustInfo` and `trustClaim` speak `sys/trust/*`; a response
// with wire status 5 rejects with `DeniedError`, whose message says how to
// recover (the device pins a different key; hold BOOT to re-key).

import type { BoardInfo, DeviceInfo, LineEvent, Manifest, Protocol } from "../protocol/wasm";
import { DENIED_CODE, TRUST_KEYS, type TrustInfo, claimBody, parseTrustInfo } from "../trust/wire";

export interface ByteStreams {
  readable: ReadableStream<Uint8Array>;
  writable: WritableStream<Uint8Array>;
}

export interface ClientEvents {
  /** Non-frame bytes from the line. */
  onText?(text: string): void;
  /** A publication from the device (including `sys/log`, `sys/payload/status`). */
  onPublish?(key: string, payload: Uint8Array): void;
  /** A segment that failed to decode. */
  onInvalid?(reason: string, len: number): void;
  /** The reader loop ended (port closed, cable pulled, `close()` called). */
  onClosed?(error?: unknown): void;
}

export interface RequestOptions {
  /** Per-attempt response timeout. */
  timeoutMs?: number;
  /** Additional attempts after a timeout. Error responses are never retried. */
  retries?: number;
}

/** The device answered with a non-zero status. */
export class RequestError extends Error {
  constructor(
    readonly key: string,
    readonly status: string,
    readonly statusCode: number,
  ) {
    super(`${key}: device returned ${status}`);
    this.name = "RequestError";
  }
}

/** Wire status code of `HandlerError::NotFound`. */
export const NOT_FOUND_CODE = 1;

/** The device refused with `Denied` (wire code 5): a trust check failed. */
export class DeniedError extends RequestError {
  constructor(key: string) {
    super(key, "Denied", DENIED_CODE);
    this.name = "DeniedError";
    this.message = `${key}: Denied by the device. ${deniedHint(key)}`;
  }
}

/** Recovery advice for a `Denied` answer to `key`. */
export function deniedHint(key: string): string {
  const rekey = "hold BOOT ≥3 s after boot to open the 60 s re-key window";
  if (key === TRUST_KEYS.claim) return `The device is already claimed by another key — ${rekey}, then claim again.`;
  return `The device trusts a different key, or this version is not newer than the last one it accepted — ${rekey}.`;
}

/** No response arrived within the timeout, after all retries. */
export class RequestTimeout extends Error {
  constructor(
    readonly key: string,
    readonly attempts: number,
  ) {
    super(`${key}: no response after ${attempts} attempt(s)`);
    this.name = "RequestTimeout";
  }
}

interface Pending {
  resolve(payload: Uint8Array): void;
  reject(e: Error): void;
  key: string;
}

/** How a request was answered: a body, or the device's refusal. Kept as a
 * value rather than a settled promise so one pending entry can outlive
 * several attempts at the same request (see `DeviceClient.request`). */
interface Answer {
  payload?: Uint8Array;
  error?: Error;
}

export const DEFAULT_TIMEOUT_MS = 1000;

export class DeviceClient {
  private readonly decoder;
  private readonly pending = new Map<number, Pending>();
  private reader: ReadableStreamDefaultReader<Uint8Array> | null = null;
  private writer: WritableStreamDefaultWriter<Uint8Array> | null = null;
  private loop: Promise<void> | null = null;
  private writes: Promise<void> = Promise.resolve();
  private nextId = 1;
  private closed = false;

  constructor(
    private readonly streams: ByteStreams,
    private readonly proto: Protocol,
    private readonly events: ClientEvents = {},
  ) {
    this.decoder = proto.newDecoder();
  }

  /** Locks the streams and starts reading. Sends one `0x00` so the device
   * drops any partial frame left on the line. */
  start(): void {
    if (this.loop) return;
    this.reader = this.streams.readable.getReader();
    this.writer = this.streams.writable.getWriter();
    this.loop = this.readLoop(this.reader);
    void this.write(new Uint8Array([0])).catch(() => {});
  }

  private async readLoop(reader: ReadableStreamDefaultReader<Uint8Array>): Promise<void> {
    let error: unknown;
    try {
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        if (value) this.dispatch(this.decoder.push(value));
      }
    } catch (e) {
      if (!this.closed) error = e;
    }
    this.failPending(new Error("serial port closed"));
    this.events.onClosed?.(error);
  }

  private dispatch(events: LineEvent[]): void {
    for (const e of events) {
      switch (e.kind) {
        case "text":
          this.events.onText?.(e.text);
          break;
        case "invalid":
          this.events.onInvalid?.(e.reason, e.len);
          break;
        case "publish":
          this.events.onPublish?.(e.key ?? "", e.payload);
          break;
        case "response": {
          const p = this.pending.get(e.id);
          if (!p) break; // stale: an answer to a request already settled
          this.pending.delete(e.id);
          if (e.statusCode === DENIED_CODE) p.reject(new DeniedError(p.key));
          else if (e.statusCode) p.reject(new RequestError(p.key, e.status ?? "error", e.statusCode));
          else p.resolve(e.payload);
          break;
        }
        case "request":
          // Devices do not send requests to the host; ignore.
          break;
      }
    }
  }

  private failPending(err: Error): void {
    for (const p of this.pending.values()) p.reject(err);
    this.pending.clear();
  }

  private write(bytes: Uint8Array): Promise<void> {
    const w = this.writer;
    if (!w) return Promise.reject(new Error("client not started"));
    const next = this.writes.then(() => w.write(bytes));
    this.writes = next.catch(() => {});
    return next;
  }

  private allocId(): number {
    for (let i = 0; i < 255; i++) {
      const id = this.nextId;
      this.nextId = id >= 255 ? 1 : id + 1;
      if (!this.pending.has(id)) return id;
    }
    throw new Error("too many requests in flight");
  }

  /** Resolves with `answered` or with `null` at `timeoutMs`, clearing the
   * timer either way so a settled request leaves nothing pending. */
  private static race(answered: Promise<Answer>, timeoutMs: number): Promise<Answer | null> {
    let timer: ReturnType<typeof setTimeout>;
    const expired = new Promise<null>((r) => {
      timer = setTimeout(() => r(null), timeoutMs);
    });
    return Promise.race([answered, expired]).finally(() => clearTimeout(timer));
  }

  /** Sends a request and resolves with the response body.
   *
   * The *request* holds one correlation id and every attempt at it carries
   * that id, as the Rust host does (`tools/mwctl/src/link.rs`). A resend is
   * for a request that may never have arrived -- but it may equally have
   * arrived, been acted on, and had only its answer delayed past the
   * attempt's timeout. The device then refuses the second copy, and
   * refusing it is right: a signed `sys/loader/commit` is replay-protected
   * by `min_version` and a `sys/payload/bind` by the binding version. With
   * one id per attempt the delayed answer matched nothing and the refusal
   * of the duplicate was reported instead -- a trust refusal, or a
   * "CRC-32 mismatch", for an operation that had succeeded. So the pending
   * entry outlives each attempt: whichever attempt is answered first
   * settles the request. */
  async request(key: string, body: Uint8Array = new Uint8Array(), opts: RequestOptions = {}): Promise<Uint8Array> {
    const timeoutMs = opts.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    const attempts = 1 + Math.max(0, opts.retries ?? 1);
    const id = this.allocId();
    const frame = this.proto.encodeRequest(id, key, body);
    let settle: (a: Answer) => void = () => {};
    const answered = new Promise<Answer>((r) => {
      settle = r;
    });
    this.pending.set(id, {
      key,
      resolve: (payload) => settle({ payload }),
      reject: (error) => settle({ error }),
    });
    try {
      for (let i = 0; i < attempts; i++) {
        await this.write(frame);
        const a = await DeviceClient.race(answered, timeoutMs);
        if (a) {
          if (a.error) throw a.error;
          return a.payload as Uint8Array;
        }
      }
    } finally {
      this.pending.delete(id);
    }
    throw new RequestTimeout(key, attempts);
  }

  /** Publishes on `key` (fire and forget). */
  publish(key: string, payload: Uint8Array): Promise<void> {
    return this.write(this.proto.encodePublish(key, payload));
  }

  /** Requests and decodes `sys/info`. */
  async info(opts?: RequestOptions): Promise<DeviceInfo> {
    const body = await this.request(this.proto.constants.keys.info, new Uint8Array(), opts);
    const info = this.proto.decodeDeviceInfo(body);
    if (!info) throw new Error("malformed sys/info response");
    return info;
  }

  /** Reads `sys/board`; null when the firmware predates 0.6 and answers
   * NotFound. */
  async board(opts?: RequestOptions): Promise<BoardInfo | null> {
    let body: Uint8Array;
    try {
      body = await this.request(this.proto.constants.keys.board, new Uint8Array(), opts);
    } catch (e) {
      if (e instanceof RequestError && e.statusCode === NOT_FOUND_CODE) return null;
      throw e;
    }
    const board = this.proto.decodeBoardInfo(body);
    if (!board) throw new Error("malformed sys/board response");
    return board;
  }

  /** Reads `sys/manifest` (MF4); null when the firmware has none and
   * answers NotFound. */
  async manifest(opts?: RequestOptions): Promise<Manifest | null> {
    const body = await this.manifestBody(opts);
    if (!body) return null;
    const m = this.proto.decodeManifest(body);
    if (!m) throw new Error("malformed sys/manifest response");
    return m;
  }

  /** The raw `sys/manifest` body (what `checkBinding` takes); null for
   * NotFound. */
  async manifestBody(opts?: RequestOptions): Promise<Uint8Array | null> {
    try {
      return await this.request(this.proto.constants.keys.manifest, new Uint8Array(), opts);
    } catch (e) {
      if (e instanceof RequestError && e.statusCode === NOT_FOUND_CODE) return null;
      throw e;
    }
  }

  /** The node ids the board has heard (`sys/peers`, PR2); empty from
   * firmware that does not forward (NotFound). */
  async peers(opts?: RequestOptions): Promise<string[]> {
    try {
      const body = await this.request(this.proto.constants.keys.peers, new Uint8Array(), opts);
      const ids = this.proto.decodePeers(body);
      if (!ids) throw new Error("malformed sys/peers response");
      return ids;
    } catch (e) {
      if (e instanceof RequestError && e.statusCode === NOT_FOUND_CODE) return [];
      throw e;
    }
  }

  /** `node`'s raw `sys/manifest`, asked through the board (PR1,
   * `sys/peer/<node>/manifest`); null when it has none. */
  async peerManifestBody(node: string, opts?: RequestOptions): Promise<Uint8Array | null> {
    try {
      return await this.request(this.proto.peerKey(node, "manifest"), new Uint8Array(), opts);
    } catch (e) {
      if (e instanceof RequestError && e.statusCode === NOT_FOUND_CODE) return null;
      throw e;
    }
  }

  /** Installs a channel binding (`sys/payload/bind`, ABI 8): `body` is
   * `encodeBindBody(record, signature?)`. It applies at the payload's
   * next start. */
  async bind(body: Uint8Array, opts?: RequestOptions): Promise<void> {
    await this.request(this.proto.constants.keys.bind, body, opts);
  }

  /** Reads the stored binding record; null without one (NotFound). */
  async binding(opts?: RequestOptions): Promise<Uint8Array | null> {
    try {
      return await this.request(this.proto.constants.keys.binding, new Uint8Array(), opts);
    } catch (e) {
      if (e instanceof RequestError && e.statusCode === NOT_FOUND_CODE) return null;
      throw e;
    }
  }

  /** Reads `sys/trust/info`; null when the firmware predates trust and
   * answers NotFound (it accepts unsigned payloads only). */
  async trustInfo(opts?: RequestOptions): Promise<TrustInfo | null> {
    try {
      return parseTrustInfo(await this.request(TRUST_KEYS.info, new Uint8Array(), opts));
    } catch (e) {
      if (e instanceof RequestError && e.statusCode === NOT_FOUND_CODE) return null;
      throw e;
    }
  }

  /** `sys/trust/claim`: pins `publicKey` (raw 32 bytes). Rejects with
   * `DeniedError` unless the device is unclaimed or its re-key window is
   * open. */
  async trustClaim(publicKey: Uint8Array, opts?: RequestOptions): Promise<void> {
    await this.request(TRUST_KEYS.claim, claimBody(publicKey), opts);
  }

  /** `sys/payload/start`. */
  async startPayload(opts?: RequestOptions): Promise<void> {
    await this.request(this.proto.constants.keys.start, new Uint8Array(), opts);
  }

  /** `sys/payload/stop`. */
  async stopPayload(opts?: RequestOptions): Promise<void> {
    await this.request(this.proto.constants.keys.stop, new Uint8Array(), opts);
  }

  /** Stops reading, fails pending requests and releases both stream locks,
   * leaving the streams usable by the next owner (or the port closable). */
  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    await this.writes;
    try {
      await this.reader?.cancel();
    } catch {
      /* already errored */
    }
    await this.loop;
    this.reader?.releaseLock();
    this.writer?.releaseLock();
    this.reader = null;
    this.writer = null;
  }
}
