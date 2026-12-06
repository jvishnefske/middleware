/**
 * The browser deploy API, as a library.
 *
 * Everything here already existed as parts of the Device tab; this module
 * is the *published* surface over them, so another page can sign and
 * upload a payload over Web Serial without re-implementing any of the
 * protocol. It exists because `aluda-app` (an egui/wasm app in a
 * different repository) needs exactly this and must not fork it: the
 * deploy sequence a tool tests has to be the deploy sequence an operator
 * runs.
 *
 * What is published, and nothing more:
 *
 *   capabilities()  -- what this browser can do
 *   deploy(opts)    -- open a port, sign, upload, start, confirm
 *
 * Every byte layout still comes from the Rust `protocol-wasm` module
 * (`proto.uploadPlan`, `proto.bindingMessage`, `proto.encodeBindBody`)
 * and every trust decision from `trust/wire.ts` `planUpload`, so this
 * file composes the protocol rather than restating it. The one thing it
 * adds is the *raw-record* binding install: `device/binding.ts`
 * `installBinding` takes a `BindingRecord` built in the page, and a
 * caller like aluda arrives with an already-encoded record it signed its
 * image's digest into. The trust plan, the message and the body encoding
 * are the same calls `installBinding` makes.
 */

import { DeviceClient, type ByteStreams } from "../device/client";
import { type SigningKey, trustedUpload } from "../device/upload";
import type { Protocol } from "../protocol/wasm";
import { loadProtocol } from "../protocol/wasm";
import { createSigningKey, signMessage } from "../trust/crypto";
import {
  type KeyStorage,
  indexedDbStorage,
  storedKey,
} from "../trust/keyStore";
import { planUpload } from "../trust/wire";

/** The default serial speed; the loader does not care, the board does. */
const BAUD = 115_200;

/**
 * What this browser can do. Web Serial and JSPI are Chrome and Edge
 * desktop only -- neither Safari nor Firefox nor iOS has either, and
 * saying so is more useful than failing at the port chooser.
 */
export interface Capabilities {
  webSerial: boolean;
  jspi: boolean;
  secureContext: boolean;
}

/** Probes this browser. Pure, and safe to call before anything else. */
export function capabilities(win: typeof globalThis = globalThis): Capabilities {
  const nav = (win as { navigator?: { serial?: unknown } }).navigator;
  const wasm = (win as { WebAssembly?: Record<string, unknown> }).WebAssembly;
  return {
    webSerial: typeof nav?.serial === "object" && nav.serial !== null,
    jspi: typeof wasm?.Suspending === "function" && typeof wasm?.promising === "function",
    secureContext: Boolean((win as { isSecureContext?: boolean }).isSecureContext),
  };
}

/** A progress or outcome record, delivered in order. */
export type DeployEvent =
  | { kind: "progress"; done: number; total: number }
  | { kind: "note"; text: string };

/** The part of a `SerialPort` a deploy needs. */
export interface PortLike {
  readonly readable: ReadableStream<Uint8Array> | null;
  readonly writable: WritableStream<Uint8Array> | null;
  open?(options: { baudRate: number }): Promise<void>;
  close?(): Promise<void>;
}

export interface DeployOptions {
  /** The payload image to install. */
  image: Uint8Array;
  /** The encoded binding record for it (channel -> key), or none. */
  binding?: Uint8Array;
  /** Progress and notes. */
  onEvent?(event: DeployEvent): void;
  /** Injected in tests; otherwise `navigator.serial.requestPort()`. */
  port?: PortLike;
  /** Injected in tests; otherwise the fetched `protocol-wasm` module. */
  protocol?: Protocol;
  /** Injected in tests; otherwise IndexedDB. */
  storage?: KeyStorage;
  /**
   * Passphrase for the encrypted backup of a *newly created* key. A key
   * already in the store is used as it is and this is ignored.
   */
  passphrase?: string;
  /** The signing algorithm for a newly created key. */
  algorithm?: "ed25519" | "p256";
  /** Wall clock for the commit version. */
  now?(): number;
  /** Start the payload after a successful commit (default true). */
  start?: boolean;
}

export interface DeployOutcome {
  /** The commit version the device now records as its minimum. */
  version: number | null;
  /** Fingerprint of the key that signed, as the trust panel shows it. */
  fingerprint: string;
  /** The device's node id, if it reports one. */
  nodeId: string | null;
  /** Whether the version had to be bumped past the device's minimum. */
  bumped: boolean;
  /** Whether the commit was signed; an unclaimed device takes unsigned. */
  signed: boolean;
  /** The digest the device reports for what it is now bound to, if any. */
  boundDigest: string | null;
}

export class DeployError extends Error {
  constructor(message: string, readonly cause?: unknown) {
    super(message);
    this.name = "DeployError";
  }
}

/**
 * The page's signing key: whatever is in the store, or a new one.
 *
 * A created key is generated extractable *inside* `createSigningKey`
 * only, so that an encrypted backup can be made, and what comes back —
 * and what is stored — is a non-extractable re-import. `storedKey`
 * refuses to store anything else. Without a passphrase no key is
 * created, because a key with no backup is one reinstall away from a
 * trip to the board with the BOOT button held.
 */
async function keyFor(
  storage: KeyStorage,
  passphrase: string | undefined,
  algorithm: "ed25519" | "p256",
): Promise<SigningKey & { fingerprint: string }> {
  const existing = await storage.load();
  if (existing) {
    return {
      privateKey: existing.privateKey,
      publicKey: existing.publicKey,
      fingerprint: existing.fingerprint,
    };
  }
  if (!passphrase) {
    throw new DeployError(
      "this browser holds no signing key: pass a passphrase so one can be " +
        "created and backed up, or restore a backup first",
    );
  }
  const made = await createSigningKey(passphrase, { algorithm });
  const record = await storedKey(made.privateKey, made.publicKey, made.backup);
  await storage.save(record);
  return {
    privateKey: record.privateKey,
    publicKey: record.publicKey,
    fingerprint: record.fingerprint,
  };
}

/**
 * Installs an already-encoded binding record, signed when the device is
 * claimed by this key.
 *
 * The caller encoded the record (it carries the image digest it chose),
 * so this cannot go through `installBinding`, which builds one. What it
 * does go through is the same three things `installBinding` does: the
 * `planUpload` decision, `proto.bindingMessage` for the 90-byte message,
 * and `proto.encodeBindBody` for the body -- both of those are the Rust
 * implementation, reached through wasm.
 */
async function installEncodedBinding(
  client: DeviceClient,
  proto: Protocol,
  record: Uint8Array,
  key: SigningKey,
  nodeId: string | null,
  now: number,
): Promise<void> {
  const plan = planUpload(await client.trustInfo(), key.publicKey, now);
  if (plan.kind === "refuse") {
    throw new DeployError(`the device refuses this key: ${plan.reason}`);
  }
  if (plan.kind === "unsigned") {
    await client.bind(proto.encodeBindBody(record));
    return;
  }
  if (!nodeId) {
    throw new DeployError("the device reports no node id to sign the binding for");
  }
  const message = proto.bindingMessage(record, nodeId);
  const signature = await signMessage(key.privateKey, message);
  await client.bind(proto.encodeBindBody(record, signature));
}

function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

/**
 * Signs `opts.image` with the page's key and uploads it over Web Serial.
 *
 * The sequence is the Device tab's: read the device's trust state,
 * decide signed or unsigned with `planUpload`, install the binding, then
 * `trustedUpload` for begin/chunk/commit (and `start`). Nothing is sent
 * before the trust decision is made, so a device claimed by a different
 * key is refused with no bytes on the wire.
 */
export async function deploy(opts: DeployOptions): Promise<DeployOutcome> {
  const emit = (event: DeployEvent) => opts.onEvent?.(event);
  const proto = opts.protocol ?? (await loadProtocol());
  const now = (opts.now ?? Date.now)();

  let port = opts.port;
  if (!port) {
    const serial = (navigator as unknown as { serial?: { requestPort(): Promise<PortLike> } })
      .serial;
    if (!serial) {
      throw new DeployError(
        "this browser has no Web Serial: use Chrome or Edge on the desktop",
      );
    }
    port = await serial.requestPort();
    emit({ kind: "note", text: "opening the port" });
    await port.open?.({ baudRate: BAUD });
  }
  if (!port.readable || !port.writable) {
    throw new DeployError("the serial port has no readable/writable stream");
  }
  const streams: ByteStreams = { readable: port.readable, writable: port.writable };

  const client = new DeviceClient(streams, proto);
  client.start();
  try {
    const key = await keyFor(opts.storage ?? indexedDbStorage(), opts.passphrase, opts.algorithm ?? "p256");
    emit({ kind: "note", text: `signing key ${key.fingerprint}` });

    const info = await client.info();
    const nodeId = info.node ?? null;

    if (opts.binding) {
      await installEncodedBinding(client, proto, opts.binding, key, nodeId, now);
      emit({ kind: "note", text: "binding installed" });
    }

    const plan = await trustedUpload(client, proto, opts.image, key, {
      start: opts.start ?? true,
      now: () => now,
      onProgress: (done, total) => emit({ kind: "progress", done, total }),
    });

    const bound = await client.binding();
    return {
      version: plan.kind === "signed" ? plan.version : null,
      fingerprint: key.fingerprint,
      nodeId,
      bumped: plan.kind === "signed" ? plan.bumped : false,
      signed: plan.kind === "signed",
      boundDigest: bound ? hex(bound) : null,
    };
  } finally {
    // Awaited, so the streams are really released before this returns --
    // `DeviceClient.start()` locks them, and a caller that deploys twice
    // over one port would otherwise find them still locked. `allSettled`
    // because a failure while closing must not replace the failure that
    // brought us here, and `port.close` is optional.
    await Promise.allSettled([client.close(), port.close?.()]);
  }
}
