# Enrolling a `tool-*` certificate from the browser

Status: the page-side code is implemented and tested
(`web/src/trust/csr.ts`, `enroll.ts`, `oidc.ts`; `web/test/csr.test.ts`,
`enroll.test.ts`, `oidc.test.ts`). It has **not** been run against a live
admin server or a live provider, and the committed demo stack
(`scripts/demo/`) cannot serve it as it stands. This file records exactly
what is missing, with the evidence, so nobody has to rediscover it from a
browser console.

Nothing here names a deployment. The admin server is `$MW_ADMIN_URL`, the
provider is `$MW_AUTH_ISSUER`, and the page is served from some origin
written `https://page.example.com`.

## What the page does on its own

1. `csr.ts` builds a PKCS#10 request (RFC 2986) for a key the page cannot
   read: the signed part goes to a `CsrSigner` and only the signature comes
   back. Byte for byte the encoding of `tools/mwctl/src/csr.rs`, which is
   what `mw-pki` parses.
2. `oidc.ts` signs in with the OAuth 2.0 Device Authorization Grant
   (RFC 8628), mirroring `tools/mwctl/src/auth.rs`.
3. `enroll.ts` does `POST $MW_ADMIN_URL/api/enroll` with
   `{profile, cn, csr, request_id}` and a bearer token, mirroring
   `tools/mwctl/src/enroll.rs`.

Each of those is a pure client. None of the three gaps below is something
page code can close.

## 1. The demo admin server issues node names only

`scripts/demo/admin.py` restricts the common name to a board's:

```python
CN = re.compile(r"kd240-[0-9a-f]{16}")                         # line 46
...
        if not CN.fullmatch(cn):                               # line 162
            log(f"refused: {email} asked for CN {cn[:40]!r}")
            return self.reply(400, {"error": "the CN must be kd240-<16 lowercase hex digits>"})
```

`re.fullmatch` on that pattern never matches `tool-laptop`, so a `tool-*`
enrolment gets HTTP 400 from the demo server however well formed the request
is. The page reports exactly that sentence, because `enroll.ts` uses the
server's own `error` field.

The restriction is the demo server's and not the PKI's. `mw-pki`, which
actually signs, accepts both shapes — `tools/mw-pki/src/main.rs`:

```rust
fn client_cn_ok(cn: &str) -> bool {                            // line 224
    let lower_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if let Some(id) = cn.strip_prefix("kd240-") { ... }
    if let Some(id) = cn.strip_prefix("tool-") {
        let b = id.as_bytes();
        return (1..=63).contains(&b.len())
            && lower_alnum(b[0])
            && !id.ends_with('-')
            && !id.contains("--")
            && b.iter().all(|&c| lower_alnum(c) || c == b'-');
    }
    false
}
```

and its own test pins `tool-laptop`, `tool-a-1`, `tool-7` and a 63-character
id as accepted (`main.rs:845`, `client_names_are_role_dash_id`).
`web/src/trust/csr.ts`'s `toolCnOk` and `nodeCnOk` mirror that function, and
`web/test/csr.test.ts` runs the same accept and reject lists.

**What a live deployment needs:** an admin server whose CN policy allows the
`tool-` shape for whoever is entitled to an operator certificate, and which
asks `mw-pki` for `--profile tool`. The demo server is a demo; a real one
decides this per signed-in identity.

## 2. A cross-origin `POST /api/enroll` fails at the preflight

`scripts/demo/admin.py` sends these response headers and no others
(lines 113-127):

```python
    def reply(self, status: int, body: dict) -> None:
        ...
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
```

There is no `Access-Control-Allow-Origin`, no `Access-Control-Allow-Headers`
and no `Access-Control-Allow-Methods`. The handler defines `do_GET`
(line 129) and `do_POST` (line 134) and no `do_OPTIONS`, so
`BaseHTTPRequestHandler` answers a preflight with **501 Unsupported method
('OPTIONS')** and, again, no `Access-Control-Allow-*` header. Measured
against a handler with the same two methods:

```
OPTIONS /api/enroll  Origin: https://page.example.com
                     Access-Control-Request-Method: POST
                     Access-Control-Request-Headers: authorization,content-type
-> 501 Unsupported method ('OPTIONS')
   headers: Server, Date, Connection, Content-Type, Content-Length
```

The enrolment POST is not a simple request — it carries `Authorization` and
`Content-Type: application/json` — so the browser always preflights it. From
script the failure is opaque: `fetch` rejects with a `TypeError` and the page
never sees a status. That is why `enroll.ts` names CORS in that one error
(`web/test/enroll.test.ts`, "names CORS when the POST never reaches the
server").

**What a live deployment needs**, either:

- the page served from the same origin as the admin server (no preflight, no
  CORS headers needed), or
- CORS on the admin server: an `OPTIONS /api/enroll` handler answering 204
  with `Access-Control-Allow-Origin: https://page.example.com` (an exact
  origin, not `*`, since the request is authorised),
  `Access-Control-Allow-Headers: authorization, content-type`,
  `Access-Control-Allow-Methods: POST` and a `Vary: Origin`, plus the
  `Access-Control-Allow-Origin` header repeated on the POST's own answer.

## 3. The device grant is the only in-page sign-in the demo IdP supports

`scripts/demo/idp.py`'s discovery document (lines 141-155) advertises:

```python
                    "grant_types_supported": [                 # line 149
                        "urn:ietf:params:oauth:grant-type:device_code",
                        "refresh_token",
                    ],
```

and names `issuer`, `device_authorization_endpoint`, `token_endpoint`,
`revocation_endpoint` and `introspection_endpoint` — **no
`authorization_endpoint`**. There is no redirect URI anywhere in the file and
no notion of a web origin; the only public client is
`PUBLIC_CLIENTS = {"mwctl"}` (line 41). Its `send_json` (lines 100-107) sets
`Content-Type`, `Cache-Control` and `Content-Length`, and no
`Access-Control-Allow-*`.

So:

- **The device grant is the only in-page sign-in this configuration can
  support**, which is why `oidc.ts` implements that and nothing else.
- Even the device grant needs the provider to allow the page's origin as a
  CORS web origin for the `mwctl` public client, for three cross-origin
  requests: `GET /.well-known/openid-configuration`,
  `POST …/auth/device` and `POST …/token`. On Keycloak that is the client's
  *Web origins* field; on the demo IdP it is a header it does not send.
  `oidc.ts` names this in its transport errors for the same reason
  `enroll.ts` does.
- Authorization-code + PKCE would need more, not less: a **new** public
  client with Standard Flow enabled, the page's redirect URI registered, and
  web origins set. The `mwctl` client as configured has none of those. It
  would also put the page in charge of a redirect round trip, where the
  device grant needs only three fetches and no registered URI.

## Why no refresh token is kept

`oidc.ts` holds the access token in an `OidcSession` field for the life of
the page and writes nothing to `localStorage` or `sessionStorage`; a reload is
a new sign-in. The refresh token in the provider's answer is read and
discarded, `offline_access` or not.

The reason is the key this whole flow exists to certify. The page's P-256
signing key is non-extractable precisely so that script running on this
origin cannot take it away. A refresh token in web storage is readable by
exactly that script, and it mints new access tokens, each of which enrols a
new certificate for any key the holder likes — a worse exposure than the key
the design went to trouble to protect. `web/test/oidc.test.ts` asserts it
with a storage spy that is never called.

The cost is a sign-in per page load, and for a page an operator opens to
enrol one tool, that is the right trade.

## The shortest live path

1. Serve the page from the admin server's origin, or add the CORS and
   `OPTIONS` handling of §2 to it.
2. Add the page's origin to the `mwctl` client's web origins at
   `$MW_AUTH_ISSUER` (§3).
3. Let the admin server issue the `tool-` shape for an entitled sign-in
   (§1).

With those three, `OidcSession.signIn` → `enroll({profile: "tool", cn,
url: $MW_ADMIN_URL}, signer, () => session.token())` is the whole flow, and
it hands back the leaf-then-CA chain in `Issued.chain`.
