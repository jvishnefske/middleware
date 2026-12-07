"""`just provision flash` (flash.py): which USB devices it knows a ROM or
probe path for, what it would run, and what it leaves alone. Pure: sysfs is
a directory the test builds, and nothing is asked or flashed."""

from __future__ import annotations

from pathlib import Path

import pytest

import boards as B
import flash as F

CURRENT = {"ABI": "v9"}


def _device(root: Path, name: str, vid: str, pid: str, product: str = "", serial: str = "") -> None:
    """A USB device with no tty (a ROM bootloader, a bare probe)."""
    d = root / "bus/usb/devices" / name
    d.mkdir(parents=True)
    for k, v in (("idVendor", vid), ("idProduct", pid), ("product", product), ("serial", serial)):
        (d / k).write_text(v + "\n")


def _tty(root: Path, name: str, tty: str, vid: str, pid: str, product: str = "", serial: str = "") -> None:
    """The same device with a serial port on interface 0."""
    _device(root, name, vid, pid, product, serial)
    iface = root / "bus/usb/devices" / name / f"{name}:1.0"
    iface.mkdir()
    (iface / "bInterfaceNumber").write_text("00\n")
    (root / "class/tty" / tty).mkdir(parents=True)
    (root / "class/tty" / tty / "device").symlink_to(iface)


def _found(root: Path) -> list[B.Board]:
    return B.usb_candidates(B.usb_ttys(root), B.usb_devices(root))


def no_rom(_port):
    raise AssertionError("the ESP ROM must not be asked here")


def test_rom_bootloaders_are_flashed_from_nothing(tmp_path):
    _device(tmp_path, "1-1", "2e8a", "0003", "RP2 Boot", "E0C1")
    _device(tmp_path, "1-2", "2e8a", "000f", "RP2350 Boot", "ABCD")
    _device(tmp_path, "1-3", "0483", "df11", "DFU in FS Mode", "2063")
    plans = [F.plan(b, rom=no_rom) for b in _found(tmp_path)]
    assert [(p.chip, p.cmd) for p in plans] == [
        ("rp2040", ["just", "_install-rp2040", "E0C1"]),
        # Port "-": the factory image through BOOTSEL, never `mwctl fw update`.
        ("rp2350", ["just", "_install-rp2350", "-", "ABCD"]),
        ("stm32g0b1", ["just", "_install-stm32-dfu", "2063"]),
    ]
    assert [B.waiting_as(p.board) for p in plans] == ["BOOTSEL", "BOOTSEL", "DFU"]
    assert all(B.needs_firmware(p.board) for p in plans)
    assert F.todo(plans, None, every=False) == plans


def test_a_debug_probe_needs_its_target_named(tmp_path):
    _device(tmp_path, "1-1", "0483", "3748", "STM32 STLink", "55FF")
    _device(tmp_path, "1-2", "1366", "1020", "J-Link", "000123")
    _device(tmp_path, "1-3", "2e8a", "000c", "Debug Probe (CMSIS-DAP)", "E661")
    boards = _found(tmp_path)
    assert [b.kind.family for b in boards] == ["stlink", "jlink", "debug-probe"]
    assert all(b.kind.probe and b.address == "" and B.waiting_as(b) == "probe" for b in boards)
    for b in boards:
        p = F.plan(b, rom=no_rom)
        assert p.cmd is None and "--chip nrf52833|stm32g0b1" in p.skip
    # Unnamed, a probe is listed and left alone; it is not a failure either.
    assert F.todo([F.plan(b, rom=no_rom) for b in boards], None, every=True) == []
    stlink, jlink, _dap = boards
    assert F.plan(stlink, "stm32g0b1").cmd == ["just", "_install-stm32", "0483:3748:55FF"]
    assert F.plan(jlink, "nrf52833").cmd == ["just", "_install-nrf52", "000123", "1366:1020"]
    # A probe writes only what this repo flashes over SWD.
    assert "not written through a debug probe" in F.plan(stlink, "esp32").skip
    # Plain `just provision` skips it rather than failing on it.
    with pytest.raises(B.NotInstalled, match="just provision flash <index> --chip"):
        B.install(stlink, None, build=False)


def test_a_probe_with_a_serial_port_is_one_device(tmp_path):
    _tty(tmp_path, "1-1", "ttyACM0", "0483", "374b", "STM32 STLink", "066C")
    (b,) = _found(tmp_path)
    assert b.kind.family == "stlink" and b.address == "/dev/ttyACM0"
    assert F.plan(b, "stm32g0b1").cmd == ["just", "_install-stm32", "0483:374b:066C"]
    # Its target answers on the probe's serial port and is current: left alone.
    b.info = {"chip": "stm32g0b1", **CURRENT}
    (p,) = [F.plan(b)]
    assert p.cmd is not None and F.todo([p], None, every=False) == []
    assert F.todo([p], None, every=True) == [p] and F.todo([p], "1", every=False) == [p]
    assert "already on this ABI" in F.report([p])[2]


def test_the_boards_own_probes_name_their_chip(tmp_path):
    _tty(tmp_path, "1-1", "ttyACM0", "0d28", "0204", "BBC micro:bit CMSIS-DAP", "9906")
    _tty(tmp_path, "1-2", "ttyACM1", "1366", "0105", "J-Link", "000621000000")
    microbit, evkb = _found(tmp_path)
    assert F.plan(microbit).cmd == ["just", "_install-nrf52", "9906", "0d28:0204"]
    # The EVKB from nothing: bootloader and slot A over SWD, not `fw update`.
    p = F.plan(evkb)
    assert (p.chip, p.cmd) == ("rt1050", ["just", "_flash-rt1050", "000621000000"])


def test_the_evkb_usb_port_is_flashed_through_its_j_link():
    usb = B.Board("usb", "/dev/ttyACM2", B.USB_KINDS[(0x1FC9, 0x0094)], serial="X",
                  info={"chip": "imxrt1052", "ABI": "v4 (mwctl expects v9)"})
    jlink = {"vid": 0x1366, "pid": 0x0105, "serial": "000621000000"}
    assert F.plan(usb, devices=[jlink]).cmd == ["just", "_flash-rt1050", "000621000000"]
    assert "none is attached" in F.plan(usb, devices=[]).skip
    assert "2 are attached" in F.plan(usb, devices=[jlink, dict(jlink, serial="2")]).skip


def test_an_esp_is_identified_by_its_rom_only_when_silent(tmp_path):
    _tty(tmp_path, "1-1", "ttyUSB0", "10c4", "ea60", "CP2102", "0001")
    (b,) = _found(tmp_path)
    assert F.plan(b, rom=lambda port: "esp32").cmd == ["just", "_install-esp", "esp32", "/dev/ttyUSB0"]
    assert F.plan(b, rom=lambda port: "esp8266").cmd == ["just", "_install-esp8266", "/dev/ttyUSB0"]
    # A bridge with no ESP behind it is listed and left alone.
    assert "no ESP ROM answered" in F.plan(b, rom=lambda port: None).skip
    b.info = {"chip": "esp32c3", **CURRENT}
    assert F.plan(b, rom=no_rom).cmd == ["just", "_install-esp", "esp32c3", "/dev/ttyUSB0"]


def test_what_is_not_flashed_says_why(tmp_path):
    silent_rp = B.Board("usb", "/dev/ttyACM0", B.USB_KINDS[(0x2E8A, 0x0009)], serial="S")
    assert "hold BOOTSEL" in F.plan(silent_rp, rom=no_rom).skip
    assert F.plan(silent_rp, "rp2350").cmd == ["just", "_install-rp2350", "-", "S"]
    # --chip cannot make a device a chip its USB id rules out.
    assert "a rp-base device is rp2040 or rp2350" in F.plan(silent_rp, "esp32").skip
    kd = B.Board("usb", "/dev/ttyUSB1", B.usb_kind(0x0403, 0x6011, "KD Carrier Card", 1),
                 info={"chip": "linux-aarch64", **CURRENT})
    assert "just provision os" in F.plan(kd).skip
    ebb = B.Board("usb", "/dev/ttyACM3", B.usb_kind(0x1209, 0x0001, "stm32-base", 0),
                  info={"chip": "stm32g0b1", **CURRENT})
    assert "hold BOOT and press RESET" in F.plan(ebb).skip
    # The Colorlight's FT4232H and unknown devices are not candidates at all.
    _tty(tmp_path, "1-1", "ttyUSB0", "0403", "6011", "FT4232H MiniModule", "FT4YW8B7")
    _device(tmp_path, "1-2", "046d", "c07e", "Gaming Mouse", "")
    assert _found(tmp_path) == []


def test_an_index_takes_that_device_and_carries_the_chip():
    probe = B.Board("usb", "", B.JLINK, serial="1", usb_path="/nonexistent")
    pico = B.Board("usb", "", B.USB_KINDS[(0x2E8A, 0x0003)], serial="2")
    plans = [F.plan(probe), F.plan(pico)]
    assert F.todo(plans, None, every=False) == [plans[1]]
    assert F.todo(plans, "1", every=False) == [plans[0]]  # main() then refuses it: no path
    with pytest.raises(B.SelectError, match="no board with index 3"):
        F.todo(plans, "3", every=False)
    lines = F.report(plans)
    assert lines[0] == "USB: 2 device(s) with a known board or probe"
    assert lines[1].lstrip().startswith("1 ") and "not flashed: a debug probe" in lines[2]
    assert lines[3].lstrip().startswith("2 ") and "rp2040 through BOOTSEL (picotool)" in lines[4]


def test_arguments():
    a = F.parse_args([])
    assert (a.index, a.chip, a.build, a.all, a.dry_run) == (None, None, False, False, False)
    a = F.parse_args(["3", "--chip", "stm32g0b1", "-n"])
    assert (a.index, a.chip, a.dry_run) == ("3", "stm32g0b1", True)
    for bad in (["--chip", "stm32g0b1"], ["3", "--chip", "z80"], ["ttyACM0"], ["1", "2"], ["--list"]):
        with pytest.raises(SystemExit) as e:
            F.parse_args(bad)
        assert e.value.code == 2


def test_every_recipe_flash_runs_exists_and_is_private():
    text = (B.REPO / "justfile").read_text()
    for recipe in ("_install-esp", "_install-esp8266", "_install-rp2040", "_install-rp2350",
                   "_install-stm32-dfu", "_install-stm32", "_install-nrf52", "_flash-rt1050"):
        assert f"\n{recipe} " in text, recipe
    assert '      flash) shift; exec python3 tests/hil/flash.py "$@" ;;' in text
    # NF5: the ROM's DFU writes the internal flash (alternate setting 0) only.
    (dfu,) = [ln for ln in text.splitlines() if ln.strip().startswith("dfu-util ")]
    assert " -a 0 " in dfu and "0x08000000" in dfu
