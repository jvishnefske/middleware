"""`just provision [index]` (provision.py): its arguments, which boards it
installs on, and the private recipes the installers are. Pure."""

from __future__ import annotations

import shutil
import subprocess
import uuid

import pytest

import boards as B
import provision as P

CURRENT = {"chip": "rp2350", "ABI": "v9"}
OLD = {"chip": "rp2350", "ABI": "v4 (mwctl expects v9)"}
BOARDS = [
    B.Board("usb", "/dev/ttyACM0", serial="A", info=dict(CURRENT)),
    B.Board("usb", "/dev/ttyACM1", serial="B", info=dict(OLD)),
    B.Board("zenoh", "tcp/10.0.0.5:7447", node="00ff00ff00ff00ff", info=dict(CURRENT)),
]


def test_index_is_an_optional_positional_and_list_is_gone():
    assert P.parse_args([]).index is None
    assert P.parse_args(["2"]).index == "2"
    assert P.parse_args(["--build", "3"]).index == "3"
    assert P.parse_args([]).scout_seconds == 1
    assert isinstance(P.parse_args(["--scout-seconds", "2"]).scout_seconds, int)
    for bad in (["--list"], ["ttyACM0"], ["0x2"], ["--scout-seconds", "1.0"], ["1", "2"]):
        with pytest.raises(SystemExit) as e:
            P.parse_args(bad)
        assert e.value.code == 2


def test_no_index_takes_the_boards_that_need_firmware():
    assert P.todo(BOARDS, None, every=False) == [BOARDS[1]]
    assert P.todo(BOARDS, None, every=True) == BOARDS


def test_an_index_takes_that_board_only_by_the_shared_numbering():
    for i in ("1", "2", "3"):
        assert P.todo(BOARDS, i, every=False) == [B.select(BOARDS, i)]
    with pytest.raises(B.SelectError, match="no board with index 4"):
        P.todo(BOARDS, "4", every=False)


def test_installers_are_private_recipes():
    def cmd(chip, **kw):
        return B.install_command(B.Board("usb", kw.get("port", "/dev/ttyACM0"), serial="S1"), chip)

    assert cmd("esp32s3") == ["just", "_install-esp", "esp32s3", "/dev/ttyACM0"]
    assert cmd("esp8266") == ["just", "_install-esp8266", "/dev/ttyACM0"]
    assert cmd("rp2040") == ["just", "_install-rp2040", "S1"]
    assert cmd("rp2350") == ["just", "_install-rp2350", "/dev/ttyACM0", "S1"]
    assert cmd("rp2350", port="") == ["just", "_install-rp2350", "-", "S1"]
    assert cmd("imxrt1052") == ["just", "_install-rt1050", "/dev/ttyACM0"]
    assert cmd("nrf52833") == ["just", "_install-nrf52", "S1"]
    assert cmd("linux-aarch64") is None


def test_every_install_recipe_exists_in_the_justfile():
    text = (B.REPO / "justfile").read_text()
    for chip in ("esp32", "esp8266", "rp2040", "rp2350", "rt1050", "nrf52833"):
        recipe = B.install_command(B.Board("usb", "/dev/ttyACM0", serial="S1"), chip)[1]
        assert f"\n{recipe} " in text, recipe


def test_the_mesh_identity_reads_the_router_from_remote_env(tmp_path, monkeypatch):
    for name in ("MW_ZENOH_ROUTER", "MW_ADMIN_URL", "XDG_CONFIG_HOME"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("HOME", str(tmp_path))
    linux = B.Board("zenoh", "tcp/10.0.0.5:7447", node="00ff00ff00ff00ff",
                    info={"chip": "linux-aarch64", "node": "00ff00ff00ff00ff"})
    with pytest.raises(B.NotInstalled, match="MW_ZENOH_ROUTER is not set.*just remote router"):
        P.enroll(linux, None)
    P.remote.write(P.remote.path(), {"MW_ZENOH_ROUTER": "tls/mesh.example:443"})
    # With a router (from the file) it goes on, and stops at the LAN rule before any I/O.
    assert "not enrolled: reached over zenoh" in P.enroll(linux, None)


# --- the chain the board is given (check_chain, pinned_ca_sha256) ----------
#
# Built with openssl the way scripts/mesh-pki-rehearsal.sh builds the real
# hierarchy: a P-384 offline root (CA:TRUE pathlen:1), a P-256 issuing CA
# (pathlen:0) certified by it, and P-256 leaves. Built at test time, so the
# fixtures cannot rot.

ORG = "mw-test"
ROOT_CN = f"{ORG} mesh root CA"
CA_CN = f"{ORG} zenoh CA"
CN = "kd240-00ff00ff00ff00ff"


def _ssl(*args, data=None):
    r = subprocess.run(["openssl", *args], input=data, capture_output=True, text=True, timeout=60)
    assert r.returncode == 0, f"openssl {' '.join(args)}: {r.stderr}"
    return r.stdout


class Pki:
    """A hierarchy in `d`: files named <name>.key, <name>.pem."""

    def __init__(self, d):
        self.d = d

    def p(self, name, ext):
        return str(self.d / f"{name}.{ext}")

    def pem(self, name):
        return (self.d / f"{name}.pem").read_text()

    def key(self, name, curve):
        _ssl("ecparam", "-name", curve, "-genkey", "-noout", "-out", self.p(name, "key"))

    def root(self, name=ROOT_CN, out="root"):
        self.key(out, "secp384r1")
        _ssl("req", "-new", "-x509", "-key", self.p(out, "key"), "-sha384", "-days", "7300",
             "-subj", f"/O={ORG}/CN={name}", "-out", self.p(out, "pem"),
             "-addext", "basicConstraints=critical,CA:TRUE,pathlen:1",
             "-addext", "keyUsage=critical,keyCertSign,cRLSign")
        return out

    def self_signed_ca(self, name=CA_CN, out="single"):
        """The single tier's CA, and -- with the issuing CA's name -- an impostor."""
        self.key(out, "prime256v1")
        _ssl("req", "-new", "-x509", "-key", self.p(out, "key"), "-days", "3650",
             "-subj", f"/O={ORG}/CN={name}", "-out", self.p(out, "pem"),
             "-addext", "basicConstraints=critical,CA:TRUE,pathlen:0",
             "-addext", "keyUsage=critical,keyCertSign,cRLSign")
        return out

    def _sign(self, signer, csr, out, exts, sha="-sha384"):
        _ssl("x509", "-req", "-in", csr, "-CA", self.p(signer, "pem"),
             "-CAkey", self.p(signer, "key"), sha, "-days", "3650",
             "-set_serial", str(uuid.uuid4().int % (1 << 63) or 1),
             "-extfile", self._exts(out, exts), "-out", self.p(out, "pem"))
        return out

    def _exts(self, out, exts):
        path = str(self.d / f"{out}.ext")
        with open(path, "w") as f:
            f.write("\n".join(exts) + "\n")
        return path

    def issuing_ca(self, signer="root", name=CA_CN, out="issuing"):
        self.key(out, "prime256v1")
        _ssl("req", "-new", "-key", self.p(out, "key"), "-subj", f"/O={ORG}/CN={name}",
             "-out", self.p(out, "csr"))
        return self._sign(signer, self.p(out, "csr"), out, [
            "basicConstraints=critical,CA:TRUE,pathlen:0",
            "keyUsage=critical,keyCertSign,cRLSign",
            "extendedKeyUsage=serverAuth,clientAuth",
            "subjectKeyIdentifier=hash",
            "authorityKeyIdentifier=keyid:always",
        ])

    def csr(self, cn, out="leaf"):
        self.key(out, "prime256v1")
        _ssl("req", "-new", "-key", self.p(out, "key"), "-subj", f"/CN={cn}",
             "-out", self.p(out, "csr"))
        return (self.d / f"{out}.csr").read_text()

    def client(self, signer, cn, out="leaf"):
        """The leaf for the CSR already made under `out`, signed by `signer`."""
        self._sign(signer, self.p(out, "csr"), out, [
            "basicConstraints=critical,CA:FALSE",
            "keyUsage=critical,digitalSignature",
            "extendedKeyUsage=clientAuth",
            f"subjectAltName=DNS:{cn}",
        ], sha="-sha256")
        return self.pem(out)


@pytest.fixture
def pki(tmp_path):
    if not shutil.which("openssl"):
        raise AssertionError("these tests need the openssl command, as provision.py does")
    return Pki(tmp_path)


def test_a_three_layer_chain_is_accepted_and_pins_the_root(pki):
    pki.root()
    pki.issuing_ca()
    csr = pki.csr(CN)
    leaf = pki.client("issuing", CN)
    root, issuing = pki.pem("root"), pki.pem("issuing")
    pin = P._sha256_of_cert(root)

    # The leaf comes with the issuing CA; the anchor is the root alone.
    body = P.check_chain(leaf + issuing, root, csr, CN, pin)
    assert body.count(P.CERT_BEGIN) == 3
    assert body == leaf + issuing + root, "leaf, issuing CA, then the anchor"
    # The issuing CA may instead arrive with the anchor (the Wyse's ca.crt),
    # or with both halves: one copy of it is kept either way.
    assert P.check_chain(leaf, issuing + root, csr, CN, pin) == body
    assert P.check_chain(leaf + issuing, issuing + root, csr, CN, pin) == body


def test_the_single_tier_chain_still_works(pki):
    pki.self_signed_ca()
    csr = pki.csr(CN)
    leaf = pki.client("single", CN)
    ca = pki.pem("single")
    pin = P._sha256_of_cert(ca)
    assert P.check_chain(leaf, ca, csr, CN, pin) == leaf + ca


def test_a_leaf_alone_under_the_root_is_refused(pki):
    pki.root()
    pki.issuing_ca()
    csr = pki.csr(CN)
    leaf = pki.client("issuing", CN)
    root = pki.pem("root")
    pin = P._sha256_of_cert(root)
    with pytest.raises(B.InstallError, match="verify"):
        P.check_chain(leaf, root, csr, CN, pin)
    with pytest.raises(B.InstallError, match="only the trust anchor"):
        P.check_chain(root, root, csr, CN, pin)


def test_an_intermediate_with_the_issuing_cas_name_but_another_key_is_refused(pki):
    pki.root()
    pki.issuing_ca()
    # Same subject name as the real issuing CA, its own key.
    pki.self_signed_ca(CA_CN, out="impostor")
    csr = pki.csr(CN)
    leaf = pki.client("impostor", CN)
    root, impostor = pki.pem("root"), pki.pem("impostor")
    assert _ssl("x509", "-noout", "-subject", "-nameopt", "RFC2253", data=impostor) == \
        _ssl("x509", "-noout", "-subject", "-nameopt", "RFC2253", data=pki.pem("issuing"))
    with pytest.raises(B.InstallError, match="verify"):
        P.check_chain(leaf + impostor, root, csr, CN, P._sha256_of_cert(root))
    # And the impostor cannot stand in for the anchor: it is not pinned.
    with pytest.raises(B.InstallError, match="not the pinned one"):
        P.check_chain(leaf, impostor, csr, CN, P._sha256_of_cert(root))


def test_four_certificates_are_refused(pki):
    pki.root()
    pki.issuing_ca()
    csr = pki.csr(CN)
    leaf = pki.client("issuing", CN)
    root, issuing = pki.pem("root"), pki.pem("issuing")
    pki.issuing_ca(name=f"{ORG} other CA", out="other")
    other = pki.pem("other")
    with pytest.raises(B.InstallError, match="at most 2"):
        P.check_chain(leaf + issuing + other, root, csr, CN, P._sha256_of_cert(root))
    with pytest.raises(B.InstallError, match="at most 2"):
        P.check_chain(leaf, issuing + other + root, csr, CN, P._sha256_of_cert(root))


def test_the_pin_is_the_last_certificate_of_mw_pki_ca(pki, monkeypatch):
    pki.root()
    pki.issuing_ca()
    root, issuing = pki.pem("root"), pki.pem("issuing")
    chain = pki.d / "ca.crt"
    chain.write_text(issuing + root)  # what the Wyse's ca.crt holds
    monkeypatch.delenv("MW_MESH_CA_SHA256", raising=False)
    monkeypatch.setenv("MW_PKI_CA", str(chain))
    assert P.pinned_ca_sha256() == P._sha256_of_cert(root)
    assert P.pinned_ca_sha256() != P._sha256_of_cert(issuing), "the root, not the issuing CA"
    # A single-certificate file still pins that certificate.
    monkeypatch.setenv("MW_PKI_CA", pki.p("root", "pem"))
    assert P.pinned_ca_sha256() == P._sha256_of_cert(root)
    # Three certificates in the anchor file are refused.
    chain.write_text(issuing + issuing + root)
    monkeypatch.setenv("MW_PKI_CA", str(chain))
    with pytest.raises(B.InstallError, match="at most 2"):
        P.pinned_ca_sha256()


# --- the admin server's TLS (admin_tls) --------------------------------------


def test_the_admin_server_is_trusted_through_mw_auth_ca_alone_when_it_is_set(pki, tmp_path):
    ctx = P.admin_tls({})
    assert ctx.verify_mode == P.ssl.CERT_REQUIRED
    assert ctx.check_hostname
    assert ctx.minimum_version == P.ssl.TLSVersion.TLSv1_2

    pki.self_signed_ca(name="demo TLS CA", out="demo")
    only = P.admin_tls({"MW_AUTH_CA": pki.p("demo", "pem")})
    assert [c["subject"] for c in only.get_ca_certs()] == [((("organizationName", ORG),), (("commonName", "demo TLS CA"),))]
    assert only.verify_mode == P.ssl.CERT_REQUIRED
    assert only.check_hostname
    assert only.minimum_version == P.ssl.TLSVersion.TLSv1_2

    for bad in (str(tmp_path / "missing"), str(tmp_path)):
        with pytest.raises(B.InstallError, match="MW_AUTH_CA"):
            P.admin_tls({"MW_AUTH_CA": bad})
