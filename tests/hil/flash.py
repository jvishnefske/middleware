"""Give a board its first firmware through whatever USB shows of it: a ROM
bootloader (RP BOOTSEL, the ESP ROM, the STM32 ROM's DFU) or a debug probe
(SWD). Nothing of ours has to be on the board -- no bootloader, no running
firmware -- and `mwctl fw update` is never used.

    just provision flash                  # list, then flash what needs it
    just provision flash --dry-run        # list only: what would be done, and how
    just provision flash 2                # only device 2 (its index in `just discover usb`)
    just provision flash 3 --chip stm32g0b1   # a debug probe: name what it is wired to
    just provision flash --build          # build each chip's firmware first
    just provision flash --all            # also boards that already answer on this ABI

Only USB is read (sysfs, and one short sys/info request per serial port, as
`just discover usb` does), so the index is the one `just discover` prints.
A device is flashed when there is a ROM or probe path for it and it does not
already answer on this ABI; an index flashes that one whatever it runs.

  device                         path
  Pico / Pico 2 in BOOTSEL       picotool (Pico 2: the factory image, partitions + slot A)
  rp-base (2e8a:0009)            the same; picotool asks for BOOTSEL, else a person holds it
  ESP32 / -S3 / -C3 / ESP8266    the ROM, through the USB-JTAG or the UART bridge's DTR/RTS
  STM32 ROM DFU (0483:df11)      dfu-util, internal flash only (the BTT EBB42)
  micro:bit v2 DAPLink           probe-rs over SWD
  MIMXRT1050-EVKB's J-Link       SWD: the bootloader and slot A (firmware-imxrt/tools/flash.py)
  ST-Link, J-Link, Debug Probe   probe-rs over SWD to the chip --chip names (nrf52833, stm32g0b1)

Never fuses, OTP or option bytes (design.md NF1-NF5); the pinned key, when a
board has one, is not erased (`just provision erase`). A Linux board is not
flashed (`just provision os`).
"""

from __future__ import annotations

import argparse
import dataclasses
import subprocess
import sys

import boards as B

# What `just provision build` is given for a chip's bootstrap images, where
# that is more than the chip's name.
BUILD_ARGS = {"rt1050": ["rt1050", "image"], "imxrt1052": ["rt1050", "image"]}


@dataclasses.dataclass
class Plan:
    """What flashing one device would do: `cmd` (a private recipe) through
    `how`, or nothing because of `skip`."""

    board: B.Board
    chip: str | None = None
    how: str = ""
    cmd: list[str] | None = None
    skip: str = ""

    @property
    def line(self) -> str:
        if self.cmd is None:
            return f"not flashed: {self.skip}"
        return f"{self.chip} through {self.how}"


def plan(b: B.Board, asked: str | None = None, devices: list[dict] | None = None, rom=B.esp_chip_of) -> Plan:
    """The plan for one USB device. `asked` is --chip; `rom` asks an ESP's
    ROM which chip it is (a silent board on a UART bridge)."""
    kind = b.kind
    if asked and kind is not None and not kind.probe and asked not in kind.chips:
        return Plan(b, skip=f"--chip {asked}: a {kind.family} device is {' or '.join(sorted(kind.chips))}")
    try:
        chip = B.bootstrap_chip(b, asked, rom)
    except (OSError, subprocess.SubprocessError) as e:
        return Plan(b, skip=f"the ESP ROM was not asked: {e}")
    if chip is None:
        if kind is not None and kind.probe:
            why = f"a debug probe; name what it is wired to: --chip {'|'.join(sorted(B.PROBE_CHIPS))}"
        elif kind is not None and kind.family == "rp-base":
            why = "silent, so a Pico or a Pico 2: hold BOOTSEL and replug it, or name it with --chip"
        elif kind is not None and kind.family in ("uart-bridge", "esp-usb-jtag"):
            why = "silent, and no ESP ROM answered on it (not an ESP, or its reset lines are not wired)"
        else:
            why = "the chip is not known"
        return Plan(b, skip=why)
    try:
        how, cmd = B.bootstrap_command(b, chip, devices)
    except B.NotInstalled as e:
        return Plan(b, chip, skip=str(e))
    return Plan(b, chip, how, cmd)


def todo(plans: list[Plan], index: str | None, every: bool) -> list[Plan]:
    """The plans to run: the one `index` names (boards.select), else every
    device with a path that needs firmware, or with `every` all with a path."""
    if index is not None:
        chosen = B.select([p.board for p in plans], index)
        return [p for p in plans if p.board is chosen]
    return [p for p in plans if p.cmd is not None and (every or B.needs_firmware(p.board))]


def report(plans: list[Plan]) -> list[str]:
    """The listing: each device under its index, then what would be done."""
    lines = [f"USB: {len(plans)} device(s) with a known board or probe"]
    for numbered, p in zip(B.numbered([p.board for p in plans]), plans):
        lines.append(f"  {numbered}")
        current = p.cmd is not None and not B.needs_firmware(p.board)
        lines.append(f"         {p.line}{' (already on this ABI: only by index or --all)' if current else ''}")
    return lines


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(prog="just provision flash", description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("index", nargs="?", help="only this device: its index in `just discover usb`")
    ap.add_argument("--chip", help="the chip to flash, where USB does not say "
                                   f"(a debug probe's target: {', '.join(sorted(B.PROBE_CHIPS))})")
    ap.add_argument("--build", action="store_true", help="just provision build <chip> before flashing")
    ap.add_argument("--all", action="store_true", help="also boards already on this ABI")
    ap.add_argument("-n", "--dry-run", action="store_true", help="list what would be done; flash nothing")
    ap.add_argument("--mwctl", help="mwctl binary [default: build it]")
    a = ap.parse_args(argv)
    if a.index is not None and not a.index.isdigit():
        ap.error(f"{a.index!r} is not a device index (a number from `just discover usb`)")
    if a.chip and a.index is None:
        ap.error("--chip names one device's chip: give that device's index too")
    if a.chip and a.chip not in B.WASM_CHIPS | B.PROTOCOL_ONLY_CHIPS:
        ap.error(f"--chip {a.chip}: not a chip of this middleware")
    return a


def run(p: Plan, mw: B.Mwctl, build: bool) -> None:
    """Builds (optionally) and runs one plan, then finds the board again."""
    if build:
        args = BUILD_ARGS.get(p.chip, [p.chip])
        if subprocess.run(["just", "provision", "build", *args], cwd=B.REPO).returncode != 0:
            raise B.InstallError(f"{p.chip}: just provision build {' '.join(args)} failed")
    # No recipe on these paths calls mwctl, so none is built for them.
    r = subprocess.run(p.cmd, cwd=B.REPO, timeout=900)
    if r.returncode != 0:
        raise B.InstallError(f"{p.chip}: {' '.join(p.cmd)} failed (exit {r.returncode})")
    b = p.board
    if b.address or (b.kind is not None and b.kind.bootsel):
        # A ROM device comes back as a serial port with the same USB serial
        # (rp-base); an EBB42 need not, so it is not waited for as long.
        dfu = b.kind is not None and b.kind.family == "stm32-dfu"
        B.reattach(b, mw, seconds=10 if dfu else 45)


def main(argv: list[str] | None = None) -> int:
    a = parse_args(argv)
    sys.stdout.reconfigure(line_buffering=True)  # keep our lines in order with the recipes'
    mw = B.Mwctl(a.mwctl) if a.mwctl else B.build_mwctl()
    try:
        boards = B.discover(mw, kinds=("usb",))
    except ValueError as e:  # a timeout variable
        print(f"flash: {e}", file=sys.stderr)
        return 1
    devices = B.usb_devices()
    try:
        picked = B.select(boards, a.index) if a.index is not None else None
    except B.SelectError as e:
        print(f"flash: {e}", file=sys.stderr)
        return 1
    plans = [plan(b, a.chip if b is picked else None, devices) for b in boards]
    print("\n".join(report(plans)))
    chosen = todo(plans, a.index, a.all)
    if picked is not None and chosen[0].cmd is None:
        print(f"flash: device {a.index} is {chosen[0].line}", file=sys.stderr)
        return 1
    if not chosen:
        print("nothing to flash" + (" (see the lines above)" if plans else
                                    ": no ROM bootloader, board or debug probe of ours on USB"))
        return 0
    if a.dry_run:
        print(f"dry run: {len(chosen)} device(s) would be flashed")
        return 0
    failed, built = 0, set()
    for p in chosen:
        b = p.board
        print(f"\n== flashing {b.address or b.serial or b.usb_path}: {p.line}")
        try:
            run(p, mw, a.build and p.chip not in built)
            built.add(p.chip)
        except (B.InstallError, subprocess.TimeoutExpired) as e:
            print(f"FAILED: {e}\n  (the lines marked !!! or >>> above say what to do)")
            failed += 1
            continue
        if b.info is not None and not B.needs_firmware(b):
            print(f"ok: {B.row(b).strip()}")
        elif b.address:
            print(f"  flashed, but it does not answer on this ABI: {B.row(b).strip()}")
            failed += 1
        else:
            # A probe or a ROM device with no serial port of the board's own
            # to ask (an EBB42 comes back as stm32-base under a new index).
            print("flashed; the board has no serial port here to ask: see `just discover usb`")
    if failed:
        print(f"\n{failed} device(s) not flashed; after fixing, rerun: just provision flash")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
