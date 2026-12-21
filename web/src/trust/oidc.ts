// The OAuth 2.0 Device Authorization Grant (RFC 8628) from a page, so the
// browser that holds the enrolling key can get the bearer token
// `POST /api/enroll` wants.
//
// The authoritative implementation is `tools/mwctl/src/auth.rs`; the client
// id, the scopes, the grant type, the polling rules and the URL rule are
// taken from it rather than invented, because the page signs in as the same
// public client against the same provider.
//
// The device grant, and not authorization-code + PKCE, for two reasons. The
// committed demo provider (`scripts/demo/idp.py`) advertises only
// `device_code` and `refresh_token` and has no authorization endpoint, so it
// is the only in-page sign-in that configuration can support
// (`web/docs/browser-enrolment.md`). And a device login needs no redirect
// URI registered for whatever origin the page is served from.
//
// Nothing here is written to `localStorage` or `sessionStorage`. The access
// token lives in an `OidcSession` field for the life of the page, and the
// refresh token in the provider's answer is deliberately dropped on the
// floor. The reason is the signing key: the page's P-256 key is
// non-extractable precisely so that script running on this origin cannot
// take it away, and a refresh token in web storage is readable by exactly
// that script -- it would be a long-lived credential for minting new
// certificates, which is a worse exposure than the key the design went to
// trouble to protect. A sign-in that ends when the tab closes is the price,
// and it is the right one for a page an operator opens to enrol a tool.

/** The public client mwctl -- and this page -- signs in as. */
export const DEFAULT_CLIENT_ID = "mwctl";
/** The scopes asked for: the services check the email. */
export const SCOPE = "openid email";
/**
 * The scope `OidcConfig.offline` adds. A page has nowhere safe to keep the
 * refresh token it buys (see the module comment), so this exists to mirror
 * `auth.rs` and for a caller that knows what it is doing; the refresh token
 * is still discarded.
 */
export const OFFLINE_SCOPE = "offline_access";
/** RFC 8628's grant type. */
export const DEVICE_GRANT = "urn:ietf:params:oauth:grant-type:device_code";
/** The longest `expires_in` believed (seconds): a day. */
export const MAX_EXPIRES_IN = 86_400;
/** The longest polling interval (seconds), `slow_down` included. */
export const MAX_INTERVAL = 60;
/** The polling interval a provider that names none gets (seconds). */
export const DEFAULT_INTERVAL = 5;
/** An access token this close to expiry (seconds) is no longer handed out. */
export const EARLY = 30;

/** A sign-in that could not be made, or could not be used. */
export class OidcError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "OidcError";
  }
}

/** Which provider and client. */
export interface OidcConfig {
  /** The issuer URL, e.g. `$MW_AUTH_ISSUER`. A trailing `/` is trimmed. */
  issuer: string;
  /** The public client; [`DEFAULT_CLIENT_ID`] when unset. */
  clientId?: string;
  /** Ask for [`OFFLINE_SCOPE`] as well. */
  offline?: boolean;
}

/**
 * What to show the operator so they can approve the sign-in. Times are Unix
 * **milliseconds** (`Date.now()`), which is the page's clock; `interval` is
 * in **seconds**, which is the provider's unit and the one
 * [`MAX_INTERVAL`] bounds.
 */
export interface DevicePrompt {
  userCode: string;
  verificationUri: string;
  verificationUriComplete?: string;
  expiresAt: number;
  interval: number;
}

/** The two endpoints a device login uses. */
export interface Endpoints {
  device: string;
  token: string;
}

/**
 * `https://` with a host, or `http://` to this machine only. Mirrors
 * `auth.rs`'s `check_url`: a token must not be posted over plain HTTP, and
 * the one exception is a local provider in front of a test.
 */
export function urlOk(url: string): boolean {
  if (url.startsWith("https://")) {
    const rest = url.slice("https://".length);
    if (rest.length > 0 && !rest.startsWith("/")) return true;
  }
  if (url.startsWith("http://")) {
    const rest = url.slice("http://".length);
    const authority = rest.split("/")[0];
    const colon = authority.lastIndexOf(":");
    const host = colon === -1 ? authority : authority.slice(0, colon);
    if (!authority.includes("@") && (host === "localhost" || host === "127.0.0.1")) return true;
  }
  return false;
}

/** [`urlOk`], as the check that refuses. */
export function checkUrl(url: string): void {
  if (!urlOk(url)) {
    throw new OidcError(`'${url}' is not an https URL (plain http is allowed only to localhost)`);
  }
}

/** `application/x-www-form-urlencoded` of `pairs`, space as `+`. */
export function form(pairs: readonly (readonly [string, string])[]): string {
  const enc = (s: string): string => {
    let out = "";
    for (const b of new TextEncoder().encode(s)) {
      // Unreserved per RFC 3986, decided on the byte: no one-character
      // string and no regex per byte.
      const unreserved =
        (b >= 0x41 && b <= 0x5a) || // A-Z
        (b >= 0x61 && b <= 0x7a) || // a-z
        (b >= 0x30 && b <= 0x39) || // 0-9
        b === 0x2d || // -
        b === 0x2e || // .
        b === 0x5f || // _
        b === 0x7e; // ~
      if (unreserved) out += String.fromCodePoint(b);
      else if (b === 0x20) out += "+";
      else out += `%${b.toString(16).toUpperCase().padStart(2, "0")}`;
    }
    return out;
  };
  return pairs.map(([k, v]) => `${enc(k)}=${enc(v)}`).join("&");
}

/**
 * `s` without its trailing slashes.
 *
 * A loop rather than `replace(/\/+$/, "")`: that pattern backtracks
 * super-linearly on a long run of slashes, and both callers here hand it
 * a string that came off the network or out of a configuration field.
 */
export function trimTrailingSlashes(s: string): string {
  let end = s.length;
  while (end > 0 && s[end - 1] === "/") end -= 1;
  return s.slice(0, end);
}

function issuerOf(cfg: OidcConfig): string {
  const issuer = trimTrailingSlashes(cfg.issuer);
  checkUrl(issuer);
  return issuer;
}

function clientOf(cfg: OidcConfig): string {
  return cfg.clientId && cfg.clientId.length > 0 ? cfg.clientId : DEFAULT_CLIENT_ID;
}

/** A JSON object, or null for anything else (an empty or HTML answer). */
type Answer = Record<string, unknown> | null;

function field(answer: Answer, key: string): string | null {
  const v = answer?.[key];
  return typeof v === "string" && v.length > 0 ? v : null;
}

function seconds(answer: Answer, key: string, fallback: number): number {
  const v = answer?.[key];
  if (typeof v !== "number" || !Number.isFinite(v) || v < 0) return fallback;
  return Math.min(Math.floor(v), MAX_EXPIRES_IN);
}

/** An error answer as text: the code and description, never a token. */
function providerError(status: number, answer: Answer): string {
  const e = field(answer, "error");
  const d = field(answer, "error_description");
  if (e && d) return `the provider answered ${e}: ${d}`;
  if (e) return `the provider answered ${e}`;
  return `the provider answered HTTP ${status}`;
}

async function readJson(res: Response): Promise<Answer> {
  const text = await res.text();
  try {
    const value = JSON.parse(text) as unknown;
    return typeof value === "object" && value !== null ? (value as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

async function postForm(
  f: typeof fetch,
  url: string,
  pairs: readonly (readonly [string, string])[],
  what: string,
): Promise<{ status: number; answer: Answer }> {
  let res: Response;
  try {
    res = await f(url, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded", Accept: "application/json" },
      body: form(pairs),
    });
  } catch (e) {
    // From a page this is also what a missing CORS header looks like: the
    // browser will not let script see the answer, so say both.
    throw new OidcError(
      `${what} at ${url} could not be reached (${message(e)}); a provider reached from a page must allow ` +
        `this origin as a CORS web origin for the client`,
    );
  }
  return { status: res.status, answer: await readJson(res) };
}

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/**
 * The provider's endpoints for `cfg`, from its discovery document. The
 * document must name `cfg.issuer` as its issuer: that is what ties the
 * endpoints a page was handed to the issuer its operator configured.
 */
export async function discover(cfg: OidcConfig, f: typeof fetch = fetch): Promise<Endpoints> {
  const issuer = issuerOf(cfg);
  const url = `${issuer}/.well-known/openid-configuration`;
  let res: Response;
  try {
    res = await f(url, { headers: { Accept: "application/json" } });
  } catch (e) {
    throw new OidcError(
      `discovery at ${url} could not be reached (${message(e)}); a provider reached from a page must allow ` +
        `this origin as a CORS web origin for the client`,
    );
  }
  if (res.status !== 200) throw new OidcError(`discovery at ${url} answered HTTP ${res.status}`);
  const doc = await readJson(res);
  const said = field(doc, "issuer");
  if (said === null) throw new OidcError("the discovery document names no issuer");
  if (trimTrailingSlashes(said) !== issuer) {
    throw new OidcError(`the discovery document is for issuer '${said}', not '${issuer}'`);
  }
  const device = field(doc, "device_authorization_endpoint");
  if (device === null) {
    throw new OidcError(
      "the provider offers no device login: enable the OAuth 2.0 Device Authorization Grant on the client",
    );
  }
  const token = field(doc, "token_endpoint");
  if (token === null) throw new OidcError("the discovery document has no token_endpoint");
  checkUrl(device);
  checkUrl(token);
  return { device, token };
}

/**
 * Asks the provider for a device code. Returns what to show the operator
 * and the device code to poll with -- which is a credential, so it is not
 * part of the prompt a caller may put in the DOM.
 */
export async function startDeviceLogin(
  cfg: OidcConfig,
  ep: Endpoints,
  f: typeof fetch = fetch,
  now: () => number = Date.now,
): Promise<{ prompt: DevicePrompt; deviceCode: string }> {
  // One scope string, built here: a provider that does not offer the offline
  // scope to this client refuses the whole request with invalid_scope, which
  // is the right answer and not a quiet downgrade.
  const scope = cfg.offline ? `${SCOPE} ${OFFLINE_SCOPE}` : SCOPE;
  const { status, answer } = await postForm(
    f,
    ep.device,
    [
      ["client_id", clientOf(cfg)],
      ["scope", scope],
    ],
    "device login",
  );
  if (status < 200 || status >= 300) throw new OidcError(providerError(status, answer));
  const deviceCode = field(answer, "device_code");
  if (deviceCode === null) throw new OidcError("the device login answer has no device_code");
  const userCode = field(answer, "user_code");
  if (userCode === null) throw new OidcError("the device login answer has no user_code");
  const verificationUri = field(answer, "verification_uri");
  if (verificationUri === null) throw new OidcError("the device login answer has no verification_uri");
  checkUrl(verificationUri);
  const complete = field(answer, "verification_uri_complete");
  const interval = Math.min(Math.max(seconds(answer, "interval", DEFAULT_INTERVAL), 1), MAX_INTERVAL);
  const prompt: DevicePrompt = {
    userCode,
    verificationUri,
    expiresAt: now() + seconds(answer, "expires_in", 600) * 1000,
    interval,
  };
  if (complete !== null && urlOk(complete)) prompt.verificationUriComplete = complete;
  return { prompt, deviceCode };
}

/** What one poll of the token endpoint means. */
type Poll =
  | { kind: "done"; accessToken: string; expiresAt: number }
  | { kind: "pending" }
  | { kind: "slow-down" }
  | { kind: "failed"; why: string };

/** The tokens in a successful token response received at `now` (ms). */
function tokens(answer: Answer, now: number): Poll {
  const accessToken = field(answer, "access_token");
  if (accessToken === null) return { kind: "failed", why: "the token response has no access_token" };
  const type = field(answer, "token_type");
  if (type !== null && type.toLowerCase() !== "bearer") {
    return { kind: "failed", why: `the token is of type '${type}', not Bearer` };
  }
  // The refresh token, if the provider sent one, is read and not kept: see
  // the module comment.
  return { kind: "done", accessToken, expiresAt: now + seconds(answer, "expires_in", 60) * 1000 };
}

const EXPIRED = "the code expired before it was approved; sign in again";

function pollOutcome(status: number, answer: Answer, now: number): Poll {
  if (status >= 200 && status < 300) return tokens(answer, now);
  switch (field(answer, "error")) {
    case "authorization_pending":
      return { kind: "pending" };
    case "slow_down":
      return { kind: "slow-down" };
    case "access_denied":
      return { kind: "failed", why: "the sign-in was refused" };
    case "expired_token":
      return { kind: "failed", why: EXPIRED };
    default:
      return { kind: "failed", why: providerError(status, answer) };
  }
}

/** How a device login measures time and waits; injected by the tests. */
export interface PollOptions {
  fetch?: typeof fetch;
  /** Unix milliseconds. */
  now?: () => number;
  sleep?: (ms: number) => Promise<void>;
}

/**
 * Polls the token endpoint until the operator approves the sign-in, the code
 * expires or the provider refuses. `authorization_pending` keeps waiting;
 * `slow_down` adds five seconds to the interval (RFC 8628 3.5).
 */
export async function pollForToken(
  cfg: OidcConfig,
  ep: Endpoints,
  deviceCode: string,
  prompt: DevicePrompt,
  opts: PollOptions = {},
): Promise<{ accessToken: string; expiresAt: number }> {
  const f = opts.fetch ?? fetch;
  const now = opts.now ?? Date.now;
  const sleep = opts.sleep ?? ((ms: number) => new Promise<void>((done) => setTimeout(done, ms)));
  let interval = prompt.interval;
  for (;;) {
    // Checked before the wait, as mwctl does: an expired code is answered
    // now and not one interval from now.
    if (now() >= prompt.expiresAt) throw new OidcError(EXPIRED);
    await sleep(interval * 1000);
    const { status, answer } = await postForm(
      f,
      ep.token,
      [
        ["grant_type", DEVICE_GRANT],
        ["device_code", deviceCode],
        ["client_id", clientOf(cfg)],
      ],
      "token",
    );
    const out = pollOutcome(status, answer, now());
    switch (out.kind) {
      case "done":
        return { accessToken: out.accessToken, expiresAt: out.expiresAt };
      case "pending":
        break;
      case "slow-down":
        interval = Math.min(interval + 5, MAX_INTERVAL);
        break;
      case "failed":
        throw new OidcError(out.why);
    }
  }
}

/**
 * One page's sign-in, held in memory for the life of the page, whose
 * [`token`] is what [`enroll`](./enroll) wants for its `token` callback.
 *
 * Nothing is persisted, so a reload is a new sign-in. That is on purpose
 * (see the module comment): the alternative is a credential in web storage
 * that any script on this origin can read.
 */
export class OidcSession {
  private readonly cfg: OidcConfig;
  private access: string | null = null;
  private expiresAt = 0;
  private clock: () => number = Date.now;

  constructor(cfg: OidcConfig) {
    // Checked here so a bad issuer is a mistake at construction and not
    // half way through a sign-in the operator has started.
    this.cfg = { ...cfg, issuer: issuerOf(cfg) };
  }

  /**
   * Discovers, asks for a device code, hands it to `show` and polls. `show`
   * is where the page puts the code and the URL in front of the operator.
   */
  async signIn(show: (p: DevicePrompt) => void, opts: PollOptions = {}): Promise<void> {
    const f = opts.fetch ?? fetch;
    // The clock the session will judge its own token by is the one the
    // sign-in used, so an injected clock stays injected.
    this.clock = opts.now ?? Date.now;
    const ep = await discover(this.cfg, f);
    const { prompt, deviceCode } = await startDeviceLogin(this.cfg, ep, f, this.clock);
    show(prompt);
    const got = await pollForToken(this.cfg, ep, deviceCode, prompt, opts);
    this.access = got.accessToken;
    this.expiresAt = got.expiresAt;
  }

  /** Whether there is a token that is still worth sending. */
  get signedIn(): boolean {
    return this.access !== null && this.clock() < this.expiresAt - EARLY * 1000;
  }

  /**
   * The bearer token. Throws rather than returning a token that is about to
   * expire mid-request: there is no refresh token to renew it with, so the
   * honest answer is that the operator must sign in again.
   */
  token(): Promise<string> {
    if (this.access === null) {
      return Promise.reject(new OidcError(`not signed in to ${this.cfg.issuer}: sign in first`));
    }
    if (!this.signedIn) {
      return Promise.reject(
        new OidcError(
          `the sign-in to ${this.cfg.issuer} has expired: sign in again (this page keeps no refresh token)`,
        ),
      );
    }
    return Promise.resolve(this.access);
  }

  /** Forgets the token. The provider's session is not revoked: revoking it
   * needs the refresh token, which this page never kept. */
  signOut(): void {
    this.access = null;
    this.expiresAt = 0;
  }
}
