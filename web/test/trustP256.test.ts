// U13: ECDSA P-256 as a *signing* algorithm in the browser, not only a
// verifying one. A non-extractable P-256 key generated in the page, the
// compressed point the device pins, a commit a P-256-pinned device accepts
// (through a real `DeviceClient` over `serialPair()`, as the Ed25519 flows
// in trustUpload.test.ts), a signed channel binding, and the encrypted
// backup of such a key.
//
// ECDSA is randomised, so nothing here can be pinned to a fixed signature
// the way trust.test.ts pins the Ed25519 golden vector: every signature is
// checked by verifying it, and the fixed P-256 vector in
// trust-vector-p256.json covers the bytes.

import { afterEach, describe, expect, it } from "vitest";
import { installBinding, setTarget } from "../src/device/binding";
import { DeviceClient } from "../src/device/client";
import { type SigningKey, TrustRefusal, UploadError, trustedUpload, uploadPayload } from "../src/device/upload";
import {
  type KeyAlgorithm,
  compressP256,
  createSigningKey,
  decompressP256,
  exportP256Point,
  exportPublicKey,
  fingerprint,
  generateKeyPair,
  importPrivateKey,
  keyAlgorithm,
  parseBackupText,
  pkcs8Algorithm,
  restoreBackup,
  signImage,
  signMessage,
  verifySignature,
} from "../src/trust/crypto";
import { isStoredKey, memoryStorage, storedKey } from "../src/trust/keyStore";
import {
  MESSAGE_TAG,
  P256_KEY_LEN,
  SIGNATURE_LEN,
  chooseVersion,
  keyKind,
  parseCommitBody,
  toHex,
} from "../src/trust/wire";
import { ManualClock } from "./clock";
import { FakeDevice, type FakeDeviceScript, FakeTrust, protocol, serialPair } from "./fakeDevice";

const proto = protocol();
const image = Uint8Array.from({ length: 1500 }, (_, i) => (i * 31 + 7) & 0xff);
const image2 = Uint8Array.from({ length: 700 }, (_, i) => (i * 13 + 1) & 0xff);
const NOW_MS = 1_761_500_000_000;
const NOW_S = NOW_MS / 1000;
const NODE = "0011223344556677";
const SHA = new Uint8Array(32).fill(7);
const PASS = "correct horse battery";

let open: { client: DeviceClient; device: FakeDevice }[] = [];

function rig(trust?: FakeTrust, script: FakeDeviceScript = {}) {
  const { host, device: devSide } = serialPair();
  const client = new DeviceClient(host, proto);
  const device = FakeDevice.start(proto, devSide, { ...script, trust });
  client.start();
  open.push({ client, device });
  return { client, device };
}

afterEach(async () => {
  for (const r of open) {
    await r.client.close();
    await r.device.close();
  }
  open = [];
});

async function newKey(alg: KeyAlgorithm = "p256"): Promise<SigningKey> {
  const pair = await generateKeyPair(false, alg);
  return { privateKey: pair.privateKey, publicKey: await exportPublicKey(pair.publicKey) };
}

const commits = (d: FakeDevice) => d.received.filter((r) => r.key === proto.constants.keys.commit);
const binds = (d: FakeDevice) => d.received.filter((r) => r.key === proto.constants.keys.bind);

describe("P-256 keys generated in the page", () => {
  it("generates a non-extractable key whose pinned form is the compressed point", async () => {
    const pair = await generateKeyPair(false, "p256");
    expect(pair.privateKey.extractable).toBe(false);
    expect(pair.privateKey.algorithm).toEqual({ name: "ECDSA", namedCurve: "P-256" });
    expect(keyAlgorithm(pair.privateKey)).toBe("p256");
    expect(keyAlgorithm(pair.publicKey)).toBe("p256");
    expect(pair.privateKey.usages).toEqual(["sign"]);
    expect(pair.publicKey.usages).toEqual(["verify"]);
    // Sealed: the page can sign but cannot read the private bytes out.
    await expect(crypto.subtle.exportKey("pkcs8", pair.privateKey)).rejects.toThrow();

    const pub = await exportPublicKey(pair.publicKey);
    expect(P256_KEY_LEN).toBe(33);
    expect(pub).toHaveLength(P256_KEY_LEN);
    expect([2, 3]).toContain(pub[0]);
    expect(keyKind(pub)).toBe("p256");
    // The pinned form is the uncompressed point with y replaced by its parity.
    const point = await exportP256Point(pair.publicKey);
    expect(point).toHaveLength(65);
    expect(point[0]).toBe(4);
    expect(toHex(point.subarray(1, 33))).toBe(toHex(pub.subarray(1)));
    expect(compressP256(point)).toEqual(pub);
    expect(decompressP256(pub)).toEqual(point);
    expect(await fingerprint(pub)).toMatch(/^[0-9a-f]{16}$/);
  });

  it("still defaults to Ed25519, and refuses keys of other algorithms", async () => {
    const ed = await generateKeyPair(false);
    expect(keyAlgorithm(ed.privateKey)).toBe("ed25519");
    expect(await exportPublicKey(ed.publicKey)).toHaveLength(32);
    expect(await exportP256Point(ed.publicKey).catch((e: Error) => e.message)).toMatch(/not a P-256 key \(ed25519\)/);

    // A curve the device does not pin, and a key that cannot sign at all:
    // named, not silently treated as one of ours.
    const p384 = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-384" }, false, ["sign", "verify"]);
    expect(() => keyAlgorithm(p384.privateKey)).toThrow(/not a payload signing key: ECDSA \(P-384\)/);
    const aes = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, ["encrypt"]);
    expect(() => keyAlgorithm(aes)).toThrow(/not a payload signing key: AES-GCM/);
    await expect(signMessage(aes, new Uint8Array(54))).rejects.toThrow(/not a payload signing key/);
  });

  it("reads a key's algorithm out of its own PKCS#8", async () => {
    const edDer = new Uint8Array(await crypto.subtle.exportKey("pkcs8", (await generateKeyPair(true)).privateKey));
    const pDer = new Uint8Array(await crypto.subtle.exportKey("pkcs8", (await generateKeyPair(true, "p256")).privateKey));
    expect(pkcs8Algorithm(edDer)).toBe("ed25519");
    expect(pkcs8Algorithm(pDer)).toBe("p256");
    expect(keyAlgorithm(await importPrivateKey(edDer, false))).toBe("ed25519");
    expect(keyAlgorithm(await importPrivateKey(pDer, false))).toBe("p256");

    // id-ecPublicKey alone is not enough: the curve parameter decides.
    const p384 = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-384" }, true, ["sign", "verify"]);
    const p384Der = new Uint8Array(await crypto.subtle.exportKey("pkcs8", p384.privateKey));
    expect(pkcs8Algorithm(p384Der)).toBeNull();
    await expect(importPrivateKey(p384Der, false)).rejects.toThrow(/not an Ed25519 or ECDSA P-256 private key/);
    expect(pkcs8Algorithm(new Uint8Array())).toBeNull();
    expect(pkcs8Algorithm(Uint8Array.of(0x30, 0x80))).toBeNull();
    expect(pkcs8Algorithm(edDer.subarray(0, 8))).toBeNull();
  });
});

describe("P-256 payload signatures", () => {
  it("signs the 54-byte payload message so the pinned key verifies it", async () => {
    const pair = await generateKeyPair(false, "p256");
    const pub = await exportPublicKey(pair.publicKey);
    const signed = await signImage(pair.privateKey, image, 7);
    expect(signed.message).toHaveLength(54);
    expect(MESSAGE_TAG).toBe("mw-payload-v1\0");
    expect(new TextDecoder().decode(signed.message.subarray(0, 14))).toBe(MESSAGE_TAG);
    expect(signed.signature).toHaveLength(SIGNATURE_LEN);
    expect(SIGNATURE_LEN).toBe(64);
    expect(signed.body).toHaveLength(68);
    expect(parseCommitBody(signed.body)).toEqual({ version: 7, signature: signed.signature });
    expect(await verifySignature(pub, signed.message, signed.signature)).toBe(true);

    // ECDSA is randomised: signing again gives other bytes that also verify.
    const again = await signImage(pair.privateKey, image, 7);
    expect(toHex(again.message)).toBe(toHex(signed.message));
    expect(toHex(again.signature)).not.toBe(toHex(signed.signature));
    expect(await verifySignature(pub, again.message, again.signature)).toBe(true);

    // A flipped byte, a shifted message and another P-256 key all fail.
    const bad = signed.signature.slice();
    bad[0] ^= 1;
    expect(await verifySignature(pub, signed.message, bad)).toBe(false);
    expect(await verifySignature(pub, signed.message.subarray(1), signed.signature)).toBe(false);
    const other = await generateKeyPair(false, "p256");
    expect(await verifySignature(await exportPublicKey(other.publicKey), signed.message, signed.signature)).toBe(false);

    // `signImage` signs through `signMessage`: the same key, the same message.
    const direct = await signMessage(pair.privateKey, signed.message);
    expect(direct).toHaveLength(SIGNATURE_LEN);
    expect(await verifySignature(pub, signed.message, direct)).toBe(true);
  });
});

describe("P-256 signed uploads", () => {
  it("signs the commit for a device that pins this key, and the device accepts it", async () => {
    const trust = new FakeTrust();
    const { client, device } = rig(trust);
    const k = await newKey();
    expect(k.publicKey).toHaveLength(33);
    await client.trustClaim(k.publicKey);
    expect(await client.trustInfo()).toEqual({ state: "claimed", minVersion: 0, key: k.publicKey });

    const r = await trustedUpload(client, proto, image, k, { now: () => NOW_MS, start: true });
    expect(r).toEqual({ kind: "signed", version: NOW_S, bumped: false });
    const sent = commits(device)[0].body;
    expect(sent).toHaveLength(68);
    const body = parseCommitBody(sent);
    expect(body?.version).toBe(NOW_S);
    expect(body?.signature).toHaveLength(64);
    expect(device.activated).toEqual({ len: image.length, crc: proto.crc32(image) });
    expect(device.started).toBe(true);
    expect(trust.minVersion).toBe(NOW_S);
  });

  it("a commit signed by another P-256 key is Denied and the old image stays active", async () => {
    const trust = new FakeTrust();
    const { client, device } = rig(trust);
    const mine = await newKey();
    const other = await newKey();
    await client.trustClaim(mine.publicKey);
    await trustedUpload(client, proto, image, mine, { now: () => NOW_MS });

    const err = await uploadPayload(client, proto, image2, {
      signing: { privateKey: other.privateKey, version: NOW_S + 10 },
    }).catch((e) => e);
    expect(err).toBeInstanceOf(UploadError);
    expect(err.key).toBe("sys/loader/commit");
    expect(err.status).toBe("Denied");
    expect(device.activated).toEqual({ len: image.length, crc: proto.crc32(image) });

    // `trustedUpload` refuses before sending anything, for another P-256 key
    // and for an Ed25519 one: the kinds never stand in for each other.
    const before = device.received.length;
    const refusedP256 = await trustedUpload(client, proto, image2, other).catch((e) => e);
    expect(refusedP256).toBeInstanceOf(TrustRefusal);
    expect(refusedP256.reason).toBe("different-key");
    const refusedEd = await trustedUpload(client, proto, image2, await newKey("ed25519")).catch((e) => e);
    expect(refusedEd).toBeInstanceOf(TrustRefusal);
    expect(refusedEd.reason).toBe("different-key");
    expect(device.received.slice(before).map((r) => r.key)).toEqual(["sys/trust/info", "sys/trust/info"]);
    expect(device.activated).toEqual({ len: image.length, crc: proto.crc32(image) });
  });

  it("a replayed version is Denied; a clock behind the device bumps past min_version", async () => {
    const trust = new FakeTrust();
    const { client, device } = rig(trust);
    const k = await newKey();
    await client.trustClaim(k.publicKey);
    await trustedUpload(client, proto, image, k, { now: () => NOW_MS });
    expect(trust.minVersion).toBe(NOW_S);

    // A fresh signature over the same version is still a replay: the device
    // compares versions, not signature bytes (and ECDSA's are new each time).
    const replay = await uploadPayload(client, proto, image2, {
      signing: { privateKey: k.privateKey, version: NOW_S },
    }).catch((e) => e);
    expect(replay).toBeInstanceOf(UploadError);
    expect(replay.status).toBe("Denied");
    expect(device.activated?.crc).toBe(proto.crc32(image));

    expect(chooseVersion(NOW_MS - 3_600_000, NOW_S)).toEqual({ version: NOW_S + 1, bumped: true });
    const r = await trustedUpload(client, proto, image2, k, { now: () => NOW_MS - 3_600_000 });
    expect(r).toEqual({ kind: "signed", version: NOW_S + 1, bumped: true });
    expect(device.activated).toEqual({ len: image2.length, crc: proto.crc32(image2) });
    expect(trust.minVersion).toBe(NOW_S + 1);
  });

  it("claims a device with a P-256 key and denies a second claim", async () => {
    const trust = new FakeTrust();
    const { client, device } = rig(trust);
    const k = await newKey();
    expect(await client.trustInfo()).toEqual({ state: "unclaimed", minVersion: 0, key: null });
    await client.trustClaim(k.publicKey);
    expect(trust.key).toEqual(k.publicKey);
    // A key that is neither kind is an InvalidRequest, not a claim.
    expect(trust.claim(k.publicKey.subarray(0, 31))).toBe(2);
    expect(trust.claim(Uint8Array.from([4, ...k.publicKey.subarray(1)]))).toBe(2);
    expect(trust.key).toEqual(k.publicKey);
    expect(device.received.map((r) => r.key)).toEqual(["sys/trust/info", "sys/trust/claim"]);
  });
});

describe("P-256 signed bindings", () => {
  it("signs a binding with a P-256 key and the board stores it", async () => {
    const trust = new FakeTrust();
    const { client, device } = rig(trust, { runs: { clock: new ManualClock(), node: NODE } });
    const k = await newKey();
    await client.trustClaim(k.publicKey);
    const record = setTarget({ imageSha256: SHA, version: 0, entries: [] }, "level", { kind: "key", key: "lab/level" });

    const r = await installBinding(client, proto, record, k, { now: () => NOW_MS });
    expect(r).toEqual({ kind: "signed", version: NOW_S });
    const bytes = proto.encodeBinding({ ...record, version: NOW_S });
    expect(binds(device)).toHaveLength(1);
    // The body is the record then `[version u32 LE][signature 64]`.
    const sentBody = binds(device)[0].body;
    expect(sentBody).toHaveLength(bytes.length + 68);
    expect(toHex(sentBody.subarray(0, bytes.length))).toBe(toHex(bytes));
    const signature = sentBody.subarray(bytes.length + 4);
    expect(signature).toHaveLength(64);
    expect(await verifySignature(k.publicKey, proto.bindingMessage(bytes, NODE), signature)).toBe(true);
    expect(proto.decodeBinding((await client.binding())!)).toEqual({ ...record, version: NOW_S });
  });
});

describe("P-256 key backup", () => {
  it("backs up a P-256 key as ECDSA-P256 and restores it", async () => {
    const created = await createSigningKey(PASS, { algorithm: "p256" });
    expect(created.privateKey.extractable).toBe(false);
    expect(keyAlgorithm(created.privateKey)).toBe("p256");
    expect(created.publicKey).toHaveLength(33);
    expect(created.backup).toMatchObject({ format: "middleware-signing-key", version: 1, algorithm: "ECDSA-P256" });
    expect(created.backup.public_key).toBe(toHex(created.publicKey));
    expect(created.backup.public_key).toHaveLength(66);
    expect(created.backup.fingerprint).toBe(await fingerprint(created.publicKey));

    const restored = await restoreBackup(parseBackupText(JSON.stringify(created.backup)), PASS);
    expect(restored.privateKey.extractable).toBe(false);
    expect(keyAlgorithm(restored.privateKey)).toBe("p256");
    expect(restored.publicKey).toEqual(created.publicKey);
    // The restored key signs for the same identity.
    const s = await signImage(restored.privateKey, image, 42);
    expect(await verifySignature(created.publicKey, s.message, s.signature)).toBe(true);
    await expect(restoreBackup(created.backup, "not the passphrase")).rejects.toThrow(/wrong passphrase/);
  });

  it("refuses a file whose algorithm tag and public key disagree", async () => {
    const created = await createSigningKey(PASS, { algorithm: "p256" });
    // 66 hex digits under the Ed25519 tag, and 64 under the P-256 one.
    expect(() => parseBackupText(JSON.stringify({ ...created.backup, algorithm: "Ed25519" }))).toThrow(/public_key/);
    const ed = await createSigningKey(PASS);
    expect(() => parseBackupText(JSON.stringify({ ...ed.backup, algorithm: "ECDSA-P256" }))).toThrow(/public_key/);
    expect(() => parseBackupText(JSON.stringify({ ...created.backup, algorithm: "P-256" }))).toThrow(
      /algorithm P-256 is not Ed25519 or ECDSA-P256/,
    );
    expect(() => parseBackupText(JSON.stringify({ ...created.backup, version: 2 }))).toThrow(/unsupported version 2/);
  });

  it("stores and loads a 33-byte public key, and refuses one of neither kind", async () => {
    const created = await createSigningKey(PASS, { algorithm: "p256" });
    const store = memoryStorage();
    const rec = await storedKey(created.privateKey, created.publicKey, created.backup);
    await store.save(rec);
    const loaded = await store.load();
    expect(loaded?.publicKey).toEqual(created.publicKey);
    expect(loaded?.publicKey).toHaveLength(33);
    expect(loaded?.fingerprint).toBe(created.backup.fingerprint);
    await expect(storedKey(created.privateKey, created.publicKey.subarray(0, 31), created.backup)).rejects.toThrow(
      /refusing to store a 31-byte public key/,
    );
    // The uncompressed point is not a pinned key either.
    const point = decompressP256(created.publicKey)!;
    await expect(storedKey(created.privateKey, point, created.backup)).rejects.toThrow(/65-byte/);
  });

  it("accepts both pinned kinds out of storage and nothing else", async () => {
    const p256 = await createSigningKey(PASS, { algorithm: "p256" });
    const ed = await createSigningKey(PASS);
    const rec = await storedKey(p256.privateKey, p256.publicKey, p256.backup);
    expect(isStoredKey(rec)).toBe(true);
    expect(isStoredKey(await storedKey(ed.privateKey, ed.publicKey, ed.backup))).toBe(true);
    // A record whose key is neither kind cannot claim a device, so it is not
    // a key: the uncompressed point, a truncated one, a bad SEC1 prefix.
    expect(isStoredKey({ ...rec, publicKey: decompressP256(p256.publicKey)! })).toBe(false);
    expect(isStoredKey({ ...rec, publicKey: p256.publicKey.subarray(0, 31) })).toBe(false);
    expect(isStoredKey({ ...rec, publicKey: Uint8Array.from([4, ...p256.publicKey.subarray(1)]) })).toBe(false);
    expect(isStoredKey({ ...rec, publicKey: [...p256.publicKey] })).toBe(false);
    expect(isStoredKey({ ...rec, backup: undefined })).toBe(false);
    expect(isStoredKey({ ...rec, fingerprint: 0 })).toBe(false);
    expect(isStoredKey({ ...rec, privateKey: {} })).toBe(false);
    expect(isStoredKey(null)).toBe(false);
  });
});
