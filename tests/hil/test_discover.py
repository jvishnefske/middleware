"""Discovery without hardware: which sources each kind reads, the scan window
handed to `mwctl scout`, a failing scout, and the one numbering `discover`,
`provision`, `provision erase` and `push lan` share. Pure: USB, the LAN and
mwctl are replaced."""

from __future__ import annotations

import pytest

import boards as B
import discover as D

N1, N2, N3 = "1111222233334444", "310441d265f82484", "77b67d8e9011adef"


class FakeMw:
    """Answers sys/info with the board's own node; counts what was asked."""

    def __init__(self, scouted=(), scout_error=None):
        self.scouted = list(scouted)
        self.scout_error = scout_error
        self.scouts: list[object] = []
        self.asked: list[str] = []

    def scout(self, seconds):
        self.scouts.append(seconds)
        if self.scout_error:
            raise B.ScoutError(self.scout_error)
        return list(self.scouted)

    def info(self, board):
        self.asked.append(board.address)
        node = board.node or {"/dev/ttyACM0": "aaaaaaaaaaaaaaaa", "/dev/ttyACM1": "bbbbbbbbbbbbbbbb"}[board.address]
        return {"chip": "rp2350", "node": node}


def tty(path: str, serial: str) -> dict:
    return {"path": path, "vid": 0x2E8A, "pid": 0x0009, "product": "rp-base", "serial": serial,
            "usb": f"/sys/{serial}", "interface": 0}


@pytest.fixture
def bench(monkeypatch):
    """Two USB boards, DNS-SD announcing one node; MW_HIL_LAN empty."""
    calls = {"usb": 0, "mdns": []}

    def ttys():
        calls["usb"] += 1
        return [tty("/dev/ttyACM0", "A"), tty("/dev/ttyACM1", "B")]

    def browse(seconds):
        calls["mdns"].append(seconds)
        return [B.Board("zenoh", "tcp/10.0.0.7:7447", node=N3)]

    monkeypatch.setattr(B, "usb_ttys", ttys)
    monkeypatch.setattr(B, "usb_devices", lambda: [])
    monkeypatch.setattr(B, "dnssd_browse", browse)
    for name in ("MW_HIL_LAN", "MW_HIL_PORTS"):
        monkeypatch.delenv(name, raising=False)
    return calls


def zenoh(node: str, host: str) -> B.Board:
    return B.Board("zenoh", f"tcp/{host}:7447", node=node)


def test_usb_only_never_scans_the_lan(bench):
    mw = FakeMw(scouted=[zenoh(N1, "10.0.0.5")])
    got = B.discover(mw, kinds=("usb",))
    assert [b.address for b in got] == ["/dev/ttyACM0", "/dev/ttyACM1"]
    assert mw.scouts == [] and bench["mdns"] == []


def test_lan_only_never_reads_usb(bench, monkeypatch):
    monkeypatch.setenv("MW_HIL_LAN", "udp:192.168.1.50")
    mw = FakeMw(scouted=[zenoh(N1, "10.0.0.5")])
    got = B.discover(mw, kinds=("lan",), scout_seconds=2)
    assert bench["usb"] == 0
    assert mw.scouts == [2] and bench["mdns"] == [2]
    assert {b.transport for b in got} == {"zenoh", "udp"}
    assert len(got) == 3  # scouted, announced, and the one MW_HIL_LAN names


def test_both_kinds_list_usb_first_then_the_lan_in_a_stable_order(bench):
    a = B.discover(FakeMw(scouted=[zenoh(N2, "10.0.0.9"), zenoh(N1, "10.0.0.5")]))
    b = B.discover(FakeMw(scouted=[zenoh(N1, "10.0.0.5"), zenoh(N2, "10.0.0.9")]))
    order = [x.node or x.address for x in a]
    assert order == ["/dev/ttyACM0", "/dev/ttyACM1", N1, N2, N3]
    assert order == [x.node or x.address for x in b]  # whatever order the scan answered in
    # The USB boards keep their numbers whether or not the LAN was scanned.
    usb = B.discover(FakeMw(), kinds=("usb",))
    assert [x.address for x in usb] == order[:2]


def test_one_board_on_usb_and_the_lan_is_listed_once_under_usb(bench):
    mw = FakeMw(scouted=[zenoh("aaaaaaaaaaaaaaaa", "10.0.0.5")])
    got = B.discover(mw)
    assert [b.transport for b in got] == ["usb", "usb", "zenoh"]
    assert got[2].node == N3


def test_unknown_kind_is_refused(bench):
    with pytest.raises(ValueError, match="usb or lan"):
        B.discover(FakeMw(), kinds=("wan",))


def test_a_failing_scout_is_reported_and_the_rest_is_still_found(bench, capsys):
    problems: list[str] = []
    mw = FakeMw(scout_error="mwctl scout failed (exit 2): --seconds: '1.0' is not a number")
    got = B.discover(mw, problems=problems)
    assert "is not a number" in problems[0]
    assert "is not a number" in capsys.readouterr().err
    assert [b.transport for b in got] == ["usb", "usb", "zenoh"]  # USB and DNS-SD still listed


class Result:
    def __init__(self, code=0, out="", err=""):
        self.returncode, self.stdout, self.stderr = code, out, err


def test_scout_seconds_reach_mwctl_as_a_whole_number(monkeypatch):
    seen = []
    monkeypatch.setattr(B.subprocess, "run", lambda cmd, **kw: seen.append(cmd) or Result())
    mw = B.Mwctl("mwctl")
    for seconds in (1, 1.0, 0.4, 2.5, "3"):
        mw.scout(seconds)
    assert [cmd[1:] for cmd in seen] == [["scout", "--seconds", n] for n in ("1", "1", "1", "3", "3")]
    for bad in (0, -1):
        with pytest.raises(ValueError, match="positive"):
            mw.scout(bad)


def test_scout_exit_status_is_checked_and_stderr_surfaced(monkeypatch):
    monkeypatch.setattr(B.subprocess, "run",
                        lambda cmd, **kw: Result(2, err="mwctl: --seconds: '1.0' is not a number\n"))
    with pytest.raises(B.ScoutError) as e:
        B.Mwctl("mwctl").scout(1)
    assert "exit 2" in str(e.value) and "'1.0' is not a number" in str(e.value)


def test_timeouts_default_to_300_ms_and_follow_the_environment(monkeypatch):
    seen = []
    monkeypatch.setattr(B.subprocess, "run", lambda cmd, **kw: seen.append(cmd) or Result())
    monkeypatch.delenv("MW_USB_TIMEOUT_MS", raising=False)
    monkeypatch.delenv("MW_NET_TIMEOUT_MS", raising=False)
    usb = B.Board("usb", "/dev/ttyACM0")
    lan = zenoh(N1, "10.0.0.5")
    udp = B.Board("udp", "192.168.1.50")
    listen = B.Board("zenoh-listen", "tcp/0.0.0.0:7447", node=N1)
    mw = B.Mwctl("mwctl")
    assert mw.timeout_ms == 300
    mw.run(usb, "info")
    mw.run(lan, "info")
    assert seen[0] == ["mwctl", "--port", "/dev/ttyACM0", "--timeout", "300", "info"]
    assert seen[1] == ["mwctl", "--zenoh", "tcp/10.0.0.5:7447", "--node", N1, "--timeout", "300", "info"]
    monkeypatch.setenv("MW_USB_TIMEOUT_MS", "800")
    monkeypatch.setenv("MW_NET_TIMEOUT_MS", "2000")
    assert (mw.timeout_for(usb), mw.timeout_for(lan), mw.timeout_for(udp)) == (800, 2000, 2000)
    assert mw.timeout_for(listen) is None  # the board connects to us: no per-request timeout
    seen.clear()
    mw.run(lan, "os", "info", timeout_ms=1500)  # a caller's own value wins
    assert seen[0][5:7] == ["--timeout", "1500"]
    monkeypatch.setenv("MW_USB_TIMEOUT_MS", "soon")
    with pytest.raises(ValueError, match="MW_USB_TIMEOUT_MS"):
        mw.timeout_for(usb)


def test_kd240_console_gets_one_short_probe_unless_a_wait_is_asked_for(monkeypatch):
    calls = []
    clock = {"t": 0.0}
    monkeypatch.setattr(B.subprocess, "run", lambda cmd, **kw: calls.append(cmd) or Result(1, err="no response"))
    monkeypatch.setattr(B.time, "monotonic", lambda: clock["t"])
    monkeypatch.setattr(B.time, "sleep", lambda s: clock.__setitem__("t", clock["t"] + s))
    monkeypatch.delenv("MW_HIL_KD240_WAIT_S", raising=False)
    kd = B.Board("usb", "/dev/ttyUSB1", B.USB_KINDS_MATCHED[0][2])
    with pytest.raises(RuntimeError, match="no response"):
        B.Mwctl("mwctl").info(kd)
    assert len(calls) == 1 and calls[0][3:5] == ["--timeout", "300"]
    calls.clear()
    monkeypatch.setenv("MW_HIL_KD240_WAIT_S", "5")
    with pytest.raises(RuntimeError):
        B.Mwctl("mwctl").info(kd)
    assert len(calls) == 6  # one probe, then one a second until the deadline


def test_one_mwctl_build_covers_scout_tls_and_auth(monkeypatch):
    seen = []
    monkeypatch.setattr(B.subprocess, "run", lambda cmd, **kw: seen.append(cmd) or Result())
    monkeypatch.delenv("MWCTL", raising=False)
    mw = B.build_mwctl()
    assert seen == []  # built when first used, so a USB list with no board builds nothing
    assert mw.exe == str(B.REPO / "target/release/mwctl") and mw.exe == mw.exe
    assert seen == [["cargo", "build", "--quiet", "--release", "-p", "mwctl", "--features", "zenoh,auth"]]
    monkeypatch.setenv("MWCTL", "/opt/mwctl")
    assert B.build_mwctl().exe == "/opt/mwctl" and len(seen) == 1  # a given binary is not rebuilt


# ---- the shared numbering

BOARDS = [
    B.Board("usb", "/dev/ttyACM0", serial="0123ABCD", info={"chip": "imxrt1052"}),
    B.Board("usb", "/dev/ttyACM1", serial="9999FFFF", info={"chip": "nrf52833"}),
    B.Board("zenoh", "tcp/10.0.0.5:7447", node="00ff00ff00ff00ff", info={"chip": "rp2350"}),
]


def test_a_kind_filter_keeps_each_boards_own_index():
    every = B.numbered(BOARDS)
    assert [ln.split()[0] for ln in every] == ["1", "2", "3"]
    lan = B.numbered(BOARDS, kinds=("lan",))
    assert len(lan) == 1 and lan[0].split()[0] == "3" and lan[0] == every[2]
    assert B.numbered(BOARDS, kinds=("usb",)) == every[:2]


def test_the_listing_prints_the_index_select_takes():
    lines = D.report(BOARDS, B.KINDS, 1)
    for i, board in enumerate(BOARDS, 1):
        (line,) = [ln for ln in lines if ln.split()[:1] == [str(i)]]
        assert (board.address in line) and B.select(BOARDS, str(i)) is board
    assert any(ln.startswith("USB: 2 board(s)") for ln in lines)
    assert any(ln.startswith("LAN: 1 board(s)") for ln in lines)
    only_lan = D.report(BOARDS, ("lan",), 1)
    assert not any(ln.startswith("USB") for ln in only_lan)
    assert [ln.split()[0] for ln in only_lan if ln.startswith(" ")] == ["3"]
    assert D.report([], ("usb",), 1)[0] == "USB: 0 board(s)"


def test_discover_arguments():
    assert D.parse_args([]) == (("usb", "lan"), 1)
    assert D.parse_args(["usb"]) == (("usb",), 1)
    assert D.parse_args(["lan", "5"]) == (("lan",), 5)
    assert D.parse_args(["4"]) == (("usb", "lan"), 4)
    for bad in (["wan"], ["lan", "1.5"], ["lan", "0"], ["lan", "1", "2"], ["--list"]):
        with pytest.raises(D.UsageError):
            D.parse_args(bad)


def test_discover_usage_error_exits_2(capsys):
    assert D.main(["wan"]) == 2
    assert "usage: just discover [lan|usb] [seconds]" in capsys.readouterr().err


def test_discover_usb_with_no_board_builds_nothing(monkeypatch, capsys):
    monkeypatch.setattr(B, "usb_ttys", lambda: [])
    monkeypatch.setattr(B, "usb_devices", lambda: [])
    monkeypatch.setattr(B.subprocess, "run", lambda *a, **k: (_ for _ in ()).throw(AssertionError("nothing to run")))
    assert D.main(["usb"]) == 0
    assert "USB: 0 board(s)" in capsys.readouterr().out


def test_kd240_details_are_part_of_the_listing():
    class Mw:
        def run(self, board, *args, **kw):
            if args == ("manifest",):
                return Result(0, out="board: kd240\nlinks: zenoh\n")
            return Result(1, err="mwctl: sys/os: NotFound\n")

    kd = B.Board("zenoh", "tcp/192.168.1.134:7447", node=N3, info={"chip": "linux-aarch64", "node": N3})
    assert D.is_kd240(kd) and not D.is_kd240(BOARDS[0])
    assert D.kd240_details(Mw(), kd) == ["board: kd240", "os info: not an A/B root (sys/os is not served)"]
    lines = D.report([kd], B.KINDS, 1, details={id(kd): D.kd240_details(Mw(), kd)})
    assert any(ln.strip() == "board: kd240" for ln in lines)
