"""Find every supported board and install the current firmware on those that
need it (silent, in BOOTSEL, or on another ABI), through the justfile's
private `_install-<chip>` recipes.

    just provision               # list, then provision the boards that need it
    just provision 2             # only board 2 (its index in `just discover`)
    just provision --build       # build each chip's firmware first
    just provision --all         # every board, even ones already current

A Linux board is given its mesh identity instead (enroll): that needs
MW_ZENOH_ROUTER and, to sign through the admin server, MW_ADMIN_URL and
MW_AUTH_ISSUER, each from the environment or from what `just remote` stored.
MW_AUTH_CA, when set, is the only CA trusted for the admin server (as mwctl
trusts it, and only it, for the issuer).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import ssl
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
import uuid

import boards as B
import remote


row = B.row


NODE_ID = re.compile(r"[0-9a-f]{16}")


def _openssl(*args: str, data: str | None = None) -> str:
    """openssl's stdout for `args` (an argument list, never a shell line)."""
    try:
        r = subprocess.run(["openssl", *args], input=data, capture_output=True, text=True, timeout=60)
    except FileNotFoundError:
        raise B.InstallError("the openssl command is needed to check the certificate before installing it") from None
    if r.returncode != 0:
        raise B.InstallError(f"openssl {args[0]}: {(r.stderr or r.stdout).strip()}")
    return r.stdout


CERT_BEGIN = "-----BEGIN CERTIFICATE-----"
CERT_END = "-----END CERTIFICATE-----"


def _certs(pem: object, what: str, most: int = 2) -> list[str]:
    """The PEM certificates in `pem`, one per string: at least one, at most
    `most`. Two because the mesh has three layers (docs/pki-three-layer.md):
    a leaf comes with the issuing CA that signed it, and the Wyse's `ca.crt`
    is that issuing CA then the root."""
    if not isinstance(pem, str):
        raise B.InstallError(f"{what} is not PEM text")
    out = []
    for part in pem.split(CERT_BEGIN)[1:]:
        body, end, _rest = part.partition(CERT_END)
        if not end:
            raise B.InstallError(f"{what} has an unterminated PEM certificate")
        out.append(f"{CERT_BEGIN}{body}{CERT_END}\n")
    if not out:
        raise B.InstallError(f"{what} is not a PEM certificate")
    if len(out) > most:
        raise B.InstallError(f"{what} holds {len(out)} PEM certificates, at most {most} expected")
    return out


def _sha256_of_cert(pem: str) -> str:
    """The hex SHA-256 of the certificate's DER."""
    der = subprocess.run(["openssl", "x509", "-outform", "DER"], input=pem.encode(),
                         capture_output=True, timeout=60)
    if der.returncode != 0 or not der.stdout:
        raise B.InstallError(f"openssl x509: {der.stderr.decode(errors='replace').strip()}")
    return hashlib.sha256(der.stdout).hexdigest()


def pinned_ca_sha256() -> str | None:
    """The trust anchor the board must end up with, as the hex SHA-256 of its
    DER: from MW_PKI_CA (a PEM file) when set, else MW_MESH_CA_SHA256; None
    when neither is set.

    MW_PKI_CA may hold a chain -- in production it is the Wyse's `ca.crt`,
    the issuing CA then the root -- and the anchor is then its **last**
    certificate. What is pinned is the root, not the issuing CA that signs
    the leaves: the issuing CA is replaceable, the anchor is not."""
    ca = os.environ.get("MW_PKI_CA", "")
    if ca:
        try:
            with open(ca) as f:
                text = f.read()
        except OSError as e:
            raise B.InstallError(f"MW_PKI_CA: {e}") from None
        return _sha256_of_cert(_certs(text, f"MW_PKI_CA ({ca})")[-1])
    pin = os.environ.get("MW_MESH_CA_SHA256", "").strip().lower().replace(":", "")
    if not pin:
        return None
    if not re.fullmatch(r"[0-9a-f]{64}", pin):
        raise B.InstallError(
            "MW_MESH_CA_SHA256 must be the 64 hex digits of the trust anchor's SHA-256 (DER)")
    return pin


def check_chain(leaf: object, ca: object, csr: str, cn: str, pin: str) -> str:
    """The body for `sys/cert/install` -- the board's certificate, the issuing
    CA when there is one, then the trust anchor -- once it is what the board
    should get.

    `leaf` is one or two certificates (the board's, optionally followed by
    the issuing CA that signed it) and `ca` one or two (the trust anchor,
    optionally preceded by that same issuing CA, because the Wyse's `ca.crt`
    is the chain). The anchor is the **last** certificate of `ca`, and it is
    the anchor -- not the issuing CA -- that has to be the pinned one
    (`pin`, hex SHA-256 of its DER). Then the leaf must verify to the anchor,
    through the issuing CA when there is one, for client use; hold the CSR's
    key; and have exactly CN=`cn` as its subject. The board checks the same
    path from the anchor down and then trusts the anchor, so this is where
    the trust root is checked."""
    certs = _certs(leaf, "the certificate") + _certs(ca, "the CA certificate")
    # The issuing CA may arrive with either half; one copy is kept, in order,
    # and compared by fingerprint rather than by text.
    path: list[tuple[str, str]] = []
    seen: set[str] = set()
    for c in certs:
        h = _sha256_of_cert(c)
        if h not in seen:
            seen.add(h)
            path.append((h, c))
    (anchor_hash, anchor), chain = path[-1], [c for _h, c in path[:-1]]
    if anchor_hash != pin:
        raise B.InstallError(
            "the trust anchor returned is not the pinned one (MW_PKI_CA / MW_MESH_CA_SHA256)")
    if not chain:
        raise B.InstallError("no certificate for the board: only the trust anchor was returned")
    if len(chain) > 2:
        raise B.InstallError(
            f"{len(chain)} certificates below the trust anchor; at most the leaf and one issuing CA")
    with tempfile.TemporaryDirectory() as d:
        ca_path, leaf_path = os.path.join(d, "ca.pem"), os.path.join(d, "leaf.pem")
        with open(ca_path, "w") as f:
            f.write(anchor)
        with open(leaf_path, "w") as f:
            f.write(chain[0])
        args = ["verify", "-purpose", "sslclient", "-CAfile", ca_path]
        if len(chain) > 1:
            mid_path = os.path.join(d, "untrusted.pem")
            with open(mid_path, "w") as f:
                f.writelines(chain[1:])
            args += ["-untrusted", mid_path]
        _openssl(*args, leaf_path)
    leaf_key = _openssl("x509", "-noout", "-pubkey", data=chain[0]).split()
    csr_key = _openssl("req", "-noout", "-pubkey", data=csr).split()
    if leaf_key != csr_key:
        raise B.InstallError("the certificate is not for the board's key (it differs from the CSR's)")
    subject = _openssl("x509", "-noout", "-subject", "-nameopt", "RFC2253", data=chain[0]).strip()
    if subject != f"subject=CN={cn}":
        raise B.InstallError(f"the certificate's subject is '{subject}', not CN={cn}")
    return "".join(chain) + anchor


def sign_locally(csr: str, cn: str) -> str:
    """The chain (leaf, then CA) from the operator's own token: mw-pki signs
    with the CA key on it (MW_PKI_CA, MW_PKI_KEY, the PIN in MW_PKI_PIN).
    The result is checked against MW_PKI_CA (check_chain) before use."""
    ca = os.environ.get("MW_PKI_CA", "")
    label = os.environ.get("MW_PKI_KEY", "")
    if not (ca and label):
        raise B.NotInstalled("signing here needs MW_PKI_CA and MW_PKI_KEY (or set MW_ADMIN_URL)")
    pin = pinned_ca_sha256()
    assert pin is not None  # MW_PKI_CA is set
    with tempfile.TemporaryDirectory() as d:
        csr_path = os.path.join(d, "board.csr")
        cert_path = os.path.join(d, "board.crt")
        with open(csr_path, "w") as f:
            f.write(csr)
        mw_pki = os.environ.get("MW_PKI_BIN", "mw-pki")
        cmd = [mw_pki, "client", "--key", label, ca, csr_path, cn, cert_path]
        sign = subprocess.run(cmd, capture_output=True, text=True, timeout=120)
        if sign.returncode != 0:
            raise B.InstallError(f"mw-pki: {(sign.stderr or sign.stdout).strip()}")
        with open(cert_path) as f:
            leaf = f.read()
        with open(ca) as f:
            ca_pem = f.read()
    return check_chain(leaf, ca_pem, csr, cn, pin)


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """Never follows a redirect: it would carry the bearer token elsewhere.
    Any 3xx then surfaces as an HTTPError."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: ANN001
        return None


def admin_tls(env=None) -> ssl.SSLContext:
    """The TLS context for the admin server: the system's roots, or only the
    CA file MW_AUTH_CA names when it is set (a private CA, like the demo's)."""
    env = os.environ if env is None else env
    ca = env.get("MW_AUTH_CA") or None
    try:
        ctx = ssl.create_default_context(cafile=ca)
    except OSError as e:  # ssl.SSLError is an OSError
        raise B.InstallError(f"MW_AUTH_CA {ca}: {e}") from None
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    return ctx


admin_url_ok = remote.url_ok


def sign_by_admin(csr: str, cn: str, mw: B.Mwctl, admin: str) -> str:
    """The chain (leaf, then CA) from the admin server at `admin`, which signs
    with the CA key on its TPM (through mw-pki, the SecureChip trait). The
    request carries the operator's bearer token from `mwctl auth token`
    (MW_AUTH_ISSUER); the token is never printed or logged. Redirects are
    refused. The answer must be the pinned mesh CA (MW_PKI_CA or
    MW_MESH_CA_SHA256; without either nothing is enrolled) and a leaf for the
    CSR's key named `cn` (check_chain).

    Each call sends one random request_id: a connection error is retried
    once with the same id, so the server answers with what it already issued
    instead of signing twice."""
    admin = admin.rstrip("/")
    try:
        ok = admin_url_ok(admin)
    except ValueError as e:
        raise B.InstallError(f"MW_ADMIN_URL is not a valid URL: {e}") from None
    if not ok:
        raise B.InstallError(
            f"MW_ADMIN_URL must be https://<host> (plain http only to localhost or 127.0.0.1, no user@), not {admin}")
    pin = pinned_ca_sha256()
    if pin is None:
        raise B.InstallError(
            "refusing to enrol through the admin server without a pinned mesh CA: "
            "set MW_PKI_CA (the CA certificate) or MW_MESH_CA_SHA256 (its SHA-256, DER)")
    try:
        remote.require("MW_AUTH_ISSUER")
        env = remote.environ()  # MW_AUTH_ISSUER for mwctl, from the file when not exported
    except remote.RemoteError as e:
        raise B.InstallError(str(e)) from None
    tok = subprocess.run([mw.exe, "auth", "token"], capture_output=True, text=True, timeout=60, env=env)
    if tok.returncode != 0:
        raise B.InstallError(f"no sign-in ({tok.stderr.strip()}); run: just auth login")
    body = json.dumps({"cn": cn, "csr": csr, "request_id": str(uuid.uuid4())}).encode()
    opener = urllib.request.build_opener(_NoRedirect, urllib.request.HTTPSHandler(context=admin_tls()))
    for attempt in (1, 2):
        try:
            req = urllib.request.Request(
                f"{admin}/api/enroll",
                data=body,
                method="POST",
                headers={"Authorization": f"Bearer {tok.stdout.strip()}", "Content-Type": "application/json"},
            )
            with opener.open(req, timeout=120) as resp:
                raw = resp.read()
            break
        except urllib.error.HTTPError as e:
            if 300 <= e.code < 400:
                raise B.InstallError(
                    f"the admin server answered a redirect (HTTP {e.code}); not followed: "
                    "set MW_ADMIN_URL to the final address") from None
            try:
                why = json.load(e).get("error", "")
            except (ValueError, AttributeError, OSError):
                why = ""
            raise B.InstallError(f"the admin server refused the enrolment: HTTP {e.code} {why}".rstrip()) from None
        except ValueError as e:  # http.client.InvalidURL among them
            raise B.InstallError(f"MW_ADMIN_URL is not a valid URL: {e}") from None
        except (urllib.error.URLError, OSError) as e:
            if attempt == 1:
                print(f"  the admin server did not answer ({e}); retrying once")
                continue
            raise B.InstallError(f"the admin server at {admin} did not answer: {e}") from None
    try:
        out = json.loads(raw)
    except ValueError:
        out = None
    if not isinstance(out, dict):
        raise B.InstallError("the admin server's answer is not a JSON object")
    return check_chain(out.get("certificate"), out.get("ca"), csr, cn, pin)


def enroll(b: B.Board, mw: B.Mwctl, enroll_lan: bool = False) -> str:
    """Gives a Linux board its mesh identity: it makes its key on its secure
    chip (SecureChip: a file, or a TPM through PKCS#11) and returns a CSR, a CA
    signs the CSR as kd240-<node id>, and the board takes back the chain and
    the router URL. The key never leaves the board (MESH.md).

    Needs MW_ZENOH_ROUTER (the router's locator, e.g. tls/mesh.example:443;
    like MW_ADMIN_URL and MW_AUTH_ISSUER, from the environment or `just remote`).
    With MW_ADMIN_URL set, the admin server signs (sign_by_admin: needs
    `mwctl auth login` against MW_AUTH_ISSUER first, and the mesh CA pinned
    by MW_PKI_CA or MW_MESH_CA_SHA256); otherwise the operator's token does
    (sign_locally). The node id (the CN) is the board's own claim, so only a
    board on a local link (USB) is enrolled unless `enroll_lan`
    (--enroll-lan); otherwise it is left without one, which the returned
    line says. Returns what was done; raises InstallError on failure.
    """
    try:
        router = remote.require("MW_ZENOH_ROUTER")
        admin = remote.lookup("MW_ADMIN_URL")[0] or ""
    except remote.RemoteError as e:
        raise B.NotInstalled(f"no mesh identity: {e}") from None
    info = b.info or {}
    node = info.get("node", "")
    if not node:
        raise B.InstallError("the board does not report its node id")
    if not NODE_ID.fullmatch(node):
        raise B.InstallError(f"the board's node id {node!r} is not 16 lowercase hex digits")
    if b.transport != "usb":
        if not enroll_lan:
            # Not an exception: the firmware install that follows still runs.
            return (f"not enrolled: reached over {b.transport}, and a LAN-discovered identity can be "
                    "spoofed; enrol it over USB, or pass --enroll-lan")
        print(f"  warning: enrolling kd240-{node} reached over {b.transport} (--enroll-lan): "
              "LAN-discovered identities can be spoofed")
    r = mw.run(b, "request", "sys/cert/csr", timeout=60)
    if r.returncode != 0:
        raise B.InstallError(f"no CSR from the board: {(r.stderr or r.stdout).strip()}")
    cn = f"kd240-{node}"
    chain = sign_by_admin(r.stdout, cn, mw, admin) if admin else sign_locally(r.stdout, cn)
    body = f"router={router}\n{chain}"
    r = mw.run(b, "request", "sys/cert/install", body, timeout=60)
    if r.returncode != 0:
        raise B.InstallError(f"install refused: {(r.stderr or r.stdout).strip()}")
    return f"enrolled as kd240-{node}; the node uses it after its next start"


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(prog="just provision", description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("index", nargs="?", help="only this board: its index in `just discover`")
    ap.add_argument("--build", action="store_true", help="just provision build <chip> before installing")
    ap.add_argument("--all", action="store_true", help="also boards already on this ABI")
    ap.add_argument("--no-lan", action="store_true")
    ap.add_argument("--no-mdns", action="store_true", help="LAN without DNS-SD")
    ap.add_argument("--scout-seconds", type=int, default=B.SCAN_SECONDS,
                    help="how long the LAN is listened to, in whole seconds (Zenoh scouting and DNS-SD together)")
    ap.add_argument("--env-only", action="store_true",
                    help="only the boards MW_HIL_LAN names: no USB, no scouting, no DNS-SD "
                         "(a demo or a CI run that must not touch the boards on this machine's bench or LAN)")
    ap.add_argument("--mwctl", help="mwctl binary [default: build it]")
    ap.add_argument("--enroll-lan", action="store_true",
                    help="also give mesh identities to Linux boards found on the LAN "
                         "(their node ids can be spoofed; by default only USB boards are enrolled)")
    a = ap.parse_args(argv)
    if a.index is not None and not a.index.isdigit():
        ap.error(f"{a.index!r} is not a board index (a number from `just discover`)")
    if a.scout_seconds < 1:
        ap.error("--scout-seconds must be positive")
    return a


def todo(boards: list[B.Board], index: str | None, every: bool) -> list[B.Board]:
    """The boards to install on: the one `index` names (boards.select, whether
    or not it needs it), else those that need firmware, or all with `every`."""
    if index is not None:
        return [B.select(boards, index)]
    return [b for b in boards if every or B.needs_firmware(b)]


def main(argv: list[str] | None = None) -> int:
    a = parse_args(argv)
    sys.stdout.reconfigure(line_buffering=True)  # keep our lines in order with the recipes'

    mw = B.Mwctl(a.mwctl) if a.mwctl else B.build_mwctl()
    kinds = tuple(k for k, on in (("usb", not a.env_only), ("lan", not a.no_lan)) if on)
    try:
        boards = B.discover(
            mw,
            kinds=kinds,
            mdns=not a.no_mdns,
            scout_seconds=a.scout_seconds,
            scout=not a.env_only,
        )
    except ValueError as e:  # MW_HIL_LAN or a timeout variable
        print(f"provision: {e}", file=sys.stderr)
        return 1
    print(f"{len(boards)} board(s) found:")
    for line in B.numbered(boards):
        print(line)
    try:
        chosen = todo(boards, a.index, a.all)
    except B.SelectError as e:
        print(f"provision: {e}", file=sys.stderr)
        return 1
    if not chosen:
        print("nothing to provision")
        for i, b in enumerate(boards, 1):
            for line in B.next_step(b, i):
                print(f"  board {i}: {line}")
        return 0
    failed = 0
    built: set[str] = set()
    for b in chosen:
        print(f"\n== provisioning {b.address or b.serial}")
        try:
            chip = B.chip_to_install(b)
            if (b.chip or "").startswith("linux-"):
                print(f"mesh identity: {enroll(b, mw, enroll_lan=a.enroll_lan)}")
            B.install(b, mw, build=a.build and chip not in built)
            built.add(chip or "")
            print(f"ok: {row(b).strip()}")
            if B.needs_firmware(b):
                print("  still not answering on this ABI after install")
                failed += 1
            else:
                for line in B.next_step(b, boards.index(b) + 1):
                    print(f"  {line}")
        except B.NotInstalled as e:
            print(f"skipped: {e}")
        except B.InstallError as e:
            print(f"FAILED: {e}\n  (the lines marked !!! or >>> above say what to do)")
            failed += 1
    if failed:
        print(f"\n{failed} board(s) not provisioned; after fixing, rerun: just provision")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
