"""List the middleware boards this machine can reach, numbered.

    just discover            # USB and the LAN
    just discover usb        # USB only: sysfs, then each board's sys/info
    just discover lan        # the LAN only: Zenoh scouting, DNS-SD, MW_HIL_LAN
    just discover lan 5      # listen for 5 s instead of 1

Under each board is its next step, a command to run as printed
(boards.next_step): a first firmware for a board in its ROM bootloader, an
install for one that is silent or on another ABI, a payload for one that is
current. A board that runs payloads is asked `trust info` for that line,
and a KD240 console that says nothing is checked for a U-Boot prompt
(`just provision boot <index>` resumes it).

The number in front of a board is its index: `just provision <index>`,
`just provision erase <index>` and `just push lan <file> <index>` take it.
It is the board's place in the whole list (USB first, then the LAN), so
`just discover lan` reads USB as well to number the LAN boards the same way,
and shows only the LAN ones.

A KD240 (its console on USB, or its posix-node on the LAN) is also asked for
its manifest's board and `os info`.

Not seen on the LAN: ESP32/ESP8266 nodes on ESP-NOW (ask a gateway's
`mwctl ... peers`), an RT1050 whose router this scan does not find, a zenohd
bound to loopback with scouting off, other subnets (multicast stays on the
link) and firewalled UDP 7446. MW_HIL_LAN names those that can be reached.
"""

from __future__ import annotations

import sys

import boards as B

USAGE = "usage: just discover [lan|usb] [seconds]"
TITLES = {"usb": "USB", "lan": "LAN"}


class UsageError(Exception):
    pass


def parse_args(argv: list[str]) -> tuple[tuple[str, ...], int]:
    """(kinds, seconds) for `[lan|usb] [seconds]`; seconds is a whole number."""
    args = list(argv)
    kinds = B.KINDS
    if args and args[0] in B.KINDS:
        kinds = (args.pop(0),)
    seconds = B.SCAN_SECONDS
    if args:
        text = args.pop(0)
        if not text.isdigit() or int(text) < 1:
            raise UsageError(f"{text!r} is not lan, usb or a whole number of seconds")
        seconds = int(text)
    if args:
        raise UsageError(f"unexpected argument {args[0]!r}")
    return kinds, seconds


def is_kd240(b: B.Board) -> bool:
    if b.kind is not None and b.kind.family == "kd240-console":
        return True
    return (b.chip or "").startswith("linux-aarch64")


def kd240_details(mw, b: B.Board) -> list[str]:
    """The KD240's board (from its manifest) and its Linux root's state."""
    lines = []
    # A posix-node has no chip profile, so `sys/board` is NotFound there by
    # design (posix-node/src/service.rs): its manifest names the board.
    r = mw.run(b, "manifest", timeout=30)
    named = [ln.split(":", 1)[1].strip() for ln in (r.stdout or "").splitlines() if ln.startswith("board:")]
    if r.returncode == 0 and named:
        lines.append(f"board: {named[0]}")
    else:
        text = (r.stdout or r.stderr).strip()
        lines.append(f"board: {text.splitlines()[-1] if text else 'no answer'}")
    # `os info` needs the Linux root's update service (an A/B card,
    # design.md): on a single-root card the key is not served.
    r = mw.run(b, "os", "info", timeout=30)
    text = (r.stdout or r.stderr).strip()
    if r.returncode != 0:
        last = text.splitlines()[-1] if text else "no answer"
        lines.append(f"os info: {'not an A/B root (sys/os is not served)' if 'NotFound' in last else last}")
    else:
        lines.append("os info: " + "; ".join(ln.strip() for ln in text.splitlines()))
    return lines


def trust_of(mw, b: B.Board) -> str | None:
    """"unclaimed" or "claimed", asked of a board that answers on this ABI
    and runs payloads; None for any other board and for no answer."""
    if b.info is None or B.needs_firmware(b) or (b.chip or "") in B.PROTOCOL_ONLY_CHIPS:
        return None
    r = mw.run(b, "trust", "info", timeout=30)
    return B.parse_trust(r.stdout or "") if r.returncode == 0 else None


def report(boards: list[B.Board], kinds, seconds: int, details: dict[int, list[str]] | None = None,
           trust: dict[int, str | None] | None = None, uboot: frozenset[int] = frozenset()) -> list[str]:
    """The listing: one section per kind, each board under its shared index
    and above the command that is its next step (boards.next_step)."""
    details = details or {}
    trust = trust or {}
    numbered = {i: line for i, line in zip(
        (i for i, b in enumerate(boards, 1)), B.numbered(boards))}
    lines = []
    for kind in kinds:
        mine = [(i, b) for i, b in enumerate(boards, 1) if B.kind_of(b) == kind]
        how = "" if kind == "usb" else f" in {seconds} s (Zenoh scouting, DNS-SD, MW_HIL_LAN)"
        lines.append(f"{TITLES[kind]}: {len(mine)} board(s){how}")
        for i, b in mine:
            lines.append(f"  {numbered[i]}")
            lines += [f"         {d}" for d in details.get(id(b), [])]
            lines += [f"         {d}" for d in B.next_step(b, i, trust.get(id(b)), uboot=id(b) in uboot)]
    if not any(B.kind_of(b) in kinds for b in boards):
        lines.append("next: plug a board in (a Linux board: its console's USB cable), then: just discover")
    return lines


def main(argv: list[str]) -> int:
    try:
        kinds, seconds = parse_args(argv)
    except UsageError as e:
        print(f"discover: {e}\n{USAGE}", file=sys.stderr)
        return 2
    sys.stdout.reconfigure(line_buffering=True)
    mw = B.build_mwctl()
    problems: list[str] = []
    try:
        # The LAN boards are numbered after the USB ones, so USB is read for
        # them too (sysfs and one short request a board; no scan).
        boards = B.discover(mw, kinds=B.KINDS if "lan" in kinds else kinds,
                            scout_seconds=seconds, problems=problems)
    except ValueError as e:  # MW_HIL_LAN or a timeout variable
        print(f"discover: {e}", file=sys.stderr)
        return 1
    details = {id(b): kd240_details(mw, b) for b in boards
               if B.kind_of(b) in kinds and b.info is not None and is_kd240(b)}
    trust = {id(b): trust_of(mw, b) for b in boards if B.kind_of(b) in kinds}
    # A KD240 console that said nothing may be stopped at U-Boot (boards.py).
    uboot = frozenset(id(b) for b in boards if B.kind_of(b) in kinds and b.info is None
                      and B.is_kd240_console(b) and b.address and B.at_uboot_prompt(b.address))
    print("\n".join(report(boards, kinds, seconds, details, trust, uboot)))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
