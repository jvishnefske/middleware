#!/usr/bin/env python3
"""The enrolment server for the end-to-end demo (docs/demo.md): the
`MW_ADMIN_URL` that `just provision` (tests/hil/provision.py, `sign_by_admin`)
posts a node's certificate request to.

  POST /api/enroll   {"cn": "kd240-<16 hex>", "csr": "<PEM>"}
                     Authorization: Bearer <access token from `mwctl auth token`>
  GET  /healthz

For each request it
  1. asks the OAuth provider whether the bearer token is active (RFC 7662
     introspection, as the `admin-api` client), and takes the user's email;
  2. requires that email to be on the allow list (403 otherwise; 401 without
     a valid token);
  3. checks the CN is a node name, `kd240-` and 16 lowercase hex digits;
  4. has `mw-pki` sign the CSR as that CN with the CA key on the PKCS#11
     token (SoftHSM here, an HSM or TPM in production): the CA key never
     leaves the token and this process never sees it.
A request may carry a `request_id`: a repeat of it (a client retrying after a
dropped connection) is answered with the certificate already issued, not a
second signature; the same id with another CN or CSR is refused (409).
It answers {"certificate": PEM, "ca": PEM}. Each decision is logged with the
email and the CN, never a token, a PIN or a key.

    admin.py --port 18081 --tls-cert W/tls/cert --tls-key W/tls/key \
             --idp https://127.0.0.1:18080/realms/demo --idp-ca W/tls/ca \
             --pki-dir W/pki --mw-pki target/release/mw-pki --allow operator@demo.local

It serves HTTPS only (`--tls-cert`, the certificate then any CA certificates
under it, and `--tls-key`), and it asks the provider over HTTPS, trusting
`--idp-ca` when given and the system's CAs otherwise.
"""

from __future__ import annotations

import argparse
import base64
import html
import json
import os
import re
import ssl
import subprocess
import sys
import tempfile
import threading
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

CN = re.compile(r"kd240-[0-9a-f]{16}")
REQUEST_ID = re.compile(r"[A-Za-z0-9-]{8,64}")
# One or more PEM certificates and nothing else: base64 lines between the
# BEGIN and END lines, so none of HTML's special characters can be in them.
PEM_CERTS = re.compile(
    r"(?:-----BEGIN CERTIFICATE-----\r?\n(?:[A-Za-z0-9+/=]{1,76}\r?\n)+-----END CERTIFICATE-----\r?\n?)+"
)
LOOPBACK = "127.0.0.1"
SEEN_MAX = 256
SEEN: dict[str, tuple[str, str, dict]] = {}  # request_id -> (cn, csr, the answer given)
MAX_BODY = 16384
SIGN_LOCK = threading.Lock()  # one token session at a time
SEEN_LOCK = threading.Lock()

CFG: dict = {}


def node_name(cn: str) -> str | None:
    """The node name `cn` names, or None when it is not one.

    A node name is `kd240-` and 16 lowercase hex digits. The answer is
    rebuilt from the number those digits spell rather than passed through,
    so what reaches mw-pki's command line is made here, by this format,
    and cannot carry anything the client put in the request."""
    if not CN.fullmatch(cn):
        return None
    return f"kd240-{int(cn[6:], 16):016x}"


def log(msg: str) -> None:
    print(f"admin: {msg}", file=sys.stderr, flush=True)


def read_env(path: Path) -> dict[str, str]:
    """KEY=VALUE lines of the token's env file (scripts/zenoh-pki.sh)."""
    out = {}
    for line in path.read_text().splitlines():
        k, sep, v = line.partition("=")
        if sep and re.fullmatch(r"[A-Z0-9_]+", k):
            out[k] = v
    return out


def introspect(token: str) -> dict | None:
    """The provider's answer for `token`, or None when it cannot be asked."""
    user, pw = CFG["client"].split(":", 1)
    req = urllib.request.Request(
        CFG["idp"] + "/protocol/openid-connect/token/introspect",
        data=urllib.parse.urlencode({"token": token}).encode(),
        method="POST",
        headers={
            "Authorization": "Basic " + base64.b64encode(f"{user}:{pw}".encode()).decode(),
            "Content-Type": "application/x-www-form-urlencoded",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=10, context=CFG["idp_tls"]) as r:
            return json.load(r)
    except (urllib.error.URLError, OSError, ValueError) as e:
        log(f"introspection failed: {e}")
        return None


def sign(csr: str, cn: str) -> tuple[str, str]:
    """The certificate for `csr` as `cn`, signed through the token; and the CA."""
    pki = Path(CFG["pki_dir"])
    env = {**os.environ, **read_env(pki / "env")}
    ca = pki / "ca" / "ca.crt"
    with tempfile.TemporaryDirectory() as d:
        csr_path, out = Path(d) / "req.csr", Path(d) / "node.crt"
        csr_path.write_text(csr)
        cmd = [CFG["mw_pki"], "client", "--key", CFG["key"], str(ca), str(csr_path), cn, str(out)]
        with SIGN_LOCK:
            r = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=60)
        if r.returncode != 0 or not out.exists():
            raise RuntimeError((r.stderr or r.stdout).strip()[-300:])
        return pem_certs(out.read_text(), "the signed certificate"), pem_certs(ca.read_text(), "the CA certificate")


def pem_certs(text: str, what: str) -> str:
    """`text` if it is PEM certificates and nothing else, HTML-escaped.

    The answer quotes these files to the client, so anything else in them
    (a tool that printed a message into its output file, say) is refused
    rather than passed on. A PEM certificate holds no `<`, `>`, `&` or quote,
    so the escape leaves a valid one exactly as it was; it is there so that
    no file content reaches a response unescaped, whatever the check above
    lets through."""
    if not PEM_CERTS.fullmatch(text):
        raise RuntimeError(f"{what} is not a PEM certificate")
    return html.escape(text, quote=True)


def idp_url(url: str) -> str:
    """The issuer URL, which must be https: the introspection request
    carries the client secret."""
    u = urllib.parse.urlsplit(url.rstrip("/"))
    if not u.hostname or u.username or u.password:
        sys.exit(f"--idp {url}: not a URL with a host")
    if u.scheme != "https":
        sys.exit(f"--idp {url}: use https")
    return urllib.parse.urlunsplit(u)


def idp_tls(cafile: str | None) -> ssl.SSLContext:
    """How the provider's certificate is checked: against `cafile` when
    given (the demo's own CA), the system's CAs otherwise. Host names are
    checked either way."""
    ctx = ssl.create_default_context(cafile=cafile)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    return ctx


def tls_context(cert: str, key: str) -> ssl.SSLContext:
    """The server's TLS settings: TLS 1.2 or later, with the certificate
    chain in `cert` and its key in `key`."""
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    ctx.load_cert_chain(cert, key)
    return ctx


class Handler(BaseHTTPRequestHandler):
    server_version = "demo-admin"
    # Seconds a connection may sit idle, the TLS handshake included.
    timeout = 30

    def handle(self):
        # The handshake, here in this request's thread rather than in the
        # server's accept loop (see main). A client that fails it gets
        # one log line, not a traceback.
        try:
            self.request.do_handshake()
        except OSError as e:  # ssl.SSLError is an OSError
            log(f"TLS handshake with {self.client_address[0]} failed: {e}")
            self.close_connection = True
            return
        super().handle()

    def log_message(self, format, *args):  # noqa: A002
        pass

    def reply(self, status: int, body: dict) -> None:
        # The same JSON with <, > and & as \u escapes, so no part of a
        # body (error text, a stored answer) can be read as markup; nosniff
        # keeps browsers to the declared type.
        text = json.dumps(body)
        for ch, esc in (("&", "\\u0026"), ("<", "\\u003c"), (">", "\\u003e")):
            text = text.replace(ch, esc)
        data = text.encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):  # noqa: N802
        if self.path == "/healthz":
            return self.reply(200, {"ok": True})
        self.reply(404, {"error": "not found"})

    def do_POST(self):  # noqa: N802
        if self.path != "/api/enroll":
            return self.reply(404, {"error": "not found"})
        auth = self.headers.get("Authorization", "")
        if not auth.lower().startswith("bearer ") or len(auth) < 16:
            log("refused: no bearer token")
            return self.reply(401, {"error": "a bearer token is required"})
        info = introspect(auth[7:].strip())
        if info is None:
            return self.reply(502, {"error": "the identity provider did not answer"})
        if not info.get("active") or info.get("iss") != CFG["issuer"]:
            log("refused: token not active")
            return self.reply(401, {"error": "the token is not valid"})
        email = str(info.get("email", ""))
        if email not in CFG["allow"]:
            log(f"refused: {email} may not enrol nodes")
            return self.reply(403, {"error": "this user may not enrol nodes"})
        n = int(self.headers.get("Content-Length") or 0)
        if n <= 0 or n > MAX_BODY:
            return self.reply(400, {"error": "bad request size"})
        try:
            req = json.loads(self.rfile.read(n))
            cn, csr = str(req["cn"]), str(req["csr"])
            rid = req.get("request_id")
        except (ValueError, KeyError, AttributeError):
            return self.reply(400, {"error": "expected {cn, csr}"})
        if rid is not None and not (isinstance(rid, str) and REQUEST_ID.fullmatch(rid)):
            return self.reply(400, {"error": "request_id must be 8-64 of [A-Za-z0-9-]"})
        node = node_name(cn)
        if node is None:
            log(f"refused: {email} asked for CN {cn[:40]!r}")
            return self.reply(400, {"error": "the CN must be kd240-<16 lowercase hex digits>"})
        # From here on the CN is the one rebuilt from its number, never the
        # request's own text: it goes on mw-pki's command line.
        cn = node
        if "BEGIN CERTIFICATE REQUEST" not in csr:
            return self.reply(400, {"error": "csr is not a PEM certificate request"})
        with SEEN_LOCK:
            prior = SEEN.get(rid) if rid else None
            if prior is not None:
                if prior[:2] != (cn, csr):
                    log(f"refused: request_id reused by {email} for another request")
                    return self.reply(409, {"error": "request_id was used for another request"})
                log(f"{email} repeated the enrolment of {cn}: the first answer again")
                return self.reply(200, prior[2])
            try:
                cert, ca = sign(csr, cn)
            except (RuntimeError, subprocess.SubprocessError, OSError) as e:
                log(f"signing {cn} failed: {e}")
                return self.reply(500, {"error": "signing failed"})
            answer = {"certificate": cert, "ca": ca}
            if rid:
                if len(SEEN) >= SEEN_MAX:
                    SEEN.pop(next(iter(SEEN)))
                SEEN[rid] = (cn, csr, answer)
        log(f"{email} enrolled {cn}")
        self.reply(200, answer)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--port", type=int, default=18081)
    ap.add_argument("--host", default=LOOPBACK, choices=[LOOPBACK],
                    help="the address to listen on: loopback only, since this is a demo stand-in")
    ap.add_argument("--tls-cert", required=True,
                    help="the server certificate, then any CA certificates under it (PEM)")
    ap.add_argument("--tls-key", required=True, help="the server certificate's key (PEM)")
    ap.add_argument("--idp", required=True, help="the issuer URL, https://.../realms/demo")
    ap.add_argument("--idp-ca", help="the CA certificate(s) the provider's certificate chains to (PEM); "
                    "the system's CAs when not given")
    ap.add_argument("--client", default="admin-api:admin-secret", help="id:secret that may introspect")
    ap.add_argument("--pki-dir", required=True, help="the dir of scripts/zenoh-pki.sh (env, ca/ca.crt)")
    ap.add_argument("--mw-pki", required=True)
    ap.add_argument("--key", default="mw-zenoh-ca", help="the CA key's label on the token")
    ap.add_argument("--allow", action="append", required=True, help="an email that may enrol (repeat)")
    a = ap.parse_args()
    CFG.update(
        idp=idp_url(a.idp),
        idp_tls=idp_tls(a.idp_ca),
        issuer=idp_url(a.idp),
        client=a.client,
        pki_dir=a.pki_dir,
        mw_pki=a.mw_pki,
        key=a.key,
        allow=set(a.allow),
    )
    # A demo stand-in, so this machine only: the server binds the loopback
    # address and nothing else, and since it answers with certificates and
    # reads bearer tokens it speaks HTTPS only.
    httpd = ThreadingHTTPServer((LOOPBACK, a.port), Handler)
    # The handshake runs in each request's own thread (Handler.handle), so
    # a client that connects and says nothing holds up only itself.
    tls = tls_context(a.tls_cert, a.tls_key)
    httpd.socket = tls.wrap_socket(httpd.socket, server_side=True, do_handshake_on_connect=False)
    log(f"listening on https://{LOOPBACK}:{a.port}; may enrol: {', '.join(sorted(CFG['allow']))}")
    with httpd:  # closes the listening socket however the loop ends
        try:
            httpd.serve_forever()
        except KeyboardInterrupt:
            pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
