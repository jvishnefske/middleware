// WebCrypto side of payload signing (requirement U13): signing keys of
// both pinned kinds, image signatures, key fingerprints, signature checks,
// and the passphrase-encrypted backup file. No storage and no DOM here;
// `keyStore.ts` persists what this module produces.
//
// Both kinds are first class on the signing side, not only the verifying
// one. A P-256 key generated in the page is non-extractable exactly as an
// Ed25519 one is, and WebCrypto's ECDSA hands back the raw r||s the device
// verifies (no DER to unwrap), so this browser can sign a commit for a node
// whose root of trust is a P-256 key — one enrolled from a token, or from a
// fleet that standardised on P-256 because its firmware has no Ed25519. The
// algorithm always comes from the key itself rather than from a parameter,
// so a caller cannot ask for a sign call the key cannot answer. What a
// browser still cannot do is reach a key *inside* a PKCS#11 token; only
// mwctl signs with those.
//
// Backup file (JSON, `format: "middleware-signing-key"`, `version: 1`): the
// PKCS#8 private key encrypted with AES-256-GCM under a key derived from
// the passphrase with PBKDF2-HMAC-SHA-256. Salt (16 random bytes), IV (12
// random bytes) and the iteration count (>= 600 000) are recorded in the
// file. The raw public key is the GCM additional data, so a file whose
// `public_key` was edited fails to decrypt instead of restoring under a
// wrong identity.

import {
  MESSAGE_LEN,
  P256_KEY_LEN,
  PUBLIC_KEY_LEN,
  SIGNATURE_LEN,
  TrustFormatError,
  bytesEqual,
  commitBody,
  fromHex,
  keyKind,
  signedMessage,
  toHex,
} from "./wire";

export const ED25519 = { name: "Ed25519" } as const;
/** ECDSA on P-256 (secp256r1): the parameters that name such a key. */
export const P256 = { name: "ECDSA", namedCurve: "P-256" } as const;
/** The sign/verify parameters for a P-256 key. The digest is not a choice:
 * the contract hashes the 54-byte message with SHA-256. */
export const P256_SIGN = { name: "ECDSA", hash: "SHA-256" } as const;
/** Length of an uncompressed SEC1 point (04||x||y). */
export const P256_POINT_LEN = 65;
/** PKCS#8 DER header for a raw 32-byte Ed25519 seed (RFC 8410). */
export const PKCS8_ED25519_PREFIX = fromHex("302e020100300506032b657004220420");
export const PBKDF2_MIN_ITERATIONS = 600_000;
/** Refuse files that would hang the tab deriving the key. */
export const PBKDF2_MAX_ITERATIONS = 10_000_000;
export const MIN_PASSPHRASE = 8;
export const BACKUP_FORMAT = "middleware-signing-key";

/** Copies into a fresh ArrayBuffer (WebCrypto's BufferSource). */
function ab(u: Uint8Array): ArrayBuffer {
  const out = new ArrayBuffer(u.length);
  new Uint8Array(out).set(u);
  return out;
}

function subtle(): SubtleCrypto {
  const s = globalThis.crypto?.subtle;
  if (!s) throw new Error("WebCrypto is unavailable (the page must be served over https or localhost)");
  return s;
}

export async function sha256(data: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await subtle().digest("SHA-256", ab(data)));
}

/** First 8 bytes of SHA-256 of the raw public key, as 16 hex digits. */
export async function fingerprint(publicKey: Uint8Array): Promise<string> {
  return toHex((await sha256(publicKey)).slice(0, 8));
}

/** "0123456789abcdef" -> "0123 4567 89ab cdef" for display. */
export function groupFingerprint(fp: string): string {
  return fp.replace(/(.{4})(?=.)/g, "$1 ");
}

export interface SigningKeyPair {
  privateKey: CryptoKey;
  publicKey: CryptoKey;
}

/** Which algorithm a signing key uses. `wire.ts` `keyKind` names the same
 * two kinds from the pinned bytes; this names them from a CryptoKey. */
export type KeyAlgorithm = "ed25519" | "p256";

/** WebCrypto parameters naming a key's algorithm (and, for EC, its curve). */
type KeyParams = typeof ED25519 | typeof P256;

function keyParams(alg: KeyAlgorithm): KeyParams {
  return alg === "ed25519" ? ED25519 : P256;
}

/**
 * The algorithm of a CryptoKey, from the key itself. Throws for a key this
 * app cannot sign a commit with, rather than returning a default: picking
 * one would mean sending the device a signature it must refuse.
 */
export function keyAlgorithm(key: CryptoKey): KeyAlgorithm {
  const a = key.algorithm as { name: string; namedCurve?: string };
  if (a.name === ED25519.name) return "ed25519";
  if (a.name === P256.name && a.namedCurve === P256.namedCurve) return "p256";
  const curve = a.namedCurve ? ` (${a.namedCurve})` : "";
  throw new Error(`not a payload signing key: ${a.name}${curve}`);
}

/**
 * A fresh key pair. With `extractable` false — what the page uses — the
 * private key signs but its bytes never leave WebCrypto. `alg` defaults to
 * Ed25519, which is what "Create key" has always made and what a device
 * claimed from this browser already pins.
 */
export async function generateKeyPair(extractable: boolean, alg: KeyAlgorithm = "ed25519"): Promise<SigningKeyPair> {
  try {
    return (await subtle().generateKey(keyParams(alg), extractable, ["sign", "verify"])) as SigningKeyPair;
  } catch (e) {
    // Ed25519 is the one that dates a browser; ECDSA P-256 has been in
    // WebCrypto from the start, so a failure there is something else.
    const what = alg === "ed25519" ? "Ed25519 keys (Chrome 137+ needed)" : "ECDSA P-256 keys";
    throw new Error(`this browser cannot generate ${what}: ${e instanceof Error ? e.message : e}`);
  }
}

/**
 * The raw public key in the form the device pins: 32 bytes for Ed25519, the
 * 33-byte compressed SEC1 point for P-256. WebCrypto only exports the
 * uncompressed point, so the compression happens here — `sys/trust/claim`
 * and `sys/trust/info` carry the compressed one. Public keys are always
 * exportable.
 */
export async function exportPublicKey(publicKey: CryptoKey): Promise<Uint8Array> {
  const alg = keyAlgorithm(publicKey);
  const raw = new Uint8Array(await subtle().exportKey("raw", publicKey));
  if (alg === "ed25519") {
    if (raw.length !== PUBLIC_KEY_LEN) throw new Error(`unexpected Ed25519 public key length ${raw.length}`);
    return raw;
  }
  const compressed = compressP256(raw);
  if (!compressed) throw new Error(`unexpected P-256 public key: ${raw.length} bytes, prefix 0x${(raw[0] ?? 0).toString(16)}`);
  return compressed;
}

/**
 * The 65-byte uncompressed SEC1 point (04||x||y) of a P-256 public key,
 * which is the form an X.509 `SubjectPublicKeyInfo` carries: a certificate
 * request built in the page needs it, while the device pins the compressed
 * form `exportPublicKey` returns.
 */
export async function exportP256Point(publicKey: CryptoKey): Promise<Uint8Array> {
  const alg = keyAlgorithm(publicKey);
  if (alg !== "p256") throw new Error(`not a P-256 key (${alg})`);
  const raw = new Uint8Array(await subtle().exportKey("raw", publicKey));
  if (raw.length !== P256_POINT_LEN || raw[0] !== 4) {
    throw new Error(`expected an uncompressed SEC1 point, got ${raw.length} bytes`);
  }
  return raw;
}

// OIDs naming a private key's algorithm in a PKCS#8 `AlgorithmIdentifier`:
// id-Ed25519 (1.3.101.112, RFC 8410), id-ecPublicKey (1.2.840.10045.2.1)
// and its prime256v1 parameter (1.2.840.10045.3.1.7).
const OID_ED25519 = fromHex("2b6570");
const OID_EC_PUBLIC_KEY = fromHex("2a8648ce3d0201");
const OID_PRIME256V1 = fromHex("2a8648ce3d030107");

/** The DER element at `i` (tag, and the half-open value range); null when
 * the encoding is not one this sniffer handles. */
function derAt(b: Uint8Array, i: number): { tag: number; start: number; end: number } | null {
  if (i + 2 > b.length) return null;
  let len = b[i + 1];
  let start = i + 2;
  if (len & 0x80) {
    const n = len & 0x7f;
    if (n === 0 || n > 4 || start + n > b.length) return null;
    len = 0;
    for (let k = 0; k < n; k++) len = len * 256 + b[start + k];
    start += n;
  }
  const end = start + len;
  return end <= b.length ? { tag: b[i], start, end } : null;
}

/**
 * The algorithm named by a PKCS#8 key's `AlgorithmIdentifier`; null when it
 * is neither of the two the device accepts.
 *
 * `importPrivateKey` sniffs the DER instead of taking an algorithm
 * argument: every PKCS#8 that reaches it — a decrypted backup, a
 * re-imported fresh key, a test seed — already carries its algorithm, so an
 * argument would only be a second copy of the same fact that a caller could
 * get wrong. A backup file whose `algorithm` tag disagrees with its
 * ciphertext is caught by the public-key check in `restoreBackup`.
 */
export function pkcs8Algorithm(pkcs8: Uint8Array): KeyAlgorithm | null {
  const seq = derAt(pkcs8, 0);
  if (!seq || seq.tag !== 0x30) return null;
  const version = derAt(pkcs8, seq.start);
  if (!version || version.tag !== 0x02) return null;
  const algId = derAt(pkcs8, version.end);
  if (!algId || algId.tag !== 0x30) return null;
  const oid = derAt(pkcs8, algId.start);
  if (!oid || oid.tag !== 0x06) return null;
  const name = pkcs8.subarray(oid.start, oid.end);
  if (bytesEqual(name, OID_ED25519)) return "ed25519";
  if (!bytesEqual(name, OID_EC_PUBLIC_KEY)) return null;
  // id-ecPublicKey says nothing about the curve: the parameter does, and a
  // key on another curve is not ours even though the OID matches.
  const curve = derAt(pkcs8, oid.end);
  if (!curve || curve.tag !== 0x06) return null;
  return bytesEqual(pkcs8.subarray(curve.start, curve.end), OID_PRIME256V1) ? "p256" : null;
}

export async function importPrivateKey(pkcs8: Uint8Array, extractable: boolean): Promise<CryptoKey> {
  const alg = pkcs8Algorithm(pkcs8);
  if (!alg) throw new TrustFormatError("not an Ed25519 or ECDSA P-256 private key (PKCS#8)");
  return subtle().importKey("pkcs8", ab(pkcs8), keyParams(alg), extractable, ["sign"]);
}

/** Imports a raw 32-byte seed (golden-vector tests). */
export function importSeed(seed: Uint8Array, extractable = false): Promise<CryptoKey> {
  if (seed.length !== 32) throw new TrustFormatError("Ed25519 seed must be 32 bytes");
  const der = new Uint8Array(PKCS8_ED25519_PREFIX.length + 32);
  der.set(PKCS8_ED25519_PREFIX);
  der.set(seed, PKCS8_ED25519_PREFIX.length);
  return importPrivateKey(der, extractable);
}

/**
 * The pinned public key of an extractable private key, through its JWK.
 * The public half is re-imported as a key of its own so that the pinned
 * form comes from `exportPublicKey` for both algorithms, rather than being
 * assembled a second time here from `x` (and, for P-256, `y`).
 */
async function publicOfPrivate(privateKey: CryptoKey): Promise<Uint8Array> {
  const alg = keyAlgorithm(privateKey);
  const jwk = await subtle().exportKey("jwk", privateKey);
  if (!jwk.x || (alg === "p256" && !jwk.y)) throw new Error("private key has no public part");
  const pub: JsonWebKey =
    alg === "ed25519"
      ? { kty: "OKP", crv: "Ed25519", x: jwk.x, ext: true }
      : { kty: "EC", crv: "P-256", x: jwk.x, y: jwk.y, ext: true };
  return exportPublicKey(await subtle().importKey("jwk", pub, keyParams(alg), true, ["verify"]));
}

export interface SignedCommit {
  version: number;
  sha256: Uint8Array;
  message: Uint8Array;
  signature: Uint8Array;
  /** `sys/loader/commit` body. */
  body: Uint8Array;
}

/**
 * `message` signed with `privateKey`, as the 64 raw bytes the device
 * verifies: Ed25519 R||S, or P-256 r||s — WebCrypto's ECDSA already answers
 * in the raw form the contract wants, so there is no DER to unwrap. The
 * algorithm comes from the key, which makes this the one place in the app
 * that maps a signing key to a WebCrypto sign call.
 */
export async function signMessage(privateKey: CryptoKey, message: Uint8Array): Promise<Uint8Array> {
  const alg = keyAlgorithm(privateKey);
  const signature = new Uint8Array(await subtle().sign(alg === "ed25519" ? ED25519 : P256_SIGN, privateKey, ab(message)));
  // A short or DER-wrapped signature would be refused by the device with
  // the same `Denied` as a wrong key, so say which it was here instead.
  if (signature.length !== SIGNATURE_LEN) {
    throw new Error(`expected a ${SIGNATURE_LEN}-byte ${alg} signature, got ${signature.length} bytes`);
  }
  return signature;
}

export async function signImage(privateKey: CryptoKey, image: Uint8Array, version: number): Promise<SignedCommit> {
  const digest = await sha256(image);
  const message = signedMessage(image.length, version, digest);
  if (message.length !== MESSAGE_LEN) throw new Error("bad message length");
  const signature = await signMessage(privateKey, message);
  return { version, sha256: digest, message, signature, body: commitBody(version, signature) };
}

// P-256 (secp256r1) field prime and curve coefficient b, for decompressing
// a pinned key (WebCrypto's raw import takes the uncompressed point).
const P256_P = 0xffffffff00000001000000000000000000000000ffffffffffffffffffffffffn;
const P256_B = 0x5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604bn;

function modPow(base: bigint, exp: bigint, m: bigint): bigint {
  let r = 1n;
  let b = base % m;
  let e = exp;
  while (e > 0n) {
    if (e & 1n) r = (r * b) % m;
    b = (b * b) % m;
    e >>= 1n;
  }
  return r;
}

function bytesToBig(b: Uint8Array): bigint {
  return b.reduce((acc, x) => (acc << 8n) | BigInt(x), 0n);
}

function bigTo32(n: bigint): Uint8Array {
  const out = new Uint8Array(32);
  let v = n;
  for (let i = 31; i >= 0; i--) {
    out[i] = Number(v & 0xffn);
    v >>= 8n;
  }
  return out;
}

/**
 * The compressed SEC1 form (33 bytes, 02/03||x) of an uncompressed P-256
 * public key (65 bytes, 04||x||y): the prefix records the parity of y,
 * which is all `decompressP256` needs to recover it. Null for anything that
 * is not an uncompressed point.
 *
 * The point is not re-checked against the curve: it comes either from
 * WebCrypto's own export or from `decompressP256`, both of which only
 * produce curve points, and an x that is not on the curve fails the next
 * decompression — before any device sees it.
 */
export function compressP256(point: Uint8Array): Uint8Array | null {
  if (point.length !== P256_POINT_LEN || point[0] !== 4) return null;
  const out = new Uint8Array(P256_KEY_LEN);
  out[0] = 2 + (point[P256_POINT_LEN - 1] & 1);
  out.set(point.subarray(1, 33), 1);
  return out;
}

/**
 * The uncompressed SEC1 form (65 bytes, 04||x||y) of a compressed P-256
 * public key (33 bytes, 02/03||x); null if x is not on the curve.
 */
export function decompressP256(key: Uint8Array): Uint8Array | null {
  if (keyKind(key) !== "p256") return null;
  const x = bytesToBig(key.subarray(1));
  if (x >= P256_P) return null;
  const rhs = (((x * x) % P256_P) * x - 3n * x + P256_B) % P256_P;
  const c = (rhs + P256_P) % P256_P;
  // p = 3 (mod 4): the square root is c^((p+1)/4), if one exists.
  let y = modPow(c, (P256_P + 1n) / 4n, P256_P);
  if ((y * y) % P256_P !== c) return null;
  if (Number(y & 1n) !== (key[0] & 1)) y = P256_P - y;
  const out = new Uint8Array(P256_POINT_LEN);
  out[0] = 4;
  out.set(key.subarray(1), 1);
  out.set(bigTo32(y), 33);
  return out;
}

/**
 * Whether `signature` (64 bytes) over `message` verifies against the
 * pinned `publicKey`, with the key's own algorithm: Ed25519 for a 32-byte
 * key, ECDSA P-256 / SHA-256 over raw r||s for a 33-byte one.
 */
export async function verifySignature(publicKey: Uint8Array, message: Uint8Array, signature: Uint8Array): Promise<boolean> {
  try {
    switch (keyKind(publicKey)) {
      case "ed25519": {
        const k = await subtle().importKey("raw", ab(publicKey), ED25519, true, ["verify"]);
        return await subtle().verify(ED25519, k, ab(signature), ab(message));
      }
      case "p256": {
        const point = decompressP256(publicKey);
        if (!point || signature.length !== SIGNATURE_LEN) return false;
        const k = await subtle().importKey("raw", ab(point), P256, true, ["verify"]);
        return await subtle().verify(P256_SIGN, k, ab(signature), ab(message));
      }
      default:
        return false;
    }
  } catch {
    return false;
  }
}

// ---- backup file

/** The `algorithm` tag of a backup file, one per `KeyAlgorithm`. Spelled as
 * the algorithm is named on the wire elsewhere, not as the TypeScript
 * union, because the file is read by people and by other tools. */
export type BackupAlgorithm = "Ed25519" | "ECDSA-P256";

function backupAlgorithm(alg: KeyAlgorithm): BackupAlgorithm {
  return alg === "ed25519" ? "Ed25519" : "ECDSA-P256";
}

export interface BackupFile {
  format: typeof BACKUP_FORMAT;
  /**
   * Still 1 now that P-256 is a choice: `algorithm` is the discriminator and
   * every other field keeps its meaning, so a file written before P-256
   * existed is a valid version-1 file, and a reader that predates P-256
   * refuses a P-256 file on its unknown `algorithm` tag rather than
   * mis-reading it. Bumping the version would instead make every old reader
   * refuse every new file, including the Ed25519 ones it understands.
   */
  version: 1;
  algorithm: BackupAlgorithm;
  /** Raw public key, hex, in the pinned form: 64 digits for Ed25519, 66 for
   * the compressed P-256 point. */
  public_key: string;
  fingerprint: string;
  created: string;
  kdf: { name: "PBKDF2"; hash: "SHA-256"; iterations: number; salt: string };
  cipher: { name: "AES-GCM"; iv: string; ciphertext: string };
}

export class BackupError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "BackupError";
  }
}

function toBase64(b: Uint8Array): string {
  let s = "";
  for (const x of b) s += String.fromCodePoint(x);
  return btoa(s);
}

function fromBase64(s: string): Uint8Array {
  return Uint8Array.from(atob(s), (c) => c.codePointAt(0) ?? 0);
}

async function wrappingKey(passphrase: string, salt: Uint8Array, iterations: number): Promise<CryptoKey> {
  const base = await subtle().importKey("raw", ab(new TextEncoder().encode(passphrase)), "PBKDF2", false, ["deriveKey"]);
  return subtle().deriveKey(
    { name: "PBKDF2", hash: "SHA-256", salt: ab(salt), iterations },
    base,
    { name: "AES-GCM", length: 256 },
    false,
    ["encrypt", "decrypt"],
  );
}

export interface BackupOptions {
  iterations?: number;
  /** Creation time recorded in the file; defaults to now. */
  now?: Date;
}

/** Encrypts an extractable private key into a backup file; the key's own
 * algorithm becomes the file's `algorithm` tag. */
export async function createBackup(
  privateKey: CryptoKey,
  passphrase: string,
  opts: BackupOptions = {},
): Promise<BackupFile> {
  if (passphrase.length < MIN_PASSPHRASE) throw new BackupError(`passphrase must be at least ${MIN_PASSPHRASE} characters`);
  const iterations = opts.iterations ?? PBKDF2_MIN_ITERATIONS;
  if (iterations < PBKDF2_MIN_ITERATIONS) throw new BackupError(`PBKDF2 needs at least ${PBKDF2_MIN_ITERATIONS} iterations`);
  if (!privateKey.extractable) throw new BackupError("only a freshly generated key can be backed up");
  const pkcs8 = new Uint8Array(await subtle().exportKey("pkcs8", privateKey));
  const pub = await publicOfPrivate(privateKey);
  const salt = crypto.getRandomValues(new Uint8Array(16));
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const k = await wrappingKey(passphrase, salt, iterations);
  const ct = new Uint8Array(await subtle().encrypt({ name: "AES-GCM", iv: ab(iv), additionalData: ab(pub) }, k, ab(pkcs8)));
  pkcs8.fill(0);
  return {
    format: BACKUP_FORMAT,
    version: 1,
    algorithm: backupAlgorithm(keyAlgorithm(privateKey)),
    public_key: toHex(pub),
    fingerprint: await fingerprint(pub),
    created: (opts.now ?? new Date()).toISOString(),
    kdf: { name: "PBKDF2", hash: "SHA-256", iterations, salt: toBase64(salt) },
    cipher: { name: "AES-GCM", iv: toBase64(iv), ciphertext: toBase64(ct) },
  };
}

/** Validates the shape of a parsed backup file. */
export function parseBackup(json: unknown): BackupFile {
  const f = json as Partial<BackupFile> | null;
  const bad = (what: string) => new BackupError(`not a middleware signing-key backup: ${what}`);
  if (!f || typeof f !== "object" || f.format !== BACKUP_FORMAT) throw bad("wrong format tag");
  if (f.version !== 1) throw bad(`unsupported version ${String(f.version)}`);
  const tag = f.algorithm;
  if (tag !== "Ed25519" && tag !== "ECDSA-P256") throw bad(`algorithm ${String(tag)} is not Ed25519 or ECDSA-P256`);
  // The public key is recorded in the pinned form, so its length is fixed by
  // the tag: anything else means the two disagree and the file is not ours.
  const digits = (tag === "Ed25519" ? PUBLIC_KEY_LEN : P256_KEY_LEN) * 2;
  if (typeof f.public_key !== "string" || f.public_key.length !== digits) throw bad("public_key");
  const kdf = f.kdf;
  if (!kdf || kdf.name !== "PBKDF2" || kdf.hash !== "SHA-256" || typeof kdf.salt !== "string") throw bad("kdf");
  if (!Number.isInteger(kdf.iterations) || kdf.iterations < PBKDF2_MIN_ITERATIONS || kdf.iterations > PBKDF2_MAX_ITERATIONS) {
    throw bad(`kdf iterations ${String(kdf.iterations)}`);
  }
  const c = f.cipher;
  if (!c || c.name !== "AES-GCM" || typeof c.iv !== "string" || typeof c.ciphertext !== "string") throw bad("cipher");
  return f as BackupFile;
}

export function parseBackupText(text: string): BackupFile {
  let json: unknown;
  try {
    json = JSON.parse(text);
  } catch {
    throw new BackupError("not a middleware signing-key backup: not JSON");
  }
  return parseBackup(json);
}

export interface RestoredKey {
  /** Non-extractable. */
  privateKey: CryptoKey;
  publicKey: Uint8Array;
}

/** Decrypts a backup and returns a non-extractable re-import of the key. */
export async function restoreBackup(file: BackupFile, passphrase: string): Promise<RestoredKey> {
  const f = parseBackup(file);
  let pub: Uint8Array;
  let salt: Uint8Array;
  let iv: Uint8Array;
  let ct: Uint8Array;
  try {
    pub = fromHex(f.public_key);
    salt = fromBase64(f.kdf.salt);
    iv = fromBase64(f.cipher.iv);
    ct = fromBase64(f.cipher.ciphertext);
  } catch {
    throw new BackupError("backup file is corrupt (bad hex or base64)");
  }
  const k = await wrappingKey(passphrase, salt, f.kdf.iterations);
  let pkcs8: Uint8Array;
  try {
    pkcs8 = new Uint8Array(await subtle().decrypt({ name: "AES-GCM", iv: ab(iv), additionalData: ab(pub) }, k, ab(ct)));
  } catch {
    throw new BackupError("wrong passphrase, or the backup file was modified");
  }
  try {
    // Extractable only long enough to confirm the public half. The import
    // reads its algorithm out of the PKCS#8, so a file whose `algorithm`
    // tag disagrees with its ciphertext fails this comparison (the two
    // pinned forms differ in length) instead of restoring a key that
    // cannot sign for the device named by `public_key`.
    const check = await importPrivateKey(pkcs8, true);
    const derived = await publicOfPrivate(check);
    if (toHex(derived) !== toHex(pub)) throw new BackupError("backup private key does not match its public key");
    return { privateKey: await importPrivateKey(pkcs8, false), publicKey: pub };
  } finally {
    pkcs8.fill(0);
  }
}

export interface NewKey {
  /** Non-extractable. */
  privateKey: CryptoKey;
  publicKey: Uint8Array;
  backup: BackupFile;
}

/**
 * Generates a key pair, encrypts the private key into a backup under
 * `passphrase`, and returns a non-extractable re-import. The extractable
 * copy exists only inside this call. `algorithm` defaults to Ed25519:
 * P-256 is for a fleet whose devices are already pinned to P-256 keys.
 */
export async function createSigningKey(
  passphrase: string,
  opts: BackupOptions & { algorithm?: KeyAlgorithm } = {},
): Promise<NewKey> {
  const pair = await generateKeyPair(true, opts.algorithm ?? "ed25519");
  const backup = await createBackup(pair.privateKey, passphrase, opts);
  const pkcs8 = new Uint8Array(await subtle().exportKey("pkcs8", pair.privateKey));
  try {
    return {
      privateKey: await importPrivateKey(pkcs8, false),
      publicKey: await exportPublicKey(pair.publicKey),
      backup,
    };
  } finally {
    pkcs8.fill(0);
  }
}
