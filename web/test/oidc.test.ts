// The device authorization grant from a page, against a fake provider with
// an injected clock: discovery, the device request, the polling rules, and
// the two things that make this safe to do in a browser -- the token lives
// in memory only, and no URL that is not https carries it.
//
// The authority is `tools/mwctl/src/auth.rs`, whose constants and sentences
// this file pins.

import { afterEach, describe, expect, it } from "vitest";
import {
  DEFAULT_CLIENT_ID,
  DEVICE_GRANT,
  type Endpoints,
  MAX_EXPIRES_IN,
  MAX_INTERVAL,
  OFFLINE_SCOPE,
  OidcError,
  OidcSession,
  SCOPE,
  discover,
  form,
  pollForToken,
  startDeviceLogin,
  urlOk,
} from "../src/trust/oidc";

const ISSUER = "https://auth.example.com/realms/mesh";
const DISCOVERY = `${ISSUER}/.well-known/openid-configuration`;
const DEVICE = `${ISSUER}/protocol/openid-connect/auth/device`;
const TOKEN = `${ISSUER}/protocol/openid-connect/token`;
const EP: Endpoints = { device: DEVICE, token: TOKEN };

const doc = (over: Record<string, unknown> = {}) => ({
  issuer: ISSUER,
  device_authorization_endpoint: DEVICE,
  token_endpoint: TOKEN,
  ...over,
});

const deviceAnswer = (over: Record<string, unknown> = {}) => ({
  device_code: "DEV-CODE",
  user_code: "WDJB-MJHT",
  verification_uri: `${ISSUER}/device`,
  expires_in: 600,
  interval: 5,
  ...over,
});

interface Answer {
  status?: number;
  body?: unknown;
  text?: string;
}

interface Seen {
  url: string;
  method: string;
  headers: Headers;
  body: string;
}

/** A fake provider: one queue of answers per URL. */
function fakeIdp(routes: Record<string, Answer[]>): { f: typeof fetch; seen: Seen[] } {
  const queues: Record<string, Answer[]> = {};
  for (const [url, answers] of Object.entries(routes)) queues[url] = [...answers];
  const seen: Seen[] = [];
  const f = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    seen.push({ url, method: init?.method ?? "GET", headers: new Headers(init?.headers), body: String(init?.body ?? "") });
    const answer = queues[url]?.shift() ?? { status: 404, body: { error: "no such endpoint" } };
    const text = answer.text ?? JSON.stringify(answer.body ?? null);
    return new Response(text, { status: answer.status ?? 200 });
  }) as typeof fetch;
  return { f, seen };
}

/** A clock that only moves when the flow waits, so polling is exact. */
function clock(start = 1_700_000_000_000) {
  const sleeps: number[] = [];
  let t = start;
  return {
    sleeps,
    start,
    now: () => t,
    sleep: async (ms: number) => {
      sleeps.push(ms);
      t += ms;
    },
  };
}

/** A web storage that records every call and holds nothing. */
function storageSpy(): { calls: string[]; storage: Storage } {
  const calls: string[] = [];
  const note =
    (name: string) =>
    (...args: unknown[]): null => {
      calls.push(`${name}(${args.join(",")})`);
      return null;
    };
  const storage = {
    get length() {
      calls.push("length");
      return 0;
    },
    getItem: note("getItem"),
    setItem: note("setItem"),
    removeItem: note("removeItem"),
    clear: note("clear"),
    key: note("key"),
  } as unknown as Storage;
  return { calls, storage };
}

const planted: string[] = [];

/** Puts `value` on the global object for one test. */
function plant(name: string, value: unknown): void {
  (globalThis as Record<string, unknown>)[name] = value;
  planted.push(name);
}

afterEach(() => {
  for (const name of planted.splice(0)) delete (globalThis as Record<string, unknown>)[name];
});

describe("oidc: the device grant from a page", () => {
  it("uses the client, scopes and grant type mwctl uses", () => {
    // Taken from auth.rs, not invented: the page signs in as the same
    // public client against the same realm.
    expect(DEFAULT_CLIENT_ID).toBe("mwctl");
    expect(SCOPE).toBe("openid email");
    expect(OFFLINE_SCOPE).toBe("offline_access");
    expect(DEVICE_GRANT).toBe("urn:ietf:params:oauth:grant-type:device_code");
    expect(MAX_INTERVAL).toBe(60);
    expect(MAX_EXPIRES_IN).toBe(86_400);
  });

  it("discovers the endpoints the document names", async () => {
    const { f, seen } = fakeIdp({ [DISCOVERY]: [{ body: doc({ revocation_endpoint: `${ISSUER}/revoke` }) }] });
    expect(await discover({ issuer: ISSUER }, f)).toEqual({ device: DEVICE, token: TOKEN });
    expect(seen).toHaveLength(1);
    expect(seen[0].url).toBe(DISCOVERY);
    expect(seen[0].method).toBe("GET");
    expect(seen[0].headers.get("Accept")).toBe("application/json");
    // A trailing slash on the issuer is the same issuer, on both sides.
    const slashed = fakeIdp({ [DISCOVERY]: [{ body: doc({ issuer: `${ISSUER}/` }) }] });
    expect(await discover({ issuer: `${ISSUER}/` }, slashed.f)).toEqual(EP);
    expect(slashed.seen[0].url).toBe(DISCOVERY);
  });

  it("refuses a document that is for another issuer, or names none", async () => {
    const other = fakeIdp({ [DISCOVERY]: [{ body: doc({ issuer: "https://evil.example.com/realms/mesh" }) }] });
    await expect(discover({ issuer: ISSUER }, other.f)).rejects.toThrow(
      `the discovery document is for issuer 'https://evil.example.com/realms/mesh', not '${ISSUER}'`,
    );
    const none = fakeIdp({ [DISCOVERY]: [{ body: { token_endpoint: TOKEN } }] });
    await expect(discover({ issuer: ISSUER }, none.f)).rejects.toThrow("the discovery document names no issuer");
    const html = fakeIdp({ [DISCOVERY]: [{ text: "<html>not a provider</html>" }] });
    await expect(discover({ issuer: ISSUER }, html.f)).rejects.toThrow("the discovery document names no issuer");
    const gone = fakeIdp({ [DISCOVERY]: [{ status: 404, body: {} }] });
    await expect(discover({ issuer: ISSUER }, gone.f)).rejects.toThrow(
      `discovery at ${DISCOVERY} answered HTTP 404`,
    );
  });

  it("says what to turn on when the provider offers no device login", async () => {
    // The sentence is mwctl's, because it is the one that tells an operator
    // which Keycloak switch they are looking for.
    const { f } = fakeIdp({ [DISCOVERY]: [{ body: doc({ device_authorization_endpoint: undefined }) }] });
    await expect(discover({ issuer: ISSUER }, f)).rejects.toThrow(
      "the provider offers no device login: enable the OAuth 2.0 Device Authorization Grant on the client",
    );
    const noToken = fakeIdp({ [DISCOVERY]: [{ body: doc({ token_endpoint: undefined }) }] });
    await expect(discover({ issuer: ISSUER }, noToken.f)).rejects.toThrow(
      "the discovery document has no token_endpoint",
    );
    // An endpoint the document names must itself be https.
    const plain = fakeIdp({ [DISCOVERY]: [{ body: doc({ token_endpoint: "http://auth.example.com/token" }) }] });
    await expect(discover({ issuer: ISSUER }, plain.f)).rejects.toThrow("is not an https URL");
  });

  it("will not carry a token over plain http, except to this machine", async () => {
    const { f, seen } = fakeIdp({});
    await expect(discover({ issuer: "http://auth.example.com/realms/mesh" }, f)).rejects.toThrow(
      "'http://auth.example.com/realms/mesh' is not an https URL (plain http is allowed only to localhost)",
    );
    expect(seen.length, "nothing was fetched").toBe(0);
    expect(() => new OidcSession({ issuer: "ftp://auth.example.com" })).toThrow(OidcError);

    for (const ok of [
      "https://auth.example.com",
      "https://auth.example.com/realms/mesh",
      "http://localhost:8080/realms/mesh",
      "http://127.0.0.1:8080",
      "http://localhost",
    ]) {
      expect(urlOk(ok), ok).toBe(true);
    }
    for (const bad of [
      "",
      "https://",
      "https:///realms",
      "http://auth.example.com",
      "http://localhost.evil.example.com",
      "http://user@localhost/",
      "ws://localhost",
      "//auth.example.com",
    ]) {
      expect(urlOk(bad), bad).toBe(false);
    }
  });

  it("asks for a device code with the form body the provider expects", async () => {
    const { f, seen } = fakeIdp({
      [DEVICE]: [{ body: deviceAnswer({ verification_uri_complete: `${ISSUER}/device?user_code=WDJB-MJHT` }) }],
    });
    const { prompt, deviceCode } = await startDeviceLogin({ issuer: ISSUER }, EP, f);
    expect(seen[0].url).toBe(DEVICE);
    expect(seen[0].method).toBe("POST");
    expect(seen[0].headers.get("Content-Type")).toBe("application/x-www-form-urlencoded");
    expect(seen[0].headers.get("Accept")).toBe("application/json");
    expect(seen[0].body).toBe("client_id=mwctl&scope=openid+email");
    expect(deviceCode).toBe("DEV-CODE");
    expect(prompt.userCode).toBe("WDJB-MJHT");
    expect(prompt.verificationUri).toBe(`${ISSUER}/device`);
    expect(prompt.verificationUriComplete).toBe(`${ISSUER}/device?user_code=WDJB-MJHT`);
    expect(prompt.interval).toBe(5);
    expect(prompt.expiresAt - Date.now()).toBeGreaterThan(590_000);
    expect(prompt.expiresAt - Date.now()).toBeLessThanOrEqual(600_000);

    // `offline` widens the scope and nothing else; the refresh token it buys
    // is still dropped, because a page has nowhere safe to keep one.
    const offline = fakeIdp({ [DEVICE]: [{ body: deviceAnswer() }] });
    await startDeviceLogin({ issuer: ISSUER, offline: true }, EP, offline.f);
    expect(offline.seen[0].body).toBe("client_id=mwctl&scope=openid+email+offline_access");

    // A client id other than the default goes in as given.
    const other = fakeIdp({ [DEVICE]: [{ body: deviceAnswer() }] });
    await startDeviceLogin({ issuer: ISSUER, clientId: "mw-page" }, EP, other.f);
    expect(other.seen[0].body).toBe("client_id=mw-page&scope=openid+email");
  });

  it("clamps the interval and refuses a device answer that is short of a field", async () => {
    const fast = fakeIdp({ [DEVICE]: [{ body: deviceAnswer({ interval: 0 }) }] });
    expect((await startDeviceLogin({ issuer: ISSUER }, EP, fast.f)).prompt.interval).toBe(1);
    const slow = fakeIdp({ [DEVICE]: [{ body: deviceAnswer({ interval: 999 }) }] });
    expect((await startDeviceLogin({ issuer: ISSUER }, EP, slow.f)).prompt.interval).toBe(MAX_INTERVAL);
    const unsaid = fakeIdp({ [DEVICE]: [{ body: deviceAnswer({ interval: undefined }) }] });
    expect((await startDeviceLogin({ issuer: ISSUER }, EP, unsaid.f)).prompt.interval).toBe(5);

    // The deadline is the provider's, bounded by mwctl's longest believed
    // `expires_in`, and measured on the caller's clock.
    const c = clock();
    const timed = fakeIdp({ [DEVICE]: [{ body: deviceAnswer({ expires_in: 300 }) }] });
    expect((await startDeviceLogin({ issuer: ISSUER }, EP, timed.f, c.now)).prompt.expiresAt).toBe(c.start + 300_000);
    const huge = fakeIdp({ [DEVICE]: [{ body: deviceAnswer({ expires_in: 31_536_000 }) }] });
    expect((await startDeviceLogin({ issuer: ISSUER }, EP, huge.f, c.now)).prompt.expiresAt).toBe(
      c.start + MAX_EXPIRES_IN * 1000,
    );

    // A verification URI that is not one is dropped rather than shown.
    const sham = fakeIdp({
      [DEVICE]: [{ body: deviceAnswer({ verification_uri_complete: "javascript:alert(1)" }) }],
    });
    const { prompt } = await startDeviceLogin({ issuer: ISSUER }, EP, sham.f);
    expect(prompt.verificationUriComplete).toBeUndefined();

    for (const [over, want] of [
      [{ device_code: undefined }, "the device login answer has no device_code"],
      [{ user_code: undefined }, "the device login answer has no user_code"],
      [{ verification_uri: undefined }, "the device login answer has no verification_uri"],
      [{ verification_uri: "http://auth.example.com/device" }, "is not an https URL"],
    ] as const) {
      const bad = fakeIdp({ [DEVICE]: [{ body: deviceAnswer(over) }] });
      await expect(startDeviceLogin({ issuer: ISSUER }, EP, bad.f)).rejects.toThrow(want);
    }
    const refused = fakeIdp({
      [DEVICE]: [{ status: 400, body: { error: "invalid_scope", error_description: "offline_access not allowed" } }],
    });
    await expect(startDeviceLogin({ issuer: ISSUER, offline: true }, EP, refused.f)).rejects.toThrow(
      "the provider answered invalid_scope: offline_access not allowed",
    );
  });

  it("waits through authorization_pending and returns the access token", async () => {
    const c = clock();
    const { f, seen } = fakeIdp({
      [TOKEN]: [
        { status: 400, body: { error: "authorization_pending" } },
        { status: 400, body: { error: "authorization_pending" } },
        { body: { access_token: "AT", token_type: "Bearer", expires_in: 300, refresh_token: "RT" } },
      ],
    });
    const prompt = { userCode: "WDJB-MJHT", verificationUri: `${ISSUER}/device`, expiresAt: c.start + 600_000, interval: 5 };
    const got = await pollForToken({ issuer: ISSUER }, EP, "DEV-CODE", prompt, {
      fetch: f,
      now: c.now,
      sleep: c.sleep,
    });

    expect(got.accessToken).toBe("AT");
    expect(got.expiresAt).toBe(c.start + 15_000 + 300_000);
    expect(c.sleeps, "one interval between polls").toEqual([5000, 5000, 5000]);
    expect(seen).toHaveLength(3);
    expect(seen[0].body).toBe(
      "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&device_code=DEV-CODE&client_id=mwctl",
    );
    // The refresh token the provider sent is read and not returned: there is
    // nowhere in a page to keep it that script cannot read.
    expect(Object.keys(got).sort()).toEqual(["accessToken", "expiresAt"]);
  });

  it("adds five seconds for every slow_down, up to the maximum", async () => {
    const c = clock();
    const slow = { status: 400, body: { error: "slow_down" } };
    const { f } = fakeIdp({
      [TOKEN]: [slow, slow, { status: 400, body: { error: "authorization_pending" } }, { body: { access_token: "AT" } }],
    });
    const prompt = { userCode: "X", verificationUri: `${ISSUER}/device`, expiresAt: c.start + 600_000, interval: 5 };
    const got = await pollForToken({ issuer: ISSUER }, EP, "DEV-CODE", prompt, {
      fetch: f,
      now: c.now,
      sleep: c.sleep,
    });
    expect(c.sleeps).toEqual([5000, 10_000, 15_000, 15_000]);
    // A provider with no expires_in gets mwctl's one minute, not forever.
    expect(got.expiresAt).toBe(c.start + 45_000 + 60_000);

    // The interval is bounded even by a provider that only ever says slow
    // down.
    const c2 = clock();
    const answers: Answer[] = [...Array.from({ length: 14 }, () => slow), { body: { access_token: "AT" } }];
    const forever = fakeIdp({ [TOKEN]: answers });
    await pollForToken({ issuer: ISSUER }, EP, "DEV-CODE", { ...prompt, expiresAt: c2.start + 86_400_000 }, {
      fetch: forever.f,
      now: c2.now,
      sleep: c2.sleep,
    });
    expect(Math.max(...c2.sleeps)).toBe(MAX_INTERVAL * 1000);
  });

  it("gives up when the code expires or the sign-in is refused", async () => {
    const c = clock();
    const pending = { status: 400, body: { error: "authorization_pending" } };
    const { f, seen } = fakeIdp({ [TOKEN]: [pending, pending, pending] });
    const prompt = { userCode: "X", verificationUri: `${ISSUER}/device`, expiresAt: c.start + 8000, interval: 5 };
    await expect(
      pollForToken({ issuer: ISSUER }, EP, "DEV-CODE", prompt, { fetch: f, now: c.now, sleep: c.sleep }),
    ).rejects.toThrow("the code expired before it was approved; sign in again");
    expect(seen.length, "the deadline is checked before the wait").toBe(2);

    for (const [answer, want] of [
      [{ status: 400, body: { error: "access_denied" } }, "the sign-in was refused"],
      [{ status: 400, body: { error: "expired_token" } }, "the code expired before it was approved; sign in again"],
      [{ status: 400, body: { error: "invalid_grant", error_description: "not a device code" } }, "the provider answered invalid_grant: not a device code"],
      [{ status: 500, text: "oops" }, "the provider answered HTTP 500"],
      [{ body: { token_type: "Bearer" } }, "the token response has no access_token"],
      [{ body: { access_token: "AT", token_type: "mac" } }, "the token is of type 'mac', not Bearer"],
    ] as const) {
      const c2 = clock();
      const one = fakeIdp({ [TOKEN]: [answer] });
      await expect(
        pollForToken({ issuer: ISSUER }, EP, "DEV-CODE", { ...prompt, expiresAt: c2.start + 600_000 }, {
          fetch: one.f,
          now: c2.now,
          sleep: c2.sleep,
        }),
      ).rejects.toThrow(want);
    }
  });

  it("names CORS when the provider cannot be reached from the page", async () => {
    const refusing = (async () => {
      throw new TypeError("Failed to fetch");
    }) as typeof fetch;
    await expect(discover({ issuer: ISSUER }, refusing)).rejects.toThrow(/CORS web origin/);
    await expect(startDeviceLogin({ issuer: ISSUER }, EP, refusing)).rejects.toThrow(/CORS web origin/);
    await expect(discover({ issuer: ISSUER }, refusing)).rejects.toThrow("Failed to fetch");
  });

  it("holds the session in memory, and writes nothing to any storage", async () => {
    const local = storageSpy();
    const session = storageSpy();
    plant("localStorage", local.storage);
    plant("sessionStorage", session.storage);

    const c = clock();
    const { f } = fakeIdp({
      [DISCOVERY]: [{ body: doc() }],
      [DEVICE]: [{ body: deviceAnswer() }],
      [TOKEN]: [{ status: 400, body: { error: "authorization_pending" } }, { body: { access_token: "AT", expires_in: 300 } }],
    });
    const s = new OidcSession({ issuer: ISSUER });

    // Before a sign-in there is no token and the reason says so.
    expect(s.signedIn).toBe(false);
    await expect(s.token()).rejects.toThrow(`not signed in to ${ISSUER}: sign in first`);
    await expect(s.token()).rejects.toThrow(OidcError);

    const shown: string[] = [];
    await s.signIn((p) => shown.push(`${p.verificationUri} ${p.userCode}`), {
      fetch: f,
      now: c.now,
      sleep: c.sleep,
    });
    expect(shown).toEqual([`${ISSUER}/device WDJB-MJHT`]);
    expect(s.signedIn).toBe(true);
    expect(await s.token()).toBe("AT");

    // Nothing was read from or written to web storage, by any path.
    expect(local.calls).toEqual([]);
    expect(session.calls).toEqual([]);

    // Forgetting is immediate, and there is no refresh token to renew with.
    s.signOut();
    expect(s.signedIn).toBe(false);
    await expect(s.token()).rejects.toThrow("sign in first");
    expect(local.calls).toEqual([]);
  });

  it("stops handing out a token that is about to expire", async () => {
    const c = clock();
    const { f } = fakeIdp({
      [DISCOVERY]: [{ body: doc() }],
      [DEVICE]: [{ body: deviceAnswer() }],
      [TOKEN]: [{ body: { access_token: "AT", expires_in: 60 } }],
    });
    const s = new OidcSession({ issuer: ISSUER });
    await s.signIn(() => {}, { fetch: f, now: c.now, sleep: c.sleep });
    expect(await s.token()).toBe("AT");
    // The token was issued at start+5000 for 60 s. Thirty seconds before it
    // expires it is no longer worth sending: there is nothing to renew it
    // with, so the honest answer is to sign in again.
    await c.sleep(60_000 - 30_000);
    expect(c.now()).toBe(c.start + 35_000);
    expect(s.signedIn).toBe(false);
    await expect(s.token()).rejects.toThrow(
      `the sign-in to ${ISSUER} has expired: sign in again (this page keeps no refresh token)`,
    );
  });

  it("encodes a form body the way auth.rs does", () => {
    expect(form([["scope", "openid email"]])).toBe("scope=openid+email");
    expect(form([["grant_type", DEVICE_GRANT]])).toBe(
      "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code",
    );
    expect(form([["a", "-._~"]])).toBe("a=-._~");
    expect(form([["a", "1"], ["b", "2"]])).toBe("a=1&b=2");
    expect(form([["k&v", "x=y"]])).toBe("k%26v=x%3Dy");
    // Non-ASCII goes out as its UTF-8 bytes, percent-encoded uppercase.
    expect(form([["q", "é"]])).toBe("q=%C3%A9");
    expect(form([])).toBe("");
  });
});
