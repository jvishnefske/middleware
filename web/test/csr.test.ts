// The in-page PKCS#10 certificate request: the DER encoding, the names it
// will and will not carry, and -- the test that matters -- a request signed
// by a real WebCrypto P-256 key whose own self-signature verifies over
// exactly the bytes a parser would hash.
//
// `web/package.json` has no ASN.1 library, so the request is re-parsed here
// by a small reader written for the test. That is on purpose: it reads the
// DER independently of the encoder, so a wrong length or a wrong INTEGER
// padding shows up as a parse failure or a failed verify rather than as two
// bugs cancelling out.
//
// The authority for every byte is `tools/mwctl/src/csr.rs`; the name rules
// are `tools/mwctl/src/enroll.rs`'s `Profile::cn_ok` and
// `tools/mw-pki/src/main.rs`'s `client_cn_ok`.

import { describe, expect, it } from "vitest";
import {
  type CsrSigner,
  CsrError,
  MAX_CN,
  POINT_LEN,
  SIGNATURE_LEN,
  buildCsr,
  derSignature,
  dnsNameOk,
  nodeCnOk,
  pemBlock,
  requestInfo,
  toolCnOk,
} from "../src/trust/csr";
import { toHex } from "../src/trust/wire";

// ---------------------------------------------------------------------------
// A DER reader, written for the test and not shared with the encoder
// ---------------------------------------------------------------------------

interface Element {
  tag: number;
  /** The contents, without tag or length. */
  body: Uint8Array;
  /** The whole element, tag and length included: what gets hashed. */
  raw: Uint8Array;
}

/** The element at `at`, and where the next one starts. */
function read(der: Uint8Array, at: number): { element: Element; next: number } {
  const tag = der[at];
  const first = der[at + 1];
  let len = first;
  let body = at + 2;
  if (first & 0x80) {
    const count = first & 0x7f;
    expect(count, "a definite length").toBeGreaterThan(0);
    len = 0;
    for (let i = 0; i < count; i++) len = len * 256 + der[body + i];
    body += count;
  }
  const next = body + len;
  expect(next, "the element fits").toBeLessThanOrEqual(der.length);
  return { element: { tag, body: der.subarray(body, next), raw: der.subarray(at, next) }, next };
}

/** Every element of a constructed body, in order. */
function parts(body: Uint8Array): Element[] {
  const out: Element[] = [];
  for (let at = 0; at < body.length; ) {
    const { element, next } = read(body, at);
    out.push(element);
    at = next;
  }
  return out;
}

function only(der: Uint8Array): Element {
  const { element, next } = read(der, 0);
  expect(next, "no trailing bytes").toBe(der.length);
  return element;
}

const text = (b: Uint8Array): string => new TextDecoder().decode(b);

/** Copies into a fresh ArrayBuffer (WebCrypto's BufferSource), as
 * `src/trust/crypto.ts` does. */
function ab(u: Uint8Array): ArrayBuffer {
  const out = new ArrayBuffer(u.length);
  new Uint8Array(out).set(u);
  return out;
}

// The OIDs the request must carry, as their DER content bytes. Pinned here
// so neither side can drift: these are the numbers `mw-pki` matches on.
const OID = {
  cn: "550403",
  ecPublicKey: "2a8648ce3d0201",
  p256: "2a8648ce3d030107",
  ecdsaSha256: "2a8648ce3d040302",
  extensionRequest: "2a864886f70d01090e",
  subjectAltName: "551d11",
} as const;

const SEQUENCE = 0x30;
const SET = 0x31;
const INTEGER = 0x02;
const BIT_STRING = 0x03;
const OCTET_STRING = 0x04;
const OID_TAG = 0x06;
const UTF8_STRING = 0x0c;
const ATTRIBUTES = 0xa0;
const DNS_TAG = 0x82;

/** The DER of a PEM block's base64, decoded without the encoder's help. */
function pemDer(pem: string): Uint8Array {
  const lines = pem.trim().split("\n");
  const b64 = lines.slice(1, -1).join("");
  return Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
}

/** A DER `SEQUENCE { INTEGER r, INTEGER s }` back to raw `r || s`. */
function rawSignature(der: Uint8Array): Uint8Array {
  const [r, s] = parts(only(der).body);
  const out = new Uint8Array(64);
  for (const [i, part] of [r, s].entries()) {
    expect(part.tag).toBe(INTEGER);
    // Minimal form: a 33rd byte is the 0x00 sign pad and nothing else.
    expect(part.body.length).toBeLessThanOrEqual(33);
    // A leading 0x00 in a minimal-form positive INTEGER is the sign pad.
    const value = part.body[0] === 0 ? part.body.subarray(1) : part.body;
    expect(value.length).toBeLessThanOrEqual(32);
    out.set(value, i * 32 + (32 - value.length));
  }
  return out;
}

// ---------------------------------------------------------------------------
// Signers
// ---------------------------------------------------------------------------

/** A real P-256 key in this process's WebCrypto, as a [`CsrSigner`]. */
async function webCryptoSigner(): Promise<{ signer: CsrSigner; publicKey: CryptoKey }> {
  const pair = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, false, ["sign", "verify"]);
  const point = new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey));
  return {
    publicKey: pair.publicKey,
    signer: {
      point: async () => point,
      sign: async (m) =>
        new Uint8Array(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, pair.privateKey, ab(m))),
    },
  };
}

/** A signer that answers with exactly the bytes a test chose. */
function fixedSigner(point: Uint8Array, signature: Uint8Array): CsrSigner {
  return { point: async () => point, sign: async () => signature };
}

/** A point that is shaped right and belongs to no key. */
const SHAM_POINT = Uint8Array.from({ length: POINT_LEN }, (_, i) => (i === 0 ? 0x04 : (i * 7 + 1) & 0xff));

/** 32 bytes starting with `first`, the rest distinct and non-zero. */
function scalar(first: number): Uint8Array {
  return Uint8Array.from({ length: 32 }, (_, i) => (i === 0 ? first : (i * 11 + 3) & 0xff || 1));
}

describe("csr: the request a page sends", () => {
  it("carries the name, the key and a signature the key itself verifies", async () => {
    const { signer, publicKey } = await webCryptoSigner();
    const pem = await buildCsr("tool-laptop", signer);

    // (a) The PEM framing: the labels, and base64 in 64-character lines.
    expect(pem.startsWith("-----BEGIN CERTIFICATE REQUEST-----\n")).toBe(true);
    expect(pem.endsWith("-----END CERTIFICATE REQUEST-----\n")).toBe(true);
    const lines = pem.trim().split("\n").slice(1, -1);
    expect(lines.length).toBeGreaterThan(4);
    for (const line of lines.slice(0, -1)) expect(line).toHaveLength(64);
    expect(lines[lines.length - 1].length).toBeLessThanOrEqual(64);

    // (b) The DER, re-read by this file's own parser.
    const der = pemDer(pem);
    const outer = only(der);
    expect(outer.tag).toBe(SEQUENCE);
    const [info, alg, sig] = parts(outer.body);

    const [version, name, spki, attributes] = parts(info.body);
    expect(version.tag).toBe(INTEGER);
    expect(toHex(version.body)).toBe("00");

    expect(name.tag).toBe(SEQUENCE);
    const [rdn] = parts(name.body);
    expect(rdn.tag).toBe(SET);
    const [atv] = parts(rdn.body);
    const [cnOid, cnValue] = parts(atv.body);
    expect(cnOid.tag).toBe(OID_TAG);
    expect(toHex(cnOid.body)).toBe(OID.cn);
    expect(cnValue.tag).toBe(UTF8_STRING);
    expect(text(cnValue.body)).toBe("tool-laptop");

    expect(spki.tag).toBe(SEQUENCE);
    const [spkiAlg, spkiKey] = parts(spki.body);
    const [keyType, curve] = parts(spkiAlg.body);
    expect(toHex(keyType.body)).toBe(OID.ecPublicKey);
    expect(toHex(curve.body)).toBe(OID.p256);
    expect(spkiKey.tag).toBe(BIT_STRING);
    expect(spkiKey.body[0]).toBe(0);
    const point = spkiKey.body.subarray(1);
    expect(point).toHaveLength(POINT_LEN);
    expect(point[0]).toBe(0x04);
    expect(toHex(point)).toBe(toHex(new Uint8Array(await crypto.subtle.exportKey("raw", publicKey))));

    // A request with no DNS names still carries the attributes, empty.
    expect(attributes.tag).toBe(ATTRIBUTES);
    expect(attributes.body).toHaveLength(0);
    expect(toHex(attributes.raw)).toBe("a000");

    expect(toHex(parts(alg.body)[0].body)).toBe(OID.ecdsaSha256);
    expect(parts(alg.body)).toHaveLength(1);

    // (c) The signature, over exactly the bytes a parser hashes.
    expect(sig.tag).toBe(BIT_STRING);
    expect(sig.body[0]).toBe(0);
    const raw = rawSignature(sig.body.subarray(1));
    expect(raw).toHaveLength(SIGNATURE_LEN);
    expect(
      await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, publicKey, ab(raw), ab(info.raw)),
      "the request is signed by the key in it",
    ).toBe(true);
    // And over nothing else: the signed part is the request info, not the
    // whole request.
    expect(await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, publicKey, ab(raw), ab(der))).toBe(false);

    // `requestInfo` is that same signed part, so a caller can sign it alone.
    expect(toHex(requestInfo("tool-laptop", point))).toBe(toHex(info.raw));
  });

  it("asks for its DNS names as one extensionRequest attribute", async () => {
    const { signer, publicKey } = await webCryptoSigner();
    const names = ["mesh.updates.example.com", "updates-zenohd.mesh.svc.cluster.local"];
    const pem = await buildCsr("mesh.updates.example.com", signer, names);
    const der = pemDer(pem);
    const [info, , sig] = parts(only(der).body);
    const [, , , attributes] = parts(info.body);

    expect(attributes.tag).toBe(ATTRIBUTES);
    const all = parts(attributes.body);
    expect(all.length, "one attribute").toBe(1);
    const [attrOid, attrSet] = parts(all[0].body);
    expect(toHex(attrOid.body)).toBe(OID.extensionRequest);
    expect(attrSet.tag).toBe(SET);
    const [extensions] = parts(attrSet.body);
    const [extension] = parts(extensions.body);
    const [extOid, extValue] = parts(extension.body);
    expect(toHex(extOid.body)).toBe(OID.subjectAltName);
    expect(extValue.tag).toBe(OCTET_STRING);
    const san = parts(only(extValue.body).body);
    expect(san.map((n) => n.tag)).toEqual([DNS_TAG, DNS_TAG]);
    expect(san.map((n) => text(n.body))).toEqual(names);

    // The longer request still verifies, which is where a length bug lands.
    const raw = rawSignature(sig.body.subarray(1));
    expect(await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, publicKey, ab(raw), ab(info.raw))).toBe(true);
  });

  it("encodes lengths in minimal form, short and long", () => {
    // Under 128 bytes: the length is one byte and is itself the length.
    const small = requestInfo("tool-a", SHAM_POINT);
    expect(small[0]).toBe(SEQUENCE);
    expect(small[1]).toBeLessThan(0x80);
    expect(small[1]).toBe(small.length - 2);
    // Its innermost short element, the version, is `02 01 00` and nothing
    // more: no padded length, no redundant byte.
    expect(Array.from(small.subarray(2, 5))).toEqual([INTEGER, 1, 0]);

    // Over 127: 0x81 and one byte. A 20-character name is enough, so this
    // is the ordinary case for a request and not an edge one.
    const mid = requestInfo("tool-abcdefghijklmno", SHAM_POINT);
    expect(mid[1], "0x81: one length byte follows").toBe(0x81);
    expect(mid[2]).toBe(mid.length - 3);
    expect(mid[2]).toBeGreaterThan(0x7f);

    // Over 255: 0x82 and two big-endian bytes. Eight DNS names do it.
    const names = Array.from({ length: 8 }, (_, i) => `r${i}.${"n".repeat(40)}.example`);
    const long = requestInfo(`tool-${"a".repeat(59)}`, SHAM_POINT, names);
    expect(long.length).toBeGreaterThan(0x1ff);
    expect(long[1], "0x82: two length bytes follow").toBe(0x82);
    expect(long[2] * 256 + long[3]).toBe(long.length - 4);

    // Every nested element of all three reads back exactly, which is the
    // real check that the lengths are right.
    for (const der of [small, mid, long]) {
      expect(parts(only(der).body).map((p) => p.tag)).toEqual([INTEGER, SEQUENCE, SEQUENCE, ATTRIBUTES]);
    }
  });

  it("pads an INTEGER whose high bit is set, and the lengths follow", () => {
    // 0x80.. would read as a negative INTEGER without a 0x00 in front of
    // it: the classic PKCS#10 bug, and one that only shows up as a failed
    // signature verification somewhere else.
    const high = derSignature(new Uint8Array([...scalar(0x80), ...scalar(0x01)]));
    expect(high[0]).toBe(SEQUENCE);
    expect(high[1], "0x21 + 0x20 of content and two headers").toBe(0x45);
    expect(high[2]).toBe(INTEGER);
    expect(high[3], "33 bytes: the pad and 32 of value").toBe(0x21);
    expect(high[4], "the pad").toBe(0x00);
    expect(high[5]).toBe(0x80);
    expect(high[0x25]).toBe(INTEGER);
    expect(high[0x26]).toBe(0x20);
    expect(high[0x27]).toBe(0x01);
    expect(high).toHaveLength(0x47);

    // The same signature one bit lower needs no pad, and every length drops.
    const low = derSignature(new Uint8Array([...scalar(0x7f), ...scalar(0x01)]));
    expect(low[1]).toBe(0x44);
    expect(low[3]).toBe(0x20);
    expect(low[4]).toBe(0x7f);
    expect(low).toHaveLength(0x46);

    // Both halves high: two pads.
    const both = derSignature(new Uint8Array([...scalar(0xff), ...scalar(0x80)]));
    expect(both[1]).toBe(0x46);
    expect(both[3]).toBe(0x21);
    expect(both[0x26]).toBe(0x21);
    expect(both[0x27]).toBe(0x00);

    // A leading zero is dropped rather than carried, as minimal form says.
    const zero = derSignature(new Uint8Array([...scalar(0x00), ...scalar(0x01)]));
    expect(zero[3], "31 bytes once the leading zero goes").toBe(0x1f);
    expect(zero[4]).toBe(scalar(0x00)[1]);

    // And it round-trips through the reader this file uses on real requests.
    expect(toHex(rawSignature(high))).toBe(toHex(new Uint8Array([...scalar(0x80), ...scalar(0x01)])));
  });

  it("refuses a signature or a point that is not P-256", async () => {
    expect(() => derSignature(new Uint8Array(63))).toThrow(CsrError);
    expect(() => derSignature(new Uint8Array(63))).toThrow("63 bytes, not 64");
    expect(() => derSignature(new Uint8Array(64))).toThrow("r is zero or beyond the curve order");
    expect(() => derSignature(new Uint8Array([...scalar(1), ...new Uint8Array(32)]))).toThrow(
      "s is zero or beyond the curve order",
    );
    // The group order itself is not a scalar; one below it is.
    const order = "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551";
    const at = (hex: string) => Uint8Array.from(hex.match(/../g) ?? [], (b) => parseInt(b, 16));
    expect(() => derSignature(new Uint8Array([...at(order), ...scalar(1)]))).toThrow("beyond the curve order");
    expect(() => derSignature(new Uint8Array([...at(order.slice(0, 62) + "50"), ...scalar(1)]))).not.toThrow();

    expect(() => requestInfo("tool-a", new Uint8Array(64))).toThrow(
      "the key's public key is not an uncompressed P-256 point: 64 bytes starting 0x00, not 65 starting 0x04",
    );
    const compressed = new Uint8Array(33);
    compressed[0] = 0x02;
    expect(() => requestInfo("tool-a", compressed)).toThrow(CsrError);
    // A 65-byte point that is not marked uncompressed is refused too.
    const mislabelled = SHAM_POINT.slice();
    mislabelled[0] = 0x05;
    expect(() => requestInfo("tool-a", mislabelled)).toThrow("not 65 starting 0x04");
    await expect(buildCsr("tool-a", fixedSigner(new Uint8Array(0), new Uint8Array(64)))).rejects.toThrow(CsrError);
  });

  it("refuses a common name X.509 cannot carry, before the key is touched", async () => {
    let asked = 0;
    const counting: CsrSigner = {
      point: async () => {
        asked++;
        return SHAM_POINT;
      },
      sign: async () => {
        asked++;
        return new Uint8Array([...scalar(1), ...scalar(2)]);
      },
    };
    for (const bad of ["", "a".repeat(MAX_CN + 1), "kd240-x\ny", "tool-a\u0000b", "tool-\u007f"]) {
      await expect(buildCsr(bad, counting)).rejects.toThrow(CsrError);
      expect(() => requestInfo(bad, SHAM_POINT)).toThrow(
        `is not a usable common name: 1 to ${MAX_CN} characters, no control characters`,
      );
    }
    expect(asked, "the key was never asked").toBe(0);

    // The bound is on characters, so 64 is fine and 65 is not.
    expect(() => requestInfo("a".repeat(MAX_CN), SHAM_POINT)).not.toThrow();
    expect(MAX_CN).toBe(64);
    // ...and it counts code points, not UTF-16 units: 64 astral characters
    // are 64 characters, where `.length` would say 128.
    expect(() => requestInfo("\u{1f4a1}".repeat(MAX_CN), SHAM_POINT)).not.toThrow();
    expect(() => requestInfo("\u{1f4a1}".repeat(MAX_CN + 1), SHAM_POINT)).toThrow(CsrError);

    // A DNS name that is not one is refused in the same breath.
    await expect(buildCsr("mesh.example.com", counting, ["not a name"])).rejects.toThrow("'not a name' is not a DNS name");
    expect(asked).toBe(0);
  });

  it("accepts and refuses exactly the client names mw-pki does", () => {
    for (const ok of ["kd240-0a1b2c3d4e5f6071", "tool-laptop", "tool-a-1", "tool-7", `tool-${"a".repeat(63)}`]) {
      expect(toolCnOk(ok) || nodeCnOk(ok), ok).toBe(true);
    }
    for (const bad of [
      "kd240-",
      "tool-",
      "admin-1",
      "kd240-AB",
      "kd240-x y",
      "tool-a/b",
      "kd240-x,CN=y",
      "kd240---",
      "kd240-0a1b",
      "kd240-0a1b2c3d4e5f60711",
      "kd240-0A1B2C3D4E5F6071",
      "kd240-0a1b2c3d4e5f607g",
      "kd240-0a1b2c3d-e5f6071",
      "tool--",
      "tool--a",
      "tool-a-",
      "tool-a--b",
      "tool-Laptop",
      `tool-${"a".repeat(64)}`,
    ]) {
      expect(toolCnOk(bad) || nodeCnOk(bad), bad).toBe(false);
    }
    // The two rules do not overlap: a node name is not a tool name.
    expect(toolCnOk("kd240-0a1b2c3d4e5f6071")).toBe(false);
    expect(nodeCnOk("tool-laptop")).toBe(false);
    // A dash-less single character is the shortest tool id there is.
    expect(toolCnOk("tool-a")).toBe(true);
    expect(toolCnOk("tool-0")).toBe(true);
    // Neither prefix is a name on its own, and the prefix must lead.
    expect(nodeCnOk("x-kd240-0a1b2c3d4e5f6071")).toBe(false);
    expect(toolCnOk("x-tool-laptop")).toBe(false);
  });

  it("accepts and refuses exactly the DNS names csr.rs does", () => {
    for (const ok of ["a", "mesh.updates.example.com", "a-b.c-d.e", `${"a".repeat(63)}.example`]) {
      expect(dnsNameOk(ok), ok).toBe(true);
    }
    for (const bad of [
      "",
      "-a.example",
      "a-.example",
      "a..example",
      "A.example",
      "*.example",
      "a_b.example",
      "a.example.",
      `${"a".repeat(64)}.example`,
      "mésh.example",
      `${"a.".repeat(127)}example`,
    ]) {
      expect(dnsNameOk(bad), bad).toBe(false);
    }
    expect(`${"a.".repeat(127)}example`.length, "over 253 characters").toBeGreaterThan(253);
  });

  it("writes base64 the way csr.rs does", () => {
    const bytes = (s: string) => new TextEncoder().encode(s);
    expect(pemBlock("X", new Uint8Array(0))).toBe("-----BEGIN X-----\n-----END X-----\n");
    expect(pemBlock("X", bytes("f"))).toContain("\nZg==\n");
    expect(pemBlock("X", bytes("fo"))).toContain("\nZm8=\n");
    expect(pemBlock("X", bytes("foo"))).toContain("\nZm9v\n");
    expect(pemBlock("X", bytes("foob"))).toContain("\nZm9vYg==\n");
    expect(pemBlock("X", new Uint8Array([0xff, 0xef]))).toContain("\n/+8=\n");
    const long = pemBlock("X", new Uint8Array(100).fill(0x41));
    const lines = long.trim().split("\n").slice(1, -1);
    expect(lines).toHaveLength(3);
    expect(lines[0]).toHaveLength(64);
    expect(lines[2].length).toBeLessThanOrEqual(64);
    // And the browser's own decoder agrees with it.
    expect(atob(lines.join(""))).toBe("A".repeat(100));
  });
});
