"""node_name() in admin.py: only a node name, rebuilt from its number, reaches mw-pki.

    pytest -q tests/python/test_admin_node_name.py
"""

import importlib.util
import io
import json
import os

import pytest

_ADMIN = os.path.join(os.path.dirname(__file__), "..", "..", "scripts", "demo", "admin.py")
_SPEC = importlib.util.spec_from_file_location("admin", _ADMIN)
admin = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(admin)


@pytest.mark.parametrize(
    "cn",
    ["kd240-0123456789abcdef", "kd240-0000000000000000", "kd240-ffffffffffffffff"],
)
def test_a_node_name_comes_back_unchanged(cn):
    assert admin.node_name(cn) == cn


@pytest.mark.parametrize(
    "cn",
    [
        "",
        "kd240-",
        "kd240-0123456789abcde",  # 15 digits
        "kd240-0123456789abcdef0",  # 17 digits
        "kd240-0123456789ABCDEF",  # upper case
        "kd240-0123456789abcdeg",
        "kd240-0123456789abcdef\n",
        " kd240-0123456789abcdef",
        "--key=other",
        "kd240-0123456789abcdef --key other",
    ],
)
def test_anything_else_is_refused(cn):
    assert admin.node_name(cn) is None


class _Enrol(admin.Handler):
    """A Handler with no socket behind it: its request is set up by hand and
    its replies are recorded."""

    def __init__(self, body: dict):  # noqa: D107 - skips BaseHTTPRequestHandler's socket setup
        data = json.dumps(body).encode()
        self.path = "/api/enroll"
        self.headers = {"Authorization": "Bearer " + "t" * 20, "Content-Length": str(len(data))}
        self.rfile = io.BytesIO(data)
        self.replies = []

    def reply(self, status, body):
        self.replies.append((status, body))


@pytest.fixture
def enrolment(monkeypatch):
    signed = []
    monkeypatch.setitem(admin.CFG, "issuer", "https://idp.example")
    monkeypatch.setitem(admin.CFG, "allow", {"operator@example.com"})
    monkeypatch.setattr(
        admin,
        "introspect",
        lambda token: {"active": True, "iss": "https://idp.example", "email": "operator@example.com"},
    )

    def sign(csr, cn):
        signed.append(cn)
        return "CERT", "CA"

    monkeypatch.setattr(admin, "sign", sign)
    monkeypatch.setattr(admin, "log", lambda msg: None)
    return signed


CSR = "-----BEGIN CERTIFICATE REQUEST-----\nx\n-----END CERTIFICATE REQUEST-----\n"


def test_the_enrolment_signs_the_rebuilt_node_name(enrolment):
    h = _Enrol({"cn": "kd240-0123456789abcdef", "csr": CSR})
    h.do_POST()
    assert h.replies == [(200, {"certificate": "CERT", "ca": "CA"})]
    assert enrolment == ["kd240-0123456789abcdef"]


def test_the_enrolment_refuses_a_cn_that_is_not_a_node_name(enrolment):
    h = _Enrol({"cn": "kd240-0123456789abcdef --key other", "csr": CSR})
    h.do_POST()
    assert h.replies == [(400, {"error": "the CN must be kd240-<16 lowercase hex digits>"})]
    assert enrolment == []
