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
    monkeypatch.setattr(B, "console_exchange", lambda port, send, seconds: b"")  # quiet, not U-Boot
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
    assert [ln.split()[0] for ln in only_lan if ln.split()[0].isdigit()] == ["3"]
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


# ---- the next step, under each board

def _usb(info=None, kind=None, address="/dev/ttyACM0", **kw):
    return B.Board("usb", address, kind, info=info, **kw)


CURRENT = {"chip": "rp2350", "ABI": "v10", "payload status": "empty"}


def test_next_step_follows_the_boards_state():
    bootsel = B.USB_KINDS[(0x2E8A, 0x000F)]
    kd = next(k for _v, _p, k in B.USB_KINDS_MATCHED if k.family == "kd240-console")
    step = lambda b, **kw: B.next_step(b, 2, signing=False, router=False, **kw)
    # In a ROM bootloader, silent, or on another ABI: an install, by index.
    (line,) = step(_usb(kind=bootsel, address="", usb_path="1-2"))
    assert line.startswith("next: just provision flash 2 ") and "BOOTSEL" in line
    (line,) = step(_usb(kind=B.JLINK, address="", serial="123"))
    assert line.startswith("next: just provision flash 2 --chip <chip>")
    assert step(_usb())[0].startswith("next: just provision 2 ")
    assert step(_usb(kind=kd, address="/dev/ttyUSB1"))[0].startswith("next: just discover again")
    assert step(_usb({**CURRENT, "ABI": "v9 (this mwctl expects v10)"}))[0].startswith("next: just provision 2 ")
    # Current and empty: the built-in payload, and what the board will accept.
    (line,) = step(_usb(CURRENT), trust="unclaimed")
    assert line.startswith("next: just push lan hello 2 ") and "unsigned payload is accepted" in line
    (line,) = step(_usb(CURRENT), trust="claimed")
    assert "it pinned a key: set MW_SIGNER (pkcs11:<LABEL> or a key file) first" in line
    (line,) = B.next_step(_usb(CURRENT), 2, trust="claimed", signing=True, router=False)
    assert "signed with the key that is set" in line
    (line,) = step(B.Board("zenoh", "tcp/10.0.0.5:7447", node=N1, info=CURRENT), trust="unclaimed")
    assert "over Zenoh only signed uploads are taken" in line
    # A payload is there: nothing is owed, and the replace command is named.
    (line,) = step(_usb({**CURRENT, "payload status": "running"}), trust="unclaimed")
    assert line.startswith("ready: payload running. To replace it: just push lan <file.wasm> 2 ")
    # A chip with no payload runtime is done once its firmware is current.
    (line,) = step(_usb({**CURRENT, "chip": "rp2040"}))
    assert line.startswith("next: nothing") and "push" not in line


def test_a_linux_board_on_usb_is_also_told_its_mesh_step():
    linux = {**CURRENT, "chip": "linux-aarch64"}
    push, mesh = B.next_step(_usb(linux), 1, trust="unclaimed", signing=False, router=False)
    assert push.startswith("next: just push lan hello 1 ")
    assert mesh.startswith("mesh: just provision 1 ") and "after: just remote router <tls/host:port>" in mesh
    _push, mesh = B.next_step(_usb(linux), 1, signing=False, router=True)
    assert "just remote" not in mesh
    # Over the LAN an identity is not given by default (provision.enroll), so no mesh line.
    assert len(B.next_step(B.Board("zenoh", "tcp/10.0.0.5:7447", node=N1, info=linux), 1,
                           signing=False, router=False)) == 1


def test_trust_info_is_read_as_claimed_or_unclaimed():
    assert B.parse_trust("trust:            unclaimed (any upload is accepted; the first claim pins a key)\n") == "unclaimed"
    assert B.parse_trust("trust:            claimed\nkey: ab12\n") == "claimed"
    assert B.parse_trust("mwctl: sys/trust/info: NotFound\n") is None


def test_the_listing_puts_each_boards_next_step_under_it(monkeypatch):
    for name in ("MW_SIGNER", "MW_HIL_KEY", "MW_HIL_PKCS11", "XDG_CONFIG_HOME"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("HOME", "/nonexistent")
    board = _usb(CURRENT)
    lines = D.report([board], ("usb",), 1, trust={id(board): "unclaimed"})
    assert lines[1].split()[0] == "1" and lines[2].strip().startswith("next: just push lan hello 1 ")
    assert "unclaimed" in lines[2]
    assert D.report([], ("usb",), 1)[1].startswith("next: plug a board in")


def test_only_a_current_payload_board_is_asked_for_its_trust():
    asked = []

    class Mw:
        def run(self, board, *args, **kw):
            asked.append(args)
            return Result(0, out="trust:            unclaimed (any upload is accepted)\n")

    assert D.trust_of(Mw(), _usb(CURRENT)) == "unclaimed" and asked == [("trust", "info")]
    asked.clear()
    for quiet in (_usb(), _usb({**CURRENT, "ABI": "v9 (this mwctl expects v10)"}), _usb({**CURRENT, "chip": "esp8266"})):
        assert D.trust_of(Mw(), quiet) is None
    assert asked == []


def test_the_three_steps_name_the_three_commands():
    lines = B.steps()
    assert [ln.split()[0] for ln in lines[1:]] == ["1.", "2.", "3."]
    assert [ln.split()[1:3] for ln in lines[1:]] == [["just", "discover"], ["just", "provision"], ["just", "push"]]


# ---- a KD240 stopped at U-Boot

KD_KIND = next(k for _v, _p, k in B.USB_KINDS_MATCHED if k.family == "kd240-console")


def test_a_silent_kd240_at_the_uboot_prompt_is_told_to_boot():
    kd = _usb(kind=KD_KIND, address="/dev/ttyUSB1")
    (line,) = B.next_step(kd, 1, uboot=True)
    assert line.startswith("next: just provision boot 1 ") and "U-Boot prompt" in line
    lines = D.report([kd], ("usb",), 1, uboot=frozenset({id(kd)}))
    assert lines[2].strip().startswith("next: just provision boot 1 ")
    # Not at the prompt: it may only be booting.
    assert B.next_step(kd, 1)[0].startswith("next: just discover again")


def test_the_prompt_is_recognised_and_boot_is_typed_only_at_it():
    sent = []

    def at_prompt(port, send, seconds):
        sent.append(send)
        return b"\r\nZynqMP> " if b"boot" not in send else b"boot\r\nDevice 0: ..."

    assert B.at_uboot_prompt("/dev/ttyUSB1", at_prompt)
    assert B.uboot_boot("/dev/ttyUSB1", at_prompt) and sent[-1] == b"\x03boot\r"
    sent.clear()
    quiet = lambda port, send, seconds: sent.append(send) or b""
    assert not B.at_uboot_prompt("/dev/ttyUSB1", quiet)
    assert not B.uboot_boot("/dev/ttyUSB1", quiet)
    assert not any(b"boot" in s for s in sent)  # nothing typed at a console that is not U-Boot

    def gone(port, send, seconds):
        raise OSError("no such device")

    assert not B.at_uboot_prompt("/dev/ttyUSB1", gone)


def test_provision_boot_resumes_only_a_silent_kd240_console(monkeypatch, capsys):
    kd = _usb(kind=KD_KIND, address="/dev/ttyUSB1")
    other = _usb(CURRENT)
    monkeypatch.setattr(B, "build_mwctl", lambda: None)
    monkeypatch.setattr(B, "discover", lambda mw, kinds: [other, kd])
    typed = []
    monkeypatch.setattr(B, "uboot_boot", lambda port: typed.append(port) or True)
    assert B.boot_main([]) == 0 and typed == ["/dev/ttyUSB1"]  # the only console needs no index
    assert "next: just discover" in capsys.readouterr().out
    assert B.boot_main(["1"]) == 1 and "not a KD240 console" in capsys.readouterr().err
    monkeypatch.setattr(B, "uboot_boot", lambda port: False)
    assert B.boot_main(["2"]) == 1 and "not at a U-Boot prompt" in capsys.readouterr().err
    kd.info = {"chip": "linux-aarch64"}
    assert B.boot_main(["2"]) == 0 and "nothing to do" in capsys.readouterr().out


# ---- a KD240 that our own probe stopped at U-Boot is booted again

COUNTDOWN = b"Hit any key to stop autoboot:  2 \x08\x08\x08 1 "
NODE_FRAME = b"\x02\x03R\x07sys/loghello again\x00"


class Console:
    """A fake KD240 console: what each passive listen hears, in order, and
    whether it sits at the U-Boot prompt. Records everything written."""

    def __init__(self, windows=(), prompt=False):
        self.windows = list(windows)
        self.prompt = prompt
        self.written: list[bytes] = []

    def __call__(self, port, send, seconds):
        if send:
            self.written.append(send)
            if b"boot" in send:
                self.prompt = False
                return b"boot\r\nDevice 0: ..."
            return b"\r\nZynqMP> " if self.prompt else b""
        return self.windows.pop(0) if self.windows else b""


def test_a_console_is_settled_unless_it_is_printing_a_boot():
    assert B.console_settled("/dev/ttyUSB1", Console())  # silent
    assert B.console_settled("/dev/ttyUSB1", Console([NODE_FRAME]))  # a running node's publication
    booting = Console([b"U-Boot 2025.01", COUNTDOWN, b"Starting kernel ...\r\n\r\n"])
    assert B.console_settled("/dev/ttyUSB1", booting) and booting.windows == []
    assert booting.written == []  # listening only: a byte now would stop the countdown
    stuck = Console([COUNTDOWN] * 100)
    assert not B.console_settled("/dev/ttyUSB1", stuck, window=1.5, limit=6)
    assert len(stuck.windows) == 96 and stuck.written == []


def _kd240(monkeypatch, answers, console):
    calls = []
    clock = {"t": 0.0}

    def run(cmd, **kw):
        calls.append(cmd)
        ok = answers.pop(0) if answers else True
        return Result(0, out="chip: linux-aarch64\n") if ok else Result(1, err="sys/info: no response")

    monkeypatch.setattr(B.subprocess, "run", run)
    monkeypatch.setattr(B.time, "monotonic", lambda: clock["t"])
    monkeypatch.setattr(B.time, "sleep", lambda s: clock.__setitem__("t", clock["t"] + s))
    monkeypatch.setattr(B, "console_exchange", console)
    monkeypatch.delenv("MW_HIL_KD240_WAIT_S", raising=False)
    return B.Board("usb", "/dev/ttyUSB1", KD_KIND), calls


def test_a_kd240_stopped_at_uboot_is_booted_and_waited_for(monkeypatch, capsys):
    console = Console(prompt=True)
    kd, calls = _kd240(monkeypatch, [False, False, False, True], console)
    assert B.Mwctl("mwctl").info(kd) == {"chip": "linux-aarch64"}
    assert console.written.count(b"\x03boot\r") == 1
    assert len(calls) == 4  # the probe, then one a second until Linux answers
    err = capsys.readouterr().err
    assert "/dev/ttyUSB1" in err and "U-Boot prompt" in err and "typed boot" in err


def test_a_silent_kd240_not_at_uboot_gets_nothing_typed(monkeypatch):
    console = Console()
    kd, calls = _kd240(monkeypatch, [False], console)
    with pytest.raises(RuntimeError, match="no response"):
        B.Mwctl("mwctl").info(kd)
    assert not any(b"boot" in w for w in console.written) and len(calls) == 1


def test_a_kd240_that_is_booting_is_not_probed_until_its_kernel_starts(monkeypatch):
    console = Console([b"Xilinx Zynq MP First Stage Boot Loader", COUNTDOWN, b"Starting kernel ...\r\n"])
    kd, calls = _kd240(monkeypatch, [True], console)
    order = []
    monkeypatch.setattr(B.subprocess, "run",
                        lambda cmd, **kw: order.append(len(console.windows)) or Result(0, out="chip: linux-aarch64\n"))
    B.Mwctl("mwctl").info(kd)
    assert order == [0]  # the probe went out after the whole countdown had been heard
