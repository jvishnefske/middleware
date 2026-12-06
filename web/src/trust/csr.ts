// A PKCS#10 certificate request (RFC 2986) built in the page, for a key the
// page cannot read.
//
// The authoritative implementation is `tools/mwctl/src/csr.rs`; this is the
// same encoding in TypeScript, so that `mw-pki`, which parses both, sees one
// shape of request whether it came from mwctl, from a board
// (`middleware::mtls_lite::csr`) or from a browser.
//
// Two decisions are deliberate and worth keeping:
//
// - The DER is hand-rolled. A request is a few hundred bytes of four or five
//   nested SEQUENCEs; an ASN.1 library in the page's bundle would be more
//   code to audit than the encoder, and `web/package.json` carries none.
// - The key is an abstract `CsrSigner`, not a `CryptoKey`. The signed part
//   goes to whatever holds the key and only the signature comes back, so the
//   key can be a non-extractable WebCrypto key, a token behind a worker or a
//   test double -- and this module is unit testable with no WebCrypto at all.
//
// `mw-pki` keeps only the public key out of a request and decides every
// other field itself, so the names here are a request and not a grant.

/** DER tags used here. */
const SEQUENCE = 0x30;
const SET = 0x31;
const INTEGER = 0x02;
const BIT_STRING = 0x03;
const OCTET_STRING = 0x04;
const OID = 0x06;
const UTF8_STRING = 0x0c;
/** `[0]` constructed: the request's attributes. */
const ATTRIBUTES = 0xa0;
/** `[2]`: a GeneralName's dNSName. */
const DNS_NAME = 0x82;

/** Object identifiers, the content bytes of the OID encoding. */
const oid = {
  /** id-at-commonName 2.5.4.3 */
  cn: u8([0x55, 0x04, 0x03]),
  /** id-ecPublicKey 1.2.840.10045.2.1 */
  ecPublicKey: u8([0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]),
  /** prime256v1 1.2.840.10045.3.1.7 */
  p256: u8([0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]),
  /** ecdsa-with-SHA256 1.2.840.10045.4.3.2 */
  ecdsaSha256: u8([0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]),
  /** pkcs-9-at-extensionRequest 1.2.840.113549.1.9.14 */
  extensionRequest: u8([0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x0e]),
  /** id-ce-subjectAltName 2.5.29.17 */
  subjectAltName: u8([0x55, 0x1d, 0x11]),
} as const;

/** X.520's upper bound on a common name. */
export const MAX_CN = 64;
/** The uncompressed SEC1 P-256 point: `04 || x || y`. */
export const POINT_LEN = 65;
/** A raw ECDSA P-256 signature, `r || s`. */
export const SIGNATURE_LEN = 64;

/**
 * The order of the P-256 group, big-endian. A scalar at or above it (or
 * zero) is not a signature component, which is what `p256`'s
 * `Signature::from_slice` refuses in `csr.rs`; refusing it here keeps a
 * nonsense signature out of the DER rather than into `mw-pki`'s parser.
 */
const P256_ORDER = u8([
  0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xbc, 0xe6, 0xfa,
  0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63, 0x25, 0x51,
]);

function u8(bytes: number[]): Uint8Array {
  return Uint8Array.from(bytes);
}

/** Whatever holds the key: it yields the public point and signs. */
export interface CsrSigner {
  /** The uncompressed 65-byte SEC1 public point (04||x||y). */
  point(): Promise<Uint8Array>;
  /** ECDSA P-256 / SHA-256 over `message`, raw r||s (64 bytes). */
  sign(message: Uint8Array): Promise<Uint8Array>;
}

/**
 * Why a request could not be made: a name X.509 cannot carry, a DNS name
 * that is not one, or a key that did not answer with a P-256 point or
 * signature.
 */
export class CsrError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "CsrError";
  }
}

// ---------------------------------------------------------------------------
// DER
// ---------------------------------------------------------------------------

function cat(parts: Uint8Array[]): Uint8Array {
  let n = 0;
  for (const p of parts) n += p.length;
  const out = new Uint8Array(n);
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

/**
 * A tag, a definite length and `body`. The length is minimal form, as DER
 * requires: one byte under 128, otherwise 0x80 plus its own big-endian
 * bytes without leading zeros. A request runs to a few hundred bytes, so the
 * two-byte form is the common case and not an edge one.
 */
function tlv(tag: number, body: Uint8Array): Uint8Array {
  const n = body.length;
  const head: number[] = [tag];
  if (n < 0x80) {
    head.push(n);
  } else {
    const len: number[] = [];
    for (let v = n; v > 0; v = Math.floor(v / 0x100)) len.unshift(v & 0xff);
    head.push(0x80 | len.length, ...len);
  }
  return cat([u8(head), body]);
}

/** `tag` around the concatenation of `parts`. */
function seqOf(tag: number, parts: Uint8Array[]): Uint8Array {
  return tlv(tag, cat(parts));
}

/** A big-endian unsigned number as a DER INTEGER. */
function uint(be: Uint8Array): Uint8Array {
  // Minimal form: no leading zero bytes, but a 0x00 in front of a value
  // whose top bit is set, which would otherwise read as negative. Getting
  // this wrong makes a request that parses and then fails to verify.
  let at = 0;
  while (at < be.length - 1 && be[at] === 0) at++;
  const body = be.subarray(at);
  return tlv(INTEGER, body[0] & 0x80 ? cat([u8([0]), body]) : body);
}

/** `SubjectPublicKeyInfo` for an uncompressed P-256 point. */
function spki(point: Uint8Array): Uint8Array {
  const alg = seqOf(SEQUENCE, [tlv(OID, oid.ecPublicKey), tlv(OID, oid.p256)]);
  return seqOf(SEQUENCE, [alg, tlv(BIT_STRING, cat([u8([0]), point]))]);
}

/** `Name ::= SEQUENCE { SET { SEQUENCE { commonName, UTF8String } } }`. */
function name(cn: string): Uint8Array {
  const atv = seqOf(SEQUENCE, [tlv(OID, oid.cn), tlv(UTF8_STRING, new TextEncoder().encode(cn))]);
  return tlv(SEQUENCE, tlv(SET, atv));
}

/**
 * The attributes of a request that asks for `dns` as its subjectAltName:
 * `[0] { SEQUENCE { extensionRequest, SET { SEQUENCE { Extension } } } }`.
 * With no names the attributes are present and empty, as RFC 2986 requires
 * -- an absent `[0]` is a different (and commonly rejected) encoding.
 */
function attributes(dns: readonly string[]): Uint8Array {
  if (dns.length === 0) return tlv(ATTRIBUTES, new Uint8Array(0));
  const encoder = new TextEncoder();
  const san = seqOf(
    SEQUENCE,
    dns.map((n) => tlv(DNS_NAME, encoder.encode(n))),
  );
  const extension = seqOf(SEQUENCE, [tlv(OID, oid.subjectAltName), tlv(OCTET_STRING, san)]);
  const attribute = seqOf(SEQUENCE, [tlv(OID, oid.extensionRequest), tlv(SET, tlv(SEQUENCE, extension))]);
  return tlv(ATTRIBUTES, attribute);
}

/** Whether `be` is a usable signature scalar: not zero, below the order. */
function scalarOk(be: Uint8Array): boolean {
  let zero = true;
  for (const b of be) if (b !== 0) zero = false;
  if (zero) return false;
  for (let i = 0; i < P256_ORDER.length; i++) {
    if (be[i] !== P256_ORDER[i]) return be[i] < P256_ORDER[i];
  }
  return false;
}

/**
 * `SEQUENCE { INTEGER r, INTEGER s }` from a signature's raw `r || s`, which
 * is the form X.509 carries and the form WebCrypto does not produce.
 */
export function derSignature(raw: Uint8Array): Uint8Array {
  if (raw.length !== SIGNATURE_LEN) {
    throw new CsrError(`the key's signature is not a P-256 signature: ${raw.length} bytes, not ${SIGNATURE_LEN}`);
  }
  const halves = [
    ["r", raw.subarray(0, SIGNATURE_LEN / 2)],
    ["s", raw.subarray(SIGNATURE_LEN / 2)],
  ] as const;
  for (const [which, half] of halves) {
    if (!scalarOk(half)) {
      throw new CsrError(`the key's signature is not a P-256 signature: ${which} is zero or beyond the curve order`);
    }
  }
  return seqOf(SEQUENCE, [uint(halves[0][1]), uint(halves[1][1])]);
}

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

/**
 * A DNS name as a certificate may carry it: labels of letters, digits and
 * hyphens separated by dots, at most 253 characters. No wildcard: the mesh
 * names one router. Mirrors `csr.rs`'s `dns_name_ok`.
 */
export function dnsNameOk(name: string): boolean {
  // ASCII only, so the character count is the byte count the Rust checks.
  if (name.length === 0 || name.length > 253 || !/^[\x00-\x7f]*$/.test(name)) return false;
  return name
    .split(".")
    .every(
      (label) =>
        label.length > 0 &&
        label.length <= 63 &&
        !label.startsWith("-") &&
        !label.endsWith("-") &&
        /^[a-z0-9-]+$/.test(label),
    );
}

/** The UTF-8 length of `s`, which is what the Rust length bounds count. */
function utf8Len(s: string): number {
  return new TextEncoder().encode(s).length;
}

/**
 * `tool-<id>`: id 1..63 of [a-z0-9-], first char alphanumeric, no trailing
 * or doubled dash. Mirrors `enroll.rs`'s `Profile::Tool` arm of `cn_ok` and
 * `mw-pki`'s `client_cn_ok`, which is the rule that actually decides whether
 * a certificate is issued.
 */
export function toolCnOk(cn: string): boolean {
  if (!cn.startsWith("tool-")) return false;
  const id = cn.slice("tool-".length);
  const n = utf8Len(id);
  return n >= 1 && n <= 63 && !id.endsWith("-") && !id.includes("--") && /^[a-z0-9][a-z0-9-]*$/.test(id);
}

/** `kd240-<16 lowercase hex>`. Mirrors the same two Rust functions. */
export function nodeCnOk(cn: string): boolean {
  return cn.startsWith("kd240-") && /^[0-9a-f]{16}$/.test(cn.slice("kd240-".length));
}

function checkName(cn: string): void {
  // Code points, not UTF-16 units: X.520's bound is on characters.
  const chars = [...cn];
  if (chars.length === 0 || chars.length > MAX_CN || /\p{Cc}/u.test(cn)) {
    throw new CsrError(`'${cn}' is not a usable common name: 1 to ${MAX_CN} characters, no control characters`);
  }
}

function checkDns(dns: readonly string[]): void {
  for (const n of dns) if (!dnsNameOk(n)) throw new CsrError(`'${n}' is not a DNS name`);
}

function checkPoint(point: Uint8Array): void {
  if (point.length !== POINT_LEN || point[0] !== 0x04) {
    throw new CsrError(
      `the key's public key is not an uncompressed P-256 point: ${point.length} bytes starting ` +
        `0x${(point[0] ?? 0).toString(16).padStart(2, "0")}, not ${POINT_LEN} starting 0x04`,
    );
  }
}

// ---------------------------------------------------------------------------
// The request
// ---------------------------------------------------------------------------

/**
 * The DER `CertificationRequestInfo` that gets signed:
 * `SEQUENCE { INTEGER 0, Name, SubjectPublicKeyInfo, [0] Attributes }`.
 *
 * Exported because it is exactly the message a verifier re-hashes: a test
 * (or a second implementation) can sign it and check the result without
 * going through [`buildCsr`].
 */
export function requestInfo(cn: string, point: Uint8Array, dns?: string[]): Uint8Array {
  checkName(cn);
  const names = dns ?? [];
  checkDns(names);
  checkPoint(point);
  return seqOf(SEQUENCE, [tlv(INTEGER, u8([0])), name(cn), spki(point), attributes(names)]);
}

/**
 * The finished PKCS#10, PEM-encoded.
 *
 * The names are checked before the signer is touched, so a name the server
 * would refuse never costs a signature (and, in a page, never costs the
 * operator a prompt).
 */
export async function buildCsr(cn: string, signer: CsrSigner, dns?: string[]): Promise<string> {
  checkName(cn);
  checkDns(dns ?? []);
  const info = requestInfo(cn, await signer.point(), dns);
  // What is signed is exactly what goes on the wire: the signer hashes the
  // message itself, so there is no second encoding to disagree with.
  const signature = derSignature(await signer.sign(info));
  const alg = seqOf(SEQUENCE, [tlv(OID, oid.ecdsaSha256)]);
  const der = seqOf(SEQUENCE, [info, alg, tlv(BIT_STRING, cat([u8([0]), signature]))]);
  return pemBlock("CERTIFICATE REQUEST", der);
}

const BASE64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/**
 * `bytes` as a PEM block labelled `label`, base64 in 64-character lines,
 * ending in a newline. Hand-rolled rather than `btoa`, so the output is
 * byte for byte what `csr.rs`'s `pem_block` writes.
 */
export function pemBlock(label: string, bytes: Uint8Array): string {
  let b64 = "";
  for (let at = 0; at < bytes.length; at += 3) {
    const chunk = bytes.subarray(at, at + 3);
    let n = 0;
    for (let i = 0; i < chunk.length; i++) n |= chunk[i] << (16 - 8 * i);
    for (let i = 0; i < 4; i++) b64 += i <= chunk.length ? BASE64[(n >> (18 - 6 * i)) & 0x3f] : "=";
  }
  let out = `-----BEGIN ${label}-----\n`;
  for (let at = 0; at < b64.length; at += 64) out += `${b64.slice(at, at + 64)}\n`;
  return `${out}-----END ${label}-----\n`;
}
