// `POST $MW_ADMIN_URL/api/enroll` from a page, against a fake `fetch`: the
// body and headers the admin server reads, the checks that happen before
// anything leaves the page, and the one thing a browser has to get right
// that mwctl gets for free -- sending the *same* request bytes under the
// *same* request id on a retry.
//
// The authority is `tools/mwctl/src/enroll.rs`, whose own tests this file
// follows case for case.

import { describe, expect, it } from "vitest";
import type { CsrSigner } from "../src/trust/csr";
import {
  EnrollError,
  type EnrollRequest,
  type EnrollStore,
  MAX_ANSWER,
  PATH,
  certificatesOk,
  check,
  cnOk,
  enroll,
  enrollBody,
  localStore,
  parseIssued,
  storeKey,
  uuidOk,
} from "../src/trust/enroll";

const LEAF = "-----BEGIN CERTIFICATE-----\nbGVhZg==\n-----END CERTIFICATE-----";
const ISSUING = "-----BEGIN CERTIFICATE-----\naXNzdWluZw==\n-----END CERTIFICATE-----";
const ROOT = "-----BEGIN CERTIFICATE-----\ncm9vdA==\n-----END CERTIFICATE-----";

const issued = () => ({ certificate: LEAF, ca: ROOT, serial: "0a0b0c" });

/** The id an injected generator hands out, so every body is predictable. */
const ID = "0a1b2c3d-0a1b-4a1b-8a1b-0a1b2c3d4e5f";

function aRequest(over: Partial<EnrollRequest> = {}): EnrollRequest {
  return { profile: "node", cn: "kd240-0a1b2c3d4e5f6071", url: "https://admin.example.com", ...over };
}

interface Seen {
  url: string;
  method: string;
  headers: Headers;
  body: Record<string, unknown>;
}

interface Answer {
  status: number;
  body?: unknown;
  /** A raw body, for what is not JSON at all. */
  text?: string;
}

/** A fake admin server: records what it was sent, answers as it was told. */
function fakeFetch(answers: Answer[]): { f: typeof fetch; seen: Seen[] } {
  const seen: Seen[] = [];
  let at = 0;
  const f = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const headers = new Headers(init?.headers);
    seen.push({
      url: String(input),
      method: init?.method ?? "GET",
      headers,
      body: JSON.parse(String(init?.body ?? "null")) as Record<string, unknown>,
    });
    const answer = answers[at++] ?? { status: 500 };
    const text = answer.text ?? JSON.stringify(answer.body ?? null);
    return new Response(text, { status: answer.status, headers: { "Content-Type": "application/json" } });
  }) as typeof fetch;
  return { f, seen };
}

/** A fetch that rejects, which is all a page sees of a failed preflight. */
const refusingFetch = (async () => {
  throw new TypeError("Failed to fetch");
}) as typeof fetch;

function memoryStore(initial: Record<string, string> = {}): EnrollStore & { all: Record<string, string> } {
  const all = { ...initial };
  return {
    all,
    get: (key) => (key in all ? all[key] : null),
    set: (key, value) => {
      all[key] = value;
    },
  };
}

const POINT = Uint8Array.from({ length: 65 }, (_, i) => (i === 0 ? 0x04 : (i * 7 + 1) & 0xff));

/**
 * A signer whose signature changes every time, as a real randomised ECDSA
 * signature does. That is what makes the reuse test meaningful: a rebuilt
 * request would be visibly different bytes.
 */
function countingSigner(): CsrSigner & { signs: number; points: number } {
  const s = {
    signs: 0,
    points: 0,
    point: async () => {
      s.points++;
      return POINT;
    },
    sign: async () => {
      s.signs++;
      return Uint8Array.from({ length: 64 }, (_, i) => ((i * 13 + s.signs * 31 + 1) & 0x7f) || 1);
    },
  };
  return s;
}

const token = async () => "secret-access-token";

describe("enroll: the admin server's /api/enroll", () => {
  it("sends the profile, the name, the request and the id, with a bearer token", async () => {
    const { f, seen } = fakeFetch([{ status: 200, body: issued() }]);
    const store = memoryStore();
    const signer = countingSigner();
    const out = await enroll(aRequest(), signer, token, { store, fetch: f, uuid: () => ID });

    expect(seen).toHaveLength(1);
    expect(seen[0].url).toBe("https://admin.example.com/api/enroll");
    expect(PATH).toBe("/api/enroll");
    expect(seen[0].method).toBe("POST");
    expect(seen[0].headers.get("Authorization")).toBe("Bearer secret-access-token");
    expect(seen[0].headers.get("Content-Type")).toBe("application/json");
    expect(seen[0].headers.get("Accept")).toBe("application/json");

    expect(Object.keys(seen[0].body).sort()).toEqual(["cn", "csr", "profile", "request_id"]);
    expect(seen[0].body.profile).toBe("node");
    expect(seen[0].body.cn).toBe("kd240-0a1b2c3d4e5f6071");
    expect(seen[0].body.request_id).toBe(ID);
    expect(seen[0].body.dns, "a node asks for no DNS name").toBeUndefined();
    expect(String(seen[0].body.csr).startsWith("-----BEGIN CERTIFICATE REQUEST-----\n")).toBe(true);
    // And the key never went anywhere near it.
    expect(JSON.stringify(seen[0].body)).not.toContain("PRIVATE");

    expect(out.serial).toBe("0a0b0c");
    expect(out.requestId).toBe(ID);
    expect(uuidOk(out.requestId)).toBe(true);
    // The chain is the leaf then the CA, in one file, as a TLS stack wants.
    expect(out.chain).toBe(`${LEAF}\n${ROOT}\n`);
    expect(out.ca).toBe(`${ROOT}\n`);
  });

  it("asks for a router's DNS names and a tool's bare name", async () => {
    const router = fakeFetch([{ status: 200, body: issued() }]);
    const dns = ["mesh.updates.example.com", "updates-zenohd.mesh.svc.cluster.local"];
    await enroll(
      aRequest({ profile: "router", cn: "mesh.updates.example.com", dns }),
      countingSigner(),
      token,
      { store: memoryStore(), fetch: router.f, uuid: () => ID },
    );
    expect(router.seen[0].body.profile).toBe("router");
    expect(router.seen[0].body.dns).toEqual(dns);

    const tool = fakeFetch([{ status: 200, body: issued() }]);
    await enroll(aRequest({ profile: "tool", cn: "tool-laptop" }), countingSigner(), token, {
      store: memoryStore(),
      fetch: tool.f,
      uuid: () => ID,
    });
    expect(tool.seen[0].body.profile).toBe("tool");
    expect(tool.seen[0].body.cn).toBe("tool-laptop");
    expect(tool.seen[0].body.dns).toBeUndefined();
  });

  it("writes a three-layer chain whole, leaf first", () => {
    // What the admin server answers once the issuing CA is itself certified
    // (docs/pki-three-layer.md): `ca` is the issuing CA and then the root,
    // so the chain is three deep and the intermediate is in it.
    const out = parseIssued({ certificate: LEAF, ca: `${ISSUING}\n${ROOT}`, serial: "01" }, ID);
    expect(out.chain).toBe(`${LEAF}\n${ISSUING}\n${ROOT}\n`);
    expect(out.ca).toBe(`${ISSUING}\n${ROOT}\n`);
    expect(out.chain.split("-----BEGIN CERTIFICATE-----").length - 1).toBe(3);
    expect(out.serial).toBe("01");
    // A server that reports no serial gets the word mwctl writes.
    expect(parseIssued({ certificate: LEAF, ca: ROOT }, ID).serial).toBe("unknown");
    expect(parseIssued({ certificate: LEAF, ca: ROOT, serial: "" }, ID).serial).toBe("unknown");
    expect(parseIssued({ certificate: LEAF, ca: ROOT }, ID).requestId).toBe(ID);
  });

  it("retries with the same request under the same id", async () => {
    // The first answer is lost (502), the second succeeds. A second
    // signature over the same name would be a different request to the
    // server, and a different id gets HTTP 409.
    const { f, seen } = fakeFetch([{ status: 502 }, { status: 200, body: issued() }]);
    const store = memoryStore();
    const signer = countingSigner();
    const req = aRequest();
    let ids = 0;
    const uuid = () => {
      ids++;
      return ID;
    };

    await expect(enroll(req, signer, token, { store, fetch: f, uuid })).rejects.toThrow("HTTP 502");
    const out = await enroll(req, signer, token, { store, fetch: f, uuid });

    expect(seen).toHaveLength(2);
    expect(seen[0].body.request_id).toBe(seen[1].body.request_id);
    expect(seen[0].body.request_id).toBe(out.requestId);
    expect(seen[0].body.csr, "the same bytes, not a second signature").toBe(seen[1].body.csr);
    expect(signer.signs, "signed once").toBe(1);
    expect(ids, "one enrolment, one id").toBe(1);
    // And both live under one key, so a reload cannot find one without the
    // other.
    expect(Object.keys(store.all)).toEqual([storeKey(req)]);
    const kept = JSON.parse(store.all[storeKey(req)]) as { requestId: string; csr: string };
    expect(kept.requestId).toBe(ID);
    expect(kept.csr).toBe(seen[0].body.csr);
  });

  it("refuses to reuse a stored pair that is not one", async () => {
    const req = aRequest();
    for (const [kept, want] of [
      ['{"requestId":"../../etc/passwd","csr":"x"}', "does not hold a request id"],
      ['{"csr":"-----BEGIN CERTIFICATE REQUEST-----"}', "does not hold a request id"],
      [`{"requestId":"${ID}","csr":"not a request"}`, "does not hold a certificate request"],
      [`{"requestId":"${ID}"}`, "does not hold a certificate request"],
      ["not json at all", "does not hold a request id"],
    ] as const) {
      const { f, seen } = fakeFetch([{ status: 200, body: issued() }]);
      const store = memoryStore({ [storeKey(req)]: kept });
      await expect(enroll(req, countingSigner(), token, { store, fetch: f, uuid: () => ID })).rejects.toThrow(want);
      expect(seen.length, "nothing was sent").toBe(0);
    }
    // A generator that does not produce a UUID is caught here and not by
    // the server's 400.
    const { f, seen } = fakeFetch([{ status: 200, body: issued() }]);
    await expect(
      enroll(req, countingSigner(), token, { store: memoryStore(), fetch: f, uuid: () => "nope" }),
    ).rejects.toThrow("'nope' is not a lowercase hyphenated UUID");
    expect(seen).toHaveLength(0);
  });

  it("checks the name locally, so a refusal costs no round trip and no signature", async () => {
    const cases: [EnrollRequest, string][] = [
      [aRequest({ cn: "kd240-0a1b" }), "kd240-<16"],
      [aRequest({ cn: "tool-laptop" }), "kd240-<16"],
      [aRequest({ profile: "tool", cn: "tool-a--b" }), "doubled dash"],
      [aRequest({ profile: "tool", cn: "tool-a-" }), "doubled dash"],
      [aRequest({ profile: "tool", cn: "tool-Laptop" }), "doubled dash"],
      [aRequest({ profile: "tool", cn: "kd240-0a1b2c3d4e5f6071" }), "tool-<id>"],
      [aRequest({ profile: "router", cn: "mesh.example" }), "the names it is reached by"],
      [aRequest({ profile: "router", cn: "mesh.example", dns: ["not a name"] }), "'not a name' is not a DNS name"],
      [aRequest({ dns: ["x.example"] }), "dns applies to the router profile"],
      [aRequest({ url: "http://admin.example.com" }), "not an https URL"],
    ];
    for (const [req, want] of cases) {
      const { f, seen } = fakeFetch([{ status: 200, body: issued() }]);
      const signer = countingSigner();
      const never = async () => {
        throw new Error("a token was asked for");
      };
      await expect(enroll(req, signer, never, { store: memoryStore(), fetch: f, uuid: () => ID })).rejects.toThrow(
        want,
      );
      expect(seen.length, `nothing sent for ${req.cn}`).toBe(0);
      expect(signer.points + signer.signs, `the key was not touched for ${req.cn}`).toBe(0);
      expect(() => check(req)).toThrow(EnrollError);
    }
    // And the good names are good.
    for (const [profile, cn] of [
      ["node", "kd240-0a1b2c3d4e5f6071"],
      ["tool", "tool-laptop"],
      ["tool", "tool-7"],
      ["tool", "tool-a-1"],
      ["router", "mesh.updates.example.com"],
    ] as const) {
      expect(cnOk(profile, cn), cn).toBe(true);
      const dns = profile === "router" ? [cn] : undefined;
      expect(() => check(aRequest({ profile, cn, dns }))).not.toThrow();
    }
    // http to this machine is the one exception, as mwctl allows.
    expect(() => check(aRequest({ url: "http://localhost:8099" }))).not.toThrow();
    expect(() => check(aRequest({ url: "http://127.0.0.1:8099" }))).not.toThrow();
  });

  it("tells a refusal of the sign-in from a failure worth retrying", async () => {
    const cases: [Answer, string, boolean][] = [
      [
        { status: 403, body: { error: "this account may not enrol boards" } },
        "the admin server refused: this account may not enrol boards",
        true,
      ],
      [{ status: 401 }, "the admin server refused this sign-in (sign in again)", true],
      [
        { status: 401, body: { error: "the token has expired" } },
        "the admin server refused: the token has expired (sign in again)",
        true,
      ],
      [
        { status: 429, body: { error: "too many enrolment attempts" } },
        "the admin server refused: too many enrolment attempts (too many attempts; wait a minute)",
        false,
      ],
      [
        { status: 503, body: { error: "enrolment is not configured on this server" } },
        "the admin server refused: enrolment is not configured on this server (enrolment is not configured there yet)",
        false,
      ],
      [{ status: 502, text: "<html>bad gateway</html>" }, "the admin server answered HTTP 502", false],
      [{ status: 403 }, "the admin server refused this sign-in", true],
    ];
    for (const [answer, want, denied] of cases) {
      const { f } = fakeFetch([answer]);
      const e = await enroll(aRequest(), countingSigner(), token, {
        store: memoryStore(),
        fetch: f,
        uuid: () => ID,
      }).catch((x: unknown) => x);
      expect(e).toBeInstanceOf(EnrollError);
      expect((e as EnrollError).message).toBe(want);
      expect((e as EnrollError).denied, want).toBe(denied);
      expect((e as EnrollError).status).toBe(answer.status);
      // No message carries the token.
      expect((e as EnrollError).message).not.toContain("secret-access-token");
    }
  });

  it("refuses an answer that is not a certificate", async () => {
    const cases: [unknown, string][] = [
      [{ ca: ROOT }, "the admin server's answer has no certificate"],
      [{ certificate: LEAF }, "the admin server's answer has no ca"],
      [{ certificate: "", ca: ROOT }, "the admin server's answer has no certificate"],
      [{ certificate: 7, ca: ROOT }, "the admin server's answer has no certificate"],
      [null, "the admin server's answer has no certificate"],
      [
        { certificate: "-----BEGIN PRIVATE KEY-----\nx\n-----END PRIVATE KEY-----", ca: ROOT },
        "the admin server's certificate is not a PEM certificate",
      ],
      [{ certificate: LEAF, ca: "trust me" }, "the admin server's ca is not a PEM certificate"],
    ];
    for (const [body, want] of cases) {
      const { f } = fakeFetch([{ status: 200, body }]);
      await expect(
        enroll(aRequest(), countingSigner(), token, { store: memoryStore(), fetch: f, uuid: () => ID }),
      ).rejects.toThrow(want);
      expect(() => parseIssued(body, ID)).toThrow(want);
    }
    expect(certificatesOk(`${LEAF}\n${ROOT}\n`), "a chain is fine").toBe(true);
    expect(certificatesOk("-----BEGIN CERTIFICATE-----\nx\n")).toBe(false);
    expect(certificatesOk(`${LEAF}\n-----BEGIN CERTIFICATE-----`)).toBe(false);
    expect(certificatesOk("")).toBe(false);
  });

  it("reads no more of an answer than enrolment needs", async () => {
    const big = JSON.stringify({ certificate: LEAF, ca: ROOT, filler: "x".repeat(MAX_ANSWER) });
    const { f } = fakeFetch([{ status: 200, text: big }]);
    await expect(
      enroll(aRequest(), countingSigner(), token, { store: memoryStore(), fetch: f, uuid: () => ID }),
    ).rejects.toThrow(/answered \d+ bytes, more than enrolment reads/);
    expect(MAX_ANSWER).toBe(64 * 1024);
    // An answer exactly at the cap is still read: the cap is what is read,
    // not what is refused.
    const body = (pad: string) => JSON.stringify({ filler: pad, certificate: LEAF, ca: ROOT });
    const over = body("x".repeat(MAX_ANSWER));
    const fits = body("x".repeat(MAX_ANSWER - (over.length - MAX_ANSWER)));
    expect(fits).toHaveLength(MAX_ANSWER);
    const under = fakeFetch([{ status: 200, text: fits }]);
    const out = await enroll(aRequest(), countingSigner(), token, {
      store: memoryStore(),
      fetch: under.f,
      uuid: () => ID,
    });
    expect(out.chain).toBe(`${LEAF}\n${ROOT}\n`);
  });

  it("names CORS when the POST never reaches the server", async () => {
    // From a page a failed preflight is invisible: `fetch` rejects and
    // script never sees the status (the committed demo admin server answers
    // an OPTIONS with 501 and sets no Access-Control-Allow-* header -- see
    // web/docs/browser-enrolment.md). So the error has to say what is
    // actually likely to be wrong.
    const e = await enroll(aRequest(), countingSigner(), token, {
      store: memoryStore(),
      fetch: refusingFetch,
      uuid: () => ID,
    }).catch((x: unknown) => x);
    expect(e).toBeInstanceOf(EnrollError);
    const said = (e as EnrollError).message;
    expect(said).toContain("https://admin.example.com/api/enroll could not be reached");
    expect(said).toContain("Failed to fetch");
    expect(said).toContain("CORS");
    expect(said).toContain("OPTIONS");
    expect((e as EnrollError).denied).toBe(false);
    expect((e as EnrollError).status).toBeUndefined();
  });

  it("says plainly when there is nowhere to remember the request", async () => {
    // vitest runs in node, where there is no localStorage: the same state a
    // page in private mode with storage blocked is in.
    expect("localStorage" in globalThis).toBe(false);
    expect(() => localStore()).toThrow("this page has no localStorage");
    const { f, seen } = fakeFetch([{ status: 200, body: issued() }]);
    await expect(enroll(aRequest(), countingSigner(), token, { fetch: f, uuid: () => ID })).rejects.toThrow(
      "pass a store",
    );
    expect(seen).toHaveLength(0);
  });

  it("passes a token failure through without inventing one", async () => {
    const { f, seen } = fakeFetch([{ status: 200, body: issued() }]);
    const store = memoryStore();
    const signer = countingSigner();
    await expect(
      enroll(
        aRequest(),
        signer,
        async () => {
          throw new Error("not signed in to https://auth.example.com: sign in first");
        },
        { store, fetch: f, uuid: () => ID },
      ),
    ).rejects.toThrow("not signed in to https://auth.example.com");
    expect(seen.length, "no POST without a token").toBe(0);
    // The request was made and kept first, as mwctl does, so signing in and
    // trying again sends the same bytes.
    expect(signer.signs).toBe(1);
    expect(store.all[storeKey(aRequest())]).toContain("BEGIN CERTIFICATE REQUEST");
  });

  it("builds the body the server parses", () => {
    expect(enrollBody(aRequest(), "PEM", ID)).toEqual({
      profile: "node",
      cn: "kd240-0a1b2c3d4e5f6071",
      csr: "PEM",
      request_id: ID,
    });
    expect(enrollBody(aRequest({ profile: "router", cn: "a.example", dns: ["a.example"] }), "PEM", ID)).toEqual({
      profile: "router",
      cn: "a.example",
      csr: "PEM",
      request_id: ID,
      dns: ["a.example"],
    });
    // An empty list is no list, not an empty one.
    expect(enrollBody(aRequest({ dns: [] }), "PEM", ID)).toEqual({
      profile: "node",
      cn: "kd240-0a1b2c3d4e5f6071",
      csr: "PEM",
      request_id: ID,
    });
  });

  it("checks a request id as strictly as the server does", () => {
    expect(uuidOk(ID)).toBe(true);
    expect(uuidOk(crypto.randomUUID())).toBe(true);
    for (const bad of [
      "",
      "0a1b2c3d-0a1b-4a1b-8a1b-0a1b2c3d4e5",
      "0A1B2C3D-0A1B-4A1B-8A1B-0A1B2C3D4E5F",
      "0a1b2c3d0a1b4a1b8a1b0a1b2c3d4e5f",
      "0a1b2c3d-0a1b-4a1b-8a1b-0a1b2c3d4e5g",
      "0a1b2c3d-0a1b-4a1b-8a1b-0a1b2c3d4e5f-x",
    ]) {
      expect(uuidOk(bad), bad).toBe(false);
    }
  });
});
