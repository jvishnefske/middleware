"""`just push` (push.py): which mwctl command a file becomes and the argv for
a discovered board (`lan`) and for a node behind the router (`remote`). Pure:
nothing is run."""

from __future__ import annotations

import pytest

import boards as B
import push as P

NODE = "310441d265f82484"
USB = B.Board(transport="usb", address="/dev/ttyACM0", serial="A1", info={"chip": "rp2350"})
ZENOH = B.Board(transport="zenoh", address="tcp/10.0.0.5:7447", node=NODE, info={"chip": "imxrt1052", "node": NODE})
UDP = B.Board(transport="udp", address="192.168.1.50", info={"chip": "ecp5"})
LISTEN = B.Board(transport="zenoh-listen", address="tcp/0.0.0.0:7447", node=NODE, info={"chip": "rt1050"})


def test_a_wasm_file_is_a_payload_and_an_image_is_firmware():
    assert P.file_kind("blink.wasm") == "payload"
    assert P.file_kind("dir/Blink.WASM") == "payload"
    for image in ("rp-base-rp2350-0.6-update.uf2", "esp-base.bin", "imxrt-base-0.6.slot"):
        assert P.file_kind(image) == "firmware"
    with pytest.raises(P.PushError, match=r"\.wasm"):
        P.file_kind("notes.txt")


def test_payload_argv_is_upload_start_and_firmware_argv_is_fw_update():
    link = ["--port", "/dev/ttyACM0"]
    assert P.command("mwctl", link, "a.wasm", [], 300) == [
        "mwctl", "--port", "/dev/ttyACM0", "--timeout", "300", "upload", "a.wasm", "--start"]
    assert P.command("mwctl", link, "a.uf2", ["--key", "k"], 300) == [
        "mwctl", "--port", "/dev/ttyACM0", "--timeout", "300", "fw", "update", "a.uf2", "--key", "k"]
    # No --timeout where the board connects to us (zenoh-listen).
    assert P.command("mwctl", ["--zenoh-listen", "tcp/0.0.0.0:7447", "--node", NODE], "a.slot", ["--pkcs11", "mw-release"], None) == [
        "mwctl", "--zenoh-listen", "tcp/0.0.0.0:7447", "--node", NODE, "fw", "update", "a.slot", "--pkcs11", "mw-release"]


def test_lan_argv_goes_directly_to_the_board(monkeypatch):
    monkeypatch.delenv("MW_USB_TIMEOUT_MS", raising=False)
    monkeypatch.delenv("MW_NET_TIMEOUT_MS", raising=False)
    assert P.lan_command("mwctl", USB, "a.wasm", []) == [
        "mwctl", "--port", "/dev/ttyACM0", "--timeout", "300", "upload", "a.wasm", "--start"]
    assert P.lan_command("mwctl", ZENOH, "a.wasm", ["--key", "k"]) == [
        "mwctl", "--zenoh", "tcp/10.0.0.5:7447", "--node", NODE, "--timeout", "300",
        "upload", "a.wasm", "--start", "--key", "k"]
    monkeypatch.setenv("MW_USB_TIMEOUT_MS", "900")
    monkeypatch.setenv("MW_NET_TIMEOUT_MS", "2500")
    assert P.lan_command("mwctl", USB, "a.wasm", [])[3:5] == ["--timeout", "900"]
    assert P.lan_command("mwctl", ZENOH, "a.wasm", ["--key", "k"])[5:7] == ["--timeout", "2500"]
    assert "--timeout" not in P.lan_command("mwctl", LISTEN, "a.slot", ["--key", "k"])


def test_lan_refuses_what_mwctl_would_refuse_later():
    with pytest.raises(P.PushError, match="set MW_SIGNER"):
        P.lan_command("mwctl", ZENOH, "a.wasm", [])  # over Zenoh only signed
    with pytest.raises(P.PushError, match="UDP"):
        P.lan_command("mwctl", UDP, "a.bin", [])  # mwctl --udp has no fw
    bootsel = B.Board(transport="usb", address="", kind=B.USB_KINDS[(0x2E8A, 0x000F)], serial="S")
    with pytest.raises(P.PushError, match="just provision"):
        P.lan_command("mwctl", bootsel, "a.uf2", [])


def test_remote_argv_goes_through_the_router_over_mtls(monkeypatch):
    monkeypatch.delenv("MW_NET_TIMEOUT_MS", raising=False)
    got = P.remote_command("mwctl", "tls/mesh.example:443", "/etc/mesh/tls", NODE.upper(), "a.wasm", ["--pkcs11", "mw-release"])
    assert got == [
        "mwctl", "--zenoh", "tls/mesh.example:443", "--zenoh-tls-dir", "/etc/mesh/tls", "--node", NODE,
        "--timeout", "300", "upload", "a.wasm", "--start", "--pkcs11", "mw-release"]
    got = P.remote_command("mwctl", "tls/mesh.example:443", "/etc/mesh/tls", NODE, "a.slot", ["--key", "k"])
    assert got[-5:] == ["fw", "update", "a.slot", "--key", "k"]
    with pytest.raises(P.PushError, match="16 hex digits"):
        P.remote_command("mwctl", "tls/mesh.example:443", "/t", "3104", "a.wasm", ["--key", "k"])
    with pytest.raises(P.PushError, match="set MW_SIGNER"):
        P.remote_command("mwctl", "tls/mesh.example:443", "/t", NODE, "a.wasm", [])
    with pytest.raises(P.PushError, match="tls/host:port"):
        P.remote_command("mwctl", "tcp/mesh.example:7447", "/t", NODE, "a.wasm", ["--key", "k"])


def test_no_index_uses_the_only_board_and_lists_several():
    assert P.pick([ZENOH], None) is ZENOH
    with pytest.raises(P.PushError, match="no board found"):
        P.pick([], None)
    with pytest.raises(P.PushError) as e:
        P.pick([USB, ZENOH], None)
    text = str(e.value)
    assert "2 boards" in text and "/dev/ttyACM0" in text and "tcp/10.0.0.5:7447" in text
    assert [ln.split()[0] for ln in text.splitlines()[1:]] == ["1", "2"]
    # With an index: the same selection `provision` and `provision erase` use.
    assert P.pick([USB, ZENOH], "2") is B.select([USB, ZENOH], "2") is ZENOH
    with pytest.raises(P.PushError, match="no board with index 3"):
        P.pick([USB, ZENOH], "3")


def test_remote_needs_the_router_and_the_tls_directory(tmp_path, monkeypatch, capsys):
    f = tmp_path / "x.wasm"
    f.write_bytes(b"\0asm")
    for name in ("MW_ZENOH_ROUTER", "MW_ZENOH_TLS_DIR", "MW_AUTH_ISSUER", "MW_ADMIN_URL", "XDG_CONFIG_HOME"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("MW_HIL_KEY", "k")
    monkeypatch.setattr(P.B, "build_mwctl", lambda: (_ for _ in ()).throw(AssertionError("no build before the checks")))
    assert P.main(["remote", str(f), NODE]) == 1
    err = capsys.readouterr().err
    assert "MW_ZENOH_ROUTER is not set" in err and "just remote router" in err
    monkeypatch.setenv("MW_ZENOH_ROUTER", "tls/mesh.example:443")
    assert P.main(["remote", str(f), NODE]) == 1
    assert "MW_ZENOH_TLS_DIR is not set" in capsys.readouterr().err


def test_usage_errors(capsys):
    for argv in ([], ["wan", "a.wasm"], ["lan"], ["remote", "a.wasm"], ["lan", "a.wasm", "1", "2"]):
        assert P.main(argv) == 2
        assert "usage: just push" in capsys.readouterr().err


def test_hello_is_the_built_in_payload_and_a_success_names_the_next_step(tmp_path, monkeypatch, capsys):
    monkeypatch.setattr(P.B, "build_mwctl", lambda: B.Mwctl("mwctl"))
    monkeypatch.setattr(P.B, "discover", lambda mw, problems=None: [USB])
    monkeypatch.setattr(P.B, "signing_args", lambda: [])
    ran = []

    def fake_run(cmd):
        # Read while mwctl would: the file is this run's own and gone afterwards.
        wasm = P.os.path.dirname(cmd[-2])
        ran.append((cmd, open(cmd[-2], "rb").read(), P.os.stat(wasm).st_mode & 0o777))
        return 0

    monkeypatch.setattr(P, "run", fake_run)
    monkeypatch.chdir(tmp_path)
    assert P.main(["lan", "hello"]) == 0
    cmd, sent, mode = ran[0]
    assert cmd[-3] == "upload" and cmd[-1] == "--start" and cmd[-2].endswith("/hello.wasm")
    assert sent == B.hil_payload("hello from just push") and mode == 0o700
    assert not P.os.path.exists(cmd[-2])  # nothing left behind, and no fixed name to replace
    assert "next: just discover" in capsys.readouterr().out
    # A failed push names nothing as next.
    monkeypatch.setattr(P, "run", lambda cmd: 1)
    assert P.main(["lan", "hello"]) == 1
    assert "next:" not in capsys.readouterr().out
