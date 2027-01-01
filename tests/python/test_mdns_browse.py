"""_query_messages() in scripts/mdns-browse.py binds its socket to the mDNS
group, not to every address, and sends its query to the group.

    pytest -q tests/python/test_mdns_browse.py
"""

import importlib.util
import os
import socket

_PATH = os.path.join(os.path.dirname(__file__), "..", "..", "scripts", "mdns-browse.py")
_SPEC = importlib.util.spec_from_file_location("mdns_browse", _PATH)
mdns_browse = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(mdns_browse)


class FakeSocket:
    """Records what _query_messages does with its socket and answers once."""

    def __init__(self, *args):
        self.args = args
        self.bound = None
        self.sent = []
        self.options = []
        self.closed = False
        self._answers = [b"answer"]

    def setsockopt(self, level, name, value):
        self.options.append((level, name, value))

    def bind(self, address):
        self.bound = address

    def settimeout(self, seconds):
        self.timeout = seconds

    def sendto(self, data, address):
        self.sent.append((data, address))

    def recvfrom(self, size):
        if self._answers:
            return self._answers.pop(), (mdns_browse.GROUP, mdns_browse.PORT)
        raise socket.timeout

    def close(self):
        self.closed = True


def test_the_socket_is_bound_to_the_group_and_queries_go_there(monkeypatch):
    made = []

    def fake_socket(*args):
        s = FakeSocket(*args)
        made.append(s)
        return s

    monkeypatch.setattr(mdns_browse.socket, "socket", fake_socket)
    msgs = mdns_browse._query_messages("_mw-node._tcp.local", 0.3, q=b"q")

    (sock,) = made
    assert sock.bound == ("224.0.0.251", 5353)
    assert sock.bound != ("", mdns_browse.PORT)
    assert sock.sent[0] == (b"q", ("224.0.0.251", 5353))
    assert msgs == [b"answer"]
    assert sock.closed
    membership = socket.inet_aton("224.0.0.251") + socket.inet_aton("0.0.0.0")
    assert (socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP, membership) in sock.options
