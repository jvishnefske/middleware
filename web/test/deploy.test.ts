/**
 * The published browser deploy API (`src/deploy/index.ts`), driven end
 * to end against the in-memory device.
 *
 * This is the surface another page uses instead of forking the Device
 * tab -- `aluda-app` generates a payload image in the browser and calls
 * `deploy()` to sign and upload it. So what matters here is the whole
 * sequence, with nothing stubbed between the caller and the real Rust
 * loader: generate a key, install the binding, sign the commit, upload,
 * start, and confirm the device is bound to the digest that was signed.
 */
import { readFileSync } from "node:fs";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { type DeployEvent, capabilities, deploy, DeployError } from "../src/deploy";
import { compileWat } from "../src/editor/compile";
import { memoryStorage, storedKey } from "../src/trust/keyStore";
import {
  createSigningKey,
  exportPublicKey,
  generateKeyPair,
  sha256,
} from "../src/trust/crypto";
import { parseCommitBody, toHex } from "../src/trust/wire";
import type { ChannelDecl } from "../src/protocol/wasm";
import { ManualClock } from "./clock";
import { FakeDevice, type FakeDeviceScript, FakeTrust, protocol, serialPair } from "./fakeDevice";

const proto = protocol();
const NODE = "0a1b2c3d4e5f6071";
const NOW_MS = 1_761_500_000_000;
const NOW_S = NOW_MS / 1000;

/**
 * A *real* payload image, not filler: with `runs` the fake board
 * instantiates what it was sent, so a test that asserts the payload
 * started has to send something a wasm host will load. The fixture
 * declares one output channel, which is also what makes the binding
 * install meaningful.
 */
const DECLS: ChannelDecl[] = [
  {
    name: "level",
    dir: "out",
    kind: "bytes",
    sensor: null,
    formats: 0,
    channels: 0,
    rateMin: 0,
    rateMax: 0xffffffff,
    required: false,
  },
];

let image: Uint8Array;
let binding: Uint8Array;

beforeAll(async () => {
  const r = await compileWat(
    readFileSync(new URL("./fixtures/level_channels.wat", import.meta.url), "utf8"),
  );
  if (!r.ok) throw new Error(r.errors);
  image = proto.withChannels(r.wasm, proto.encodeChannels(DECLS));
  // The encoded record a caller like aluda arrives with: it already
  // carries the digest of the image it is for.
  binding = proto.encodeBinding({
    imageSha256: await sha256(image),
    version: 1,
    entries: [{ name: "level", target: { kind: "key", key: "lab/level" } }],
  });
});

const open: { device: FakeDevice }[] = [];
afterEach(() => {
  for (const o of open.splice(0)) o.device.close();
});

/**
 * The host end of a virtual cable as a `PortLike`, plus the device on the
 * other end. `deploy()` is handed the port, exactly as the browser hands
 * it a `SerialPort`.
 */
function rig(trust?: FakeTrust, script: Partial<FakeDeviceScript> = {}) {
  const { host, device: devSide } = serialPair();
  const device = FakeDevice.start(proto, devSide, {
    ...script,
    trust,
    // `runs` makes the fake instantiate what it is sent, which is why
    // the image above is a real compiled payload; it is also where
    // `sys/info`'s node id comes from, and a signed binding needs one.
    runs: { clock: new ManualClock(), node: NODE },
  });
  open.push({ device });
  return { port: host, device };
}

describe("capabilities", () => {
  it("reports what a browser without Web Serial cannot do", () => {
    const caps = capabilities({} as typeof globalThis);
    expect(caps).toEqual({ webSerial: false, jspi: false, secureContext: false });
  });

  it("reports Web Serial, JSPI and a secure context when they are there", () => {
    const win = {
      navigator: { serial: {} },
      WebAssembly: { Suspending: () => {}, promising: () => {} },
      isSecureContext: true,
    } as unknown as typeof globalThis;
    expect(capabilities(win)).toEqual({
      webSerial: true,
      jspi: true,
      secureContext: true,
    });
  });
});

describe("deploy", () => {
  /**
   * A commit whose answer is merely *late*, which is the failure a remote
   * node makes likely: the device installs the image and advances
   * `min_version`, and only the reply misses the attempt's deadline. The
   * resend is then a replay, and `FakeTrust.checkCommit` refuses it just
   * as `middleware::loader::trust::TrustState::accept_commit` does. The
   * deploy must be reported as the success it was, not as that refusal.
   *
   * `DeviceClient` holds one correlation id per request for exactly this
   * reason (`src/device/client.ts`), and `tools/mwctl/src/link.rs` does
   * the same on the Rust side. `lateReply` holds the answer back until
   * the resend is answered rather than sleeping, so this needs no timer
   * and cannot flake under load.
   */
  it("reports a deploy whose commit answered late as the success it was", async () => {
    const trust = new FakeTrust();
    const made = await createSigningKey("a long enough passphrase", { algorithm: "p256" });
    trust.key = made.publicKey;
    // One-shot: hold the *first* commit's answer, so the resend's own
    // answer is what releases it (in that order, as a byte stream must).
    let heldCommit = false;
    const { port, device } = rig(trust, {
      lateReply: (r) => {
        if (r.key !== proto.constants.keys.commit || heldCommit) return false;
        heldCommit = true;
        return true;
      },
    });
    const storage = memoryStorage();
    await storage.save(await storedKey(made.privateKey, made.publicKey, made.backup));

    const outcome = await deploy({
      image,
      binding,
      port,
      protocol: proto,
      storage,
      now: () => NOW_MS,
    });

    expect(outcome.signed).toBe(true);
    expect(device.activated).toEqual({ len: image.length, crc: proto.crc32(image) });
    expect(trust.minVersion).toBe(NOW_S);
    // The commit really was sent twice, and the second was refused.
    const commits = device.received.filter((r) => r.key === proto.constants.keys.commit);
    expect(commits).toHaveLength(2);
    expect(commits[1].id).toBe(commits[0].id);
  });

  it("creates a P-256 key, signs the commit, and the device accepts and starts it", async () => {
    const trust = new FakeTrust();
    const { port, device } = rig(trust);
    const storage = memoryStorage();
    const events: DeployEvent[] = [];

    const made = await createSigningKey("a long enough passphrase", { algorithm: "p256" });
    await storage.save(await storedKey(made.privateKey, made.publicKey, made.backup));
    expect(made.publicKey).toHaveLength(33);
    // A device already pinned to this key. Claiming over a second client
    // is not an option: `DeviceClient.start()` locks the cable's streams,
    // and one deploy owns them for its duration.
    trust.key = made.publicKey;

    const outcome = await deploy({
      image,
      binding,
      port,
      protocol: proto,
      storage,
      now: () => NOW_MS,
      onEvent: (e) => events.push(e),
    });

    expect(outcome.signed).toBe(true);
    expect(outcome.version).toBe(NOW_S);
    expect(outcome.bumped).toBe(false);
    expect(outcome.nodeId).toBe(NODE);
    expect(outcome.fingerprint).toMatch(/^[0-9a-f]{16}$/);

    // The device did the loader's work, not a stub: it erased, wrote
    // every byte, activated with the right length and CRC, and started.
    expect(device.image).toHaveLength(image.length);
    expect(Uint8Array.from(device.image)).toEqual(image);
    expect(device.activated).toEqual({ len: image.length, crc: proto.crc32(image) });
    expect(device.started).toBe(true);

    // The commit it accepted carried a 64-byte signature at this version,
    // and the device's replay floor moved to it.
    const commits = device.received.filter((r) => r.key === proto.constants.keys.commit);
    expect(commits).toHaveLength(1);
    const body = parseCommitBody(commits[0].body);
    expect(body?.version).toBe(NOW_S);
    expect(body?.signature).toHaveLength(64);
    expect(trust.minVersion).toBe(NOW_S);

    // The binding was installed before the image, so a started payload
    // has its channels.
    expect(device.boundRecord).not.toBeNull();
    expect(outcome.boundDigest).not.toBeNull();

    // Progress was reported from 0 to the whole image.
    const progress = events.filter((e) => e.kind === "progress");
    expect(progress[0]).toEqual({ kind: "progress", done: 0, total: image.length });
    expect(progress.at(-1)).toEqual({
      kind: "progress",
      done: image.length,
      total: image.length,
    });
    // And the key's fingerprint was announced before anything was signed.
    expect(events.some((e) => e.kind === "note" && e.text.includes(outcome.fingerprint))).toBe(
      true,
    );
  });

  it("uploads unsigned to an unclaimed device and says so", async () => {
    const trust = new FakeTrust();
    const { port, device } = rig(trust);
    const storage = memoryStorage();
    const outcome = await deploy({
      image,
      port,
      protocol: proto,
      storage,
      passphrase: "a long enough passphrase",
      now: () => NOW_MS,
    });
    expect(outcome.signed).toBe(false);
    expect(outcome.version).toBeNull();
    expect(device.started).toBe(true);
    const commits = device.received.filter((r) => r.key === proto.constants.keys.commit);
    expect(parseCommitBody(commits[0].body)).toBeNull();
  });

  it("refuses a device claimed by another key, before any byte of the image", async () => {
    const trust = new FakeTrust();
    const stranger = await generateKeyPair(false, "p256");
    trust.key = await exportPublicKey(stranger.publicKey);
    const { port, device } = rig(trust);
    const storage = memoryStorage();
    const made = await createSigningKey("a long enough passphrase", { algorithm: "p256" });
    await storage.save(await storedKey(made.privateKey, made.publicKey, made.backup));

    await expect(
      deploy({
        image,
        binding,
        port,
        protocol: proto,
        storage,
        now: () => NOW_MS,
      }),
    ).rejects.toThrow();
    expect(device.received.some((r) => r.key === proto.constants.keys.begin)).toBe(false);
    expect(device.image).toHaveLength(0);
  });

  it("will not create a key with no passphrase, because a key with no backup is a trip to the board", async () => {
    const { port } = rig(new FakeTrust());
    await expect(
      deploy({ image, port, protocol: proto, storage: memoryStorage(), now: () => NOW_MS }),
    ).rejects.toThrow(DeployError);
  });

  it("reports a browser with no Web Serial rather than failing obscurely", async () => {
    await expect(
      deploy({ image, protocol: proto, storage: memoryStorage(), now: () => NOW_MS }),
    ).rejects.toThrow(/no Web Serial/);
  });

  it("reuses a key already in the store rather than making a second one", async () => {
    const trust = new FakeTrust();
    const storage = memoryStorage();
    const made = await createSigningKey("a long enough passphrase", { algorithm: "p256" });
    const record = await storedKey(made.privateKey, made.publicKey, made.backup);
    await storage.save(record);

    trust.key = made.publicKey;
    const { port } = rig(trust);

    const outcome = await deploy({
      image,
      port,
      protocol: proto,
      storage,
      passphrase: "a different passphrase entirely",
      now: () => NOW_MS,
    });
    expect(outcome.fingerprint).toBe(record.fingerprint);
    expect(toHex(storage.current?.publicKey ?? new Uint8Array())).toBe(
      toHex(made.publicKey),
    );
  });
});
