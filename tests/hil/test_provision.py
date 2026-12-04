"""`just provision [index]` (provision.py): its arguments, which boards it
installs on, and the private recipes the installers are. Pure."""

from __future__ import annotations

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
