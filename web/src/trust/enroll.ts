// `POST $MW_ADMIN_URL/api/enroll` from a page: a mesh certificate for the
// key this browser holds.
//
// The authoritative implementation is `tools/mwctl/src/enroll.rs` -- the
// body, the headers, the answer's shape and every error sentence come from
// it, because the server on the other end is the same one.
//
// The order matters and is the Rust order: every check that can be made
// without the network is made first (so a name the server would refuse costs
// no sign-in and no signature), then the request is built, then the token is
// asked for, then the POST.
//
// The one thing a page has to do differently is remember. A retry must send
// the **same** request bytes under the **same** `request_id`: ECDSA is
// randomised, so signing the same name twice gives two different requests,
// and the server matches a repeated id against the exact `(cn, csr)` it
// signed -- a different one gets HTTP 409. mwctl keeps `request-id` and
// `csr` in the output directory; a page keeps them together in an
// [`EnrollStore`] (`localStorage` by default), and they are written as one
// entry so a reload can never find one without the other.
//
// A cross-origin POST additionally needs CORS on the admin server: the
// committed demo server sets no `Access-Control-Allow-*` header and has no
// `OPTIONS` handler, so the preflight fails and `fetch` rejects without the
// page ever seeing a status. That is why the transport error below names
// CORS; `web/docs/browser-enrolment.md` has the evidence.

import { type CsrSigner, buildCsr, dnsNameOk, nodeCnOk, toolCnOk } from "./csr";
import { checkUrl, trimTrailingSlashes } from "./oidc";

/** The endpoint on the admin server. */
export const PATH = "/api/enroll";
/** The longest answer read (certificates are ~1 kB). */
export const MAX_ANSWER = 64 * 1024;

/**
 * What kind of certificate to ask for. The server decides what each one may
 * carry; these names are its vocabulary.
 */
export type Profile = "node" | "tool" | "router";

/**
 * Why an enrolment did not produce a certificate. `denied` tells a refusal
 * of this sign-in (401, 403) from a failure that may be worth retrying.
 */
export class EnrollError extends Error {
  readonly denied: boolean;
  readonly status?: number;

  constructor(message: string, denied = false, status?: number) {
    super(message);
    this.name = "EnrollError";
    this.denied = denied;
    if (status !== undefined) this.status = status;
  }
}

/**
 * Where the request id and the request itself are kept between attempts.
 * Injectable because `localStorage` is neither present nor writable
 * everywhere a test runs -- and because a page may well want this in
 * IndexedDB beside the key.
 */
export interface EnrollStore {
  get(key: string): string | null;
  set(key: string, value: string): void;
}

/** What to enrol. */
export interface EnrollRequest {
  profile: Profile;
  cn: string;
  /** The DNS names it must be valid for (a router's SANs). */
  dns?: string[];
  /** The admin server's base URL, e.g. `$MW_ADMIN_URL`. */
  url: string;
}

/** What enrolment produced. */
export interface Issued {
  /** The chain the holder presents: the leaf, then the CA the server sent. */
  chain: string;
  /** What the server says to trust. */
  ca: string;
  /** The serial as the server reported it, or `"unknown"`. */
  serial: string;
  /** The request's id, which a retry reuses. */
  requestId: string;
}

/** How the flow reaches the network, the clock and the store. */
export interface EnrollOptions {
  store?: EnrollStore;
  fetch?: typeof fetch;
  uuid?: () => string;
}

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/**
 * Whether `cn` is a name of this profile. The same rule as `mw-pki`'s
 * `client_cn_ok` and the admin server's, checked here so a name it would
 * refuse never costs a sign-in round trip -- and so the mistake is named on
 * the spot.
 */
export function cnOk(profile: Profile, cn: string): boolean {
  switch (profile) {
    case "node":
      return nodeCnOk(cn);
    case "tool":
      return toolCnOk(cn);
    // The router is named by the endpoint operators connect to, and the
    // server's own allowlist says which names it issues.
    case "router":
      return dnsNameOk(cn);
  }
}

/** What a name of this profile looks like, for an error message. */
export function cnShape(profile: Profile): string {
  switch (profile) {
    case "node":
      return "kd240-<16 lowercase hex digits>";
    case "tool":
      return "tool-<id>, the id 1 to 63 of [a-z0-9-] starting with [a-z0-9], no trailing or doubled dash";
    case "router":
      return "the DNS name operators connect to, e.g. mesh.updates.example.com";
  }
}

/**
 * `req` with nothing left that can be checked without the network. Called
 * before the key is touched and before a token is asked for.
 */
export function check(req: EnrollRequest): void {
  const dns = req.dns ?? [];
  if (!cnOk(req.profile, req.cn)) {
    throw new EnrollError(`'${req.cn}' is not a ${req.profile} name: ${cnShape(req.profile)}`);
  }
  for (const n of dns) if (!dnsNameOk(n)) throw new EnrollError(`'${n}' is not a DNS name`);
  if (req.profile === "router" && dns.length === 0) {
    throw new EnrollError("a router certificate needs the names it is reached by: give at least one dns name");
  }
  // A client certificate is matched by its CN, not by a name in it.
  if (req.profile !== "router" && dns.length > 0) {
    throw new EnrollError(
      `dns applies to the router profile; a ${req.profile} certificate carries no DNS name`,
    );
  }
  try {
    checkUrl(req.url);
  } catch (e) {
    throw new EnrollError(message(e));
  }
}

/** Whether `s` is a lowercase hyphenated UUID, as the server requires. */
export function uuidOk(s: string): boolean {
  const groups = [8, 4, 4, 4, 12];
  const parts = s.split("-");
  return parts.length === groups.length && parts.every((p, i) => p.length === groups[i] && /^[0-9a-f]+$/.test(p));
}

/** Whether `pem` is one or more certificates and nothing else. */
export function certificatesOk(pem: string): boolean {
  const text = pem.trim();
  const begin = text.split("-----BEGIN CERTIFICATE-----").length - 1;
  const end = text.split("-----END CERTIFICATE-----").length - 1;
  return (
    text.startsWith("-----BEGIN CERTIFICATE-----") && text.endsWith("-----END CERTIFICATE-----") && begin === end
  );
}

/** The body of the POST, for the server and for the tests. */
export function enrollBody(req: EnrollRequest, csrPem: string, requestId: string): unknown {
  const body: Record<string, unknown> = {
    profile: req.profile,
    cn: req.cn,
    csr: csrPem,
    request_id: requestId,
  };
  if (req.dns && req.dns.length > 0) body.dns = req.dns;
  return body;
}

/**
 * The certificate in a successful answer. `chain` is what a TLS stack
 * presents: the leaf, then every CA certificate the server sent -- which
 * under the mesh's three layers is the issuing CA and the root, and the
 * intermediate is the one a verifier trusting only the root cannot do
 * without (`docs/pki-three-layer.md`).
 */
export function parseIssued(answer: unknown, requestId: string): Issued {
  const doc = typeof answer === "object" && answer !== null ? (answer as Record<string, unknown>) : {};
  const field = (k: string): string => {
    const v = doc[k];
    if (typeof v !== "string" || v.length === 0) {
      throw new EnrollError(`the admin server's answer has no ${k}`);
    }
    return v;
  };
  const certificate = field("certificate");
  const ca = field("ca");
  const serial = typeof doc.serial === "string" && doc.serial.length > 0 ? doc.serial : "unknown";
  for (const [what, pem] of [
    ["certificate", certificate],
    ["ca", ca],
  ] as const) {
    if (!certificatesOk(pem)) {
      throw new EnrollError(`the admin server's ${what} is not a PEM certificate`);
    }
  }
  return {
    chain: `${certificate.trimEnd()}\n${ca.trimEnd()}\n`,
    ca: `${ca.trimEnd()}\n`,
    serial,
    requestId,
  };
}

/**
 * The sentence for an answer that is not a certificate. The server's own
 * `error` field is used when it sent one; it never contains a token.
 */
function serverError(status: number, answer: unknown): EnrollError {
  const doc = typeof answer === "object" && answer !== null ? (answer as Record<string, unknown>) : {};
  const said = typeof doc.error === "string" ? doc.error.trim() : "";
  let text: string;
  if (said.length > 0) text = `the admin server refused: ${said}`;
  else if (status === 401 || status === 403) text = "the admin server refused this sign-in";
  else text = `the admin server answered HTTP ${status}`;
  if (status === 401) text += " (sign in again)";
  else if (status === 429) text += " (too many attempts; wait a minute)";
  else if (status === 503) text += " (enrolment is not configured there yet)";
  return new EnrollError(text, status === 401 || status === 403, status);
}

/** Where one enrolment's id and request live. One key, so they cannot part. */
export function storeKey(req: EnrollRequest): string {
  return `mw.enroll.${req.profile}.${req.cn}`;
}

/** `localStorage` as an [`EnrollStore`], if this page has one. */
export function localStore(): EnrollStore {
  let ls: Storage | undefined;
  try {
    ls = (globalThis as { localStorage?: Storage }).localStorage;
  } catch {
    // Reading `localStorage` itself throws where storage is blocked.
    ls = undefined;
  }
  if (!ls) {
    throw new EnrollError(
      "this page has no localStorage, so a retry could not send the same request again: pass a store",
    );
  }
  return {
    get: (key) => ls.getItem(key),
    set: (key, value) => ls.setItem(key, value),
  };
}

interface Kept {
  requestId: string;
  csr: string;
}

/**
 * The id and the request for this enrolment: the pair already in the store,
 * or a new pair written there. A retry must send the same bytes, because the
 * server matches a repeated `request_id` against the request it signed; a
 * fresh signature over the same name would be a different request to it.
 */
async function keptOrNew(
  req: EnrollRequest,
  signer: CsrSigner,
  store: EnrollStore,
  uuid: () => string,
): Promise<Kept> {
  const key = storeKey(req);
  const text = store.get(key);
  if (text !== null) {
    let kept: Partial<Kept> = {};
    try {
      kept = JSON.parse(text) as Partial<Kept>;
    } catch {
      kept = {};
    }
    if (typeof kept.requestId !== "string" || !uuidOk(kept.requestId)) {
      throw new EnrollError(`${key} does not hold a request id; clear it to start a new enrolment`);
    }
    if (typeof kept.csr !== "string" || !kept.csr.includes("BEGIN CERTIFICATE REQUEST")) {
      throw new EnrollError(`${key} does not hold a certificate request; clear it to make a new one`);
    }
    return { requestId: kept.requestId, csr: kept.csr };
  }
  const requestId = uuid();
  if (!uuidOk(requestId)) {
    throw new EnrollError(`'${requestId}' is not a lowercase hyphenated UUID, which the server requires`);
  }
  const csr = await buildCsr(req.cn, signer, req.dns);
  store.set(key, JSON.stringify({ requestId, csr }));
  return { requestId, csr };
}

/**
 * The whole flow: check the names, reuse or mint the request id and the
 * request, get a bearer token, POST, parse.
 *
 * `token` is called only once every local check has passed and the request
 * is made, so an operator is never asked to sign in for an enrolment that
 * cannot work. Its value is never stored and never put in an error message.
 * With [`OidcSession`](./oidc) that is `() => session.token()`.
 */
export async function enroll(
  req: EnrollRequest,
  signer: CsrSigner,
  token: () => Promise<string>,
  opts: EnrollOptions = {},
): Promise<Issued> {
  check(req);
  const store = opts.store ?? localStore();
  const f = opts.fetch ?? fetch;
  const uuid = opts.uuid ?? (() => crypto.randomUUID());
  const { requestId, csr } = await keptOrNew(req, signer, store, uuid);
  let bearer: string;
  try {
    bearer = await token();
  } catch (e) {
    throw e instanceof EnrollError ? e : new EnrollError(message(e));
  }
  const endpoint = `${trimTrailingSlashes(req.url)}${PATH}`;
  let res: Response;
  try {
    res = await f(endpoint, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${bearer}`,
        "Content-Type": "application/json",
        Accept: "application/json",
      },
      body: JSON.stringify(enrollBody(req, csr, requestId)),
    });
  } catch (e) {
    throw new EnrollError(
      `${endpoint} could not be reached (${message(e)}); a cross-origin enrolment needs CORS on the admin ` +
        `server -- an Access-Control-Allow-Origin header and an OPTIONS handler (web/docs/browser-enrolment.md)`,
    );
  }
  const bytes = await res.arrayBuffer();
  if (bytes.byteLength > MAX_ANSWER) {
    throw new EnrollError(`${endpoint} answered ${bytes.byteLength} bytes, more than enrolment reads`);
  }
  let answer: unknown = null;
  try {
    answer = JSON.parse(new TextDecoder().decode(bytes)) as unknown;
  } catch {
    answer = null;
  }
  if (res.status < 200 || res.status >= 300) throw serverError(res.status, answer);
  return parseIssued(answer, requestId);
}
