"""Finding middleware boards on USB and the LAN, and driving them with mwctl.

Everything here is plain functions over text and sysfs so the parsers can be
tested without hardware (test_parsers.py). The pytest wiring is in
conftest.py; the checks themselves are in test_boards.py.

Supported boards and how each is recognised:

  USB id        product / by-id           board                 install (bootloader)
  2e8a:0009     middleware rp-base        Pico / Pico 2         rp2350: mwctl fw update (A/B)
                                                                rp2040: picotool load -f
  2e8a:000f     RP2350 BOOTSEL            Pico 2 in BOOTSEL     picotool load (factory UF2)
  2e8a:0003     RP2 Boot                  Pico in BOOTSEL       picotool load
  303a:1001     Espressif USB-JTAG        ESP32-S3 / ESP32-C3   espflash (ROM download mode)
  10c4:ea60,    CP210x / CH340 /          ESP32 / ESP8266       espflash / esptool (ROM)
  1a86:7523,    FT232R bridge
  1a86:55d4,
  0403:6001
  1366:0105     J-Link OpenSDA VCOM       MIMXRT1050-EVKB       mwctl fw update (A/B)
  1fc9:0094     middleware imxrt-base     MIMXRT1050-EVKB USB   mwctl fw update (A/B)
  0403:6011     "KD Carrier Card", if 01  Kria KD240 console    (linux-aarch64: deployed by
                                          (ttyPS1, FT4232H ch B)  `just provision os`, not installed)
  0d28:0204     DAPLink (micro:bit v2)    micro:bit v2          probe-rs over SWD
  0483:df11     STM32 ROM DFU             BTT EBB42 (BOOT held) dfu-util, internal flash only
  0483:3748...  ST-Link                   whatever it is wired  probe-rs over SWD; the target is
  1366:xxxx     J-Link (not 0105)         to: the USB id does   named with `just provision flash
  2e8a:000c     Raspberry Pi Debug Probe  not say               <index> --chip <chip>`

  The last five rows are bootstrap paths: a ROM bootloader or a debug probe,
  which need nothing of ours on the board. `just provision flash` (flash.py)
  uses only such paths, for every row (`bootstrap_command`).

  0403:6011 is also the Colorlight 5A-75B's FT4232H MiniModule (product
  "FT4232H MiniModule"): only the KD240 carrier's interface 01 matches, by
  product string as well as id.

  LAN: `mwctl scout` (Zenoh scouting) finds Zenoh nodes and the RT1050 behind
  a scouted router; DNS-SD (`_mw-node._tcp`, scripts/mdns-browse.py) finds a
  node that announces itself on the link (posix-node with MW_ZENOH_LISTEN),
  with its address and port; MW_HIL_LAN adds what neither can see:
    udp:<host>[:port]                 Colorlight 5A-75B gateware
    zenoh:<endpoint>@<node16>         a node behind a known router
    zenoh-listen:<endpoint>@<node16>  an RT1050 that connects to us

Never probed: FT2232/FT4232 other than the KD240 console (JTAG adapters such
as the Colorlight's MiniModule), CMSIS-DAP probes other than the two in the
table (they share no USB id), and anything not in the table. Discovery never
drives a probe's debug port: a target is touched over SWD only by an install.

Every command that takes a board by number (`just discover`, `just provision
[index]`, `just provision erase <index>`, `just push lan <file> [index]`)
lists the boards with `discover` and `numbered` below and picks with
`select`, so a board has one index: USB boards first, in tty order, then the
LAN boards by node id.

Waits (each a default; the environment overrides it):
  SCAN_SECONDS             1 s     the LAN scan window (Zenoh scouting, DNS-SD)
  MW_USB_TIMEOUT_MS        300 ms  one request over a serial port (mwctl --timeout)
  MW_NET_TIMEOUT_MS        300 ms  one request over UDP or Zenoh (mwctl --timeout)
  MW_HIL_KD240_WAIT_S      0 s     how long discovery waits for a KD240 that is
                                   still booting (0: one 300 ms probe)
  MW_HIL_BOOTSEL_WAIT_S    30 s    a person holding BOOTSEL (justfile, _install-rp2350)
The waits for a board to come back after an install or an erase are not
discovery and stay long (reattach, unprovision.SETTLE_SECONDS, os_update).
"""

from __future__ import annotations

import dataclasses
import importlib.util
import math
import os
import re
import subprocess
import sys
import time
import tomllib
from pathlib import Path
from types import ModuleType

REPO = Path(__file__).resolve().parents[2]


def _load_mdns() -> ModuleType:
    """scripts/mdns-browse.py (a hyphenated name, so loaded by path)."""
    spec = importlib.util.spec_from_file_location("mdns_browse", REPO / "scripts" / "mdns-browse.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod

# Chips each firmware reports in sys/info.
WASM_CHIPS = {"esp32", "esp32s3", "rp2350", "rt1050", "imxrt1052"}
PROTOCOL_ONLY_CHIPS = {"esp32c3", "esp8266", "rp2040", "ecp5", "nrf52833", "stm32g0b1"}
A_B_CHIPS = {"rp2350", "rt1050", "imxrt1052"}


@dataclasses.dataclass(frozen=True)
class UsbKind:
    family: str  # what the USB id tells us
    chips: frozenset[str]  # chips sys/info may report for it
    bootsel: bool = False  # in the ROM bootloader, no tty to talk to
    # A debug probe (SWD/JTAG). Its target is whatever it is wired to, so
    # `chips` is what this repo can write through a probe, not what is there.
    probe: bool = False
    # Optional matchers, for a VID:PID shared with a device we must not
    # probe: the USB product string, and the interface number (the tty's).
    product: str | None = None
    interface: int | None = None


USB_KINDS: dict[tuple[int, int], UsbKind] = {
    (0x2E8A, 0x0009): UsbKind("rp-base", frozenset({"rp2040", "rp2350"})),
    (0x2E8A, 0x000F): UsbKind("rp2350-bootsel", frozenset({"rp2350"}), bootsel=True),
    (0x2E8A, 0x0003): UsbKind("rp2040-bootsel", frozenset({"rp2040"}), bootsel=True),
    (0x303A, 0x1001): UsbKind("esp-usb-jtag", frozenset({"esp32s3", "esp32c3"})),
    (0x10C4, 0xEA60): UsbKind("uart-bridge", frozenset({"esp32", "esp8266", "esp32s3", "esp32c3"})),
    (0x1A86, 0x7523): UsbKind("uart-bridge", frozenset({"esp32", "esp8266", "esp32s3", "esp32c3"})),
    (0x1A86, 0x55D4): UsbKind("uart-bridge", frozenset({"esp32", "esp8266", "esp32s3", "esp32c3"})),
    (0x0403, 0x6001): UsbKind("uart-bridge", frozenset({"esp32", "esp8266", "esp32s3", "esp32c3"})),
    (0x1366, 0x0105): UsbKind("rt1050-opensda", frozenset({"rt1050", "imxrt1052"})),
    (0x1FC9, 0x0094): UsbKind("rt1050-usb", frozenset({"rt1050", "imxrt1052"})),
    # micro:bit v2: the DAPLink's CMSIS-DAP probe and VCOM. The VCOM is the
    # nRF52833's UART (P0.06 TX, P1.08 RX); native USB is not wired on v2.
    (0x0D28, 0x0204): UsbKind("microbit-daplink", frozenset({"nrf52833"})),
    # Every STM32's ROM DFU has this id; the one STM32 board here is the BTT
    # EBB42 (hold BOOT, press RESET). No tty: listed like a BOOTSEL device.
    (0x0483, 0xDF11): UsbKind("stm32-dfu", frozenset({"stm32g0b1"}), bootsel=True),
    # The Raspberry Pi Debug Probe (CMSIS-DAP).
    (0x2E8A, 0x000C): UsbKind("debug-probe", frozenset({"nrf52833", "stm32g0b1"}), probe=True),
    # ST-Link V2, V2-1 and V3 (the ids probe-rs knows).
    **{
        (0x0483, pid): UsbKind("stlink", frozenset({"nrf52833", "stm32g0b1"}), probe=True)
        for pid in (0x3748, 0x374A, 0x374B, 0x374D, 0x374E, 0x374F, 0x3752, 0x3753, 0x3754)
    },
}

# SEGGER's vendor id is J-Links only. 1366:0105 stays the EVKB's on-board one
# (above); any other is a probe wired to a target the USB id does not name.
JLINK = UsbKind("jlink", frozenset({"nrf52833", "stm32g0b1"}), probe=True)

# Chips a debug probe can be told to write (`just provision flash --chip`).
PROBE_CHIPS = JLINK.chips

# The LAN scan window in seconds (Zenoh scouting and DNS-SD listen together).
SCAN_SECONDS = 1
# One request's timeout in milliseconds, unless the environment says otherwise.
TIMEOUT_MS = 300


def env_number(name: str, default: int, least: int = 1) -> int:
    """The whole number in environment variable `name`, else `default`.
    Raises ValueError, naming the variable, for anything else."""
    text = os.environ.get(name, "").strip()
    if not text:
        return default
    if not text.isdigit() or int(text) < least:
        raise ValueError(f"{name}={text!r}: expected a whole number, {least} or more")
    return int(text)


def usb_timeout_ms(default: int = TIMEOUT_MS) -> int:
    """MW_USB_TIMEOUT_MS: one request over a serial port."""
    return env_number("MW_USB_TIMEOUT_MS", default)


def net_timeout_ms(default: int = TIMEOUT_MS) -> int:
    """MW_NET_TIMEOUT_MS: one request over UDP or Zenoh."""
    return env_number("MW_NET_TIMEOUT_MS", default)


def kd240_wait_s() -> int:
    """MW_HIL_KD240_WAIT_S: how long the KD240 console probe waits for the
    board's Linux posix-node to answer (a cold boot takes about 45 s). The
    default is no wait: one probe, like every other board."""
    return env_number("MW_HIL_KD240_WAIT_S", 0, least=0)


# VID:PID entries that also need the product and interface (0403:6011 is
# the Colorlight's FT4232H too). Checked before USB_KINDS.
USB_KINDS_MATCHED: list[tuple[int, int, UsbKind]] = [
    (0x0403, 0x6011, UsbKind("kd240-console", frozenset({"linux-aarch64"}),
                             product="KD Carrier Card", interface=1)),
    # stm32-base (BTT EBB42, STM32G0B1) on pid.codes' shared test PID: only
    # its own product string, on the CDC-ACM control interface.
    (0x1209, 0x0001, UsbKind("stm32-base", frozenset({"stm32g0b1"}),
                             product="stm32-base", interface=0)),
]


def usb_kind(vid: int, pid: int, product: str = "", interface: int | None = None) -> UsbKind | None:
    """The kind of a USB device, or None (never probed)."""
    for v, p, kind in USB_KINDS_MATCHED:
        if (v, p) == (vid, pid) and product == kind.product and interface == kind.interface:
            return kind
    if any((v, p) == (vid, pid) for v, p, _ in USB_KINDS_MATCHED):
        return None  # a shared id whose matcher did not match: not ours
    kind = USB_KINDS.get((vid, pid))
    if kind is None and vid == 0x1366:
        return JLINK
    return kind


@dataclasses.dataclass
class Board:
    """One reachable board: how to address it and what it said."""

    transport: str  # "usb", "udp", "zenoh", "zenoh-listen"
    address: str  # tty path, host, or endpoint
    kind: UsbKind | None = None
    node: str | None = None  # 16 hex digits, LAN boards
    serial: str | None = None  # USB serial number
    usb_path: str | None = None  # sysfs device, for BOOTSEL boards without a tty
    info: dict[str, str] | None = None
    error: str | None = None
    installed: bool = False

    @property
    def link(self) -> list[str]:
        """mwctl's arguments that select this board."""
        if self.transport == "usb":
            return ["--port", self.address]
        if self.transport == "udp":
            return ["--udp", self.address]
        flag = "--zenoh" if self.transport == "zenoh" else "--zenoh-listen"
        return [flag, self.address, "--node", self.node or ""]

    @property
    def chip(self) -> str | None:
        return (self.info or {}).get("chip")

    @property
    def id(self) -> str:
        name = self.chip or (self.kind.family if self.kind else "unknown")
        tag = (self.info or {}).get("node") or self.node or self.serial or self.address
        return f"{self.transport}-{name}-{re.sub(r'[^0-9A-Za-z]', '', tag)[-8:]}"


# ---------------------------------------------------------------- USB


def _read(p: Path) -> str | None:
    try:
        return p.read_text().strip()
    except OSError:
        return None


def usb_ttys(sys_root: Path = Path("/sys")) -> list[dict]:
    """Every tty with a USB parent: path, vid, pid, product, serial, interface."""
    out = []
    for tty in sorted((sys_root / "class/tty").glob("tty*")):
        dev = tty / "device"
        if not dev.exists():
            continue
        # .../usbX/X-Y/X-Y:1.0/ttyACM0 or .../X-Y:1.0/ttyUSB0/tty/ttyUSB0
        p = dev.resolve()
        while p != p.parent and not (p / "idVendor").exists():
            p = p.parent
        vid = _read(p / "idVendor")
        if vid is None:
            continue
        # The interface (X-Y:1.N) holds bInterfaceNumber. The tty's device link
        # points at the usb-serial port node, a child of the interface on
        # current kernels, or at the interface itself on older ones: search up.
        iface = None
        q = dev.resolve()
        for _ in range(3):
            iface = _read(q / "bInterfaceNumber")
            if iface is not None or q == q.parent:
                break
            q = q.parent
        out.append(
            {
                "path": f"/dev/{tty.name}",
                "vid": int(vid, 16),
                "pid": int(_read(p / "idProduct") or "0", 16),
                "product": _read(p / "product") or "",
                "serial": _read(p / "serial") or "",
                "usb": str(p),
                "interface": int(iface, 16) if iface else None,
            }
        )
    return out


def usb_devices(sys_root: Path = Path("/sys")) -> list[dict]:
    """Every USB device (for BOOTSEL boards, which have no tty)."""
    out = []
    for d in sorted((sys_root / "bus/usb/devices").glob("*")):
        vid = _read(d / "idVendor")
        if vid is None:
            continue
        out.append(
            {
                "vid": int(vid, 16),
                "pid": int(_read(d / "idProduct") or "0", 16),
                "product": _read(d / "product") or "",
                "serial": _read(d / "serial") or "",
                "usb": str(d.resolve()),
            }
        )
    return out


def usb_candidates(ttys: list[dict], devices: list[dict]) -> list[Board]:
    """The USB ports and BOOTSEL devices worth asking (see the table above)."""
    boards = []
    with_tty: set[str] = set()
    for t in ttys:
        kind = usb_kind(t["vid"], t["pid"], t.get("product", ""), t.get("interface"))
        if kind is None or kind.bootsel:
            continue
        if kind.probe and t["usb"] in with_tty:
            continue  # a probe with two serial ports is still one probe
        with_tty.add(t["usb"])
        boards.append(Board("usb", t["path"], kind, serial=t["serial"], usb_path=t["usb"]))
    for d in devices:
        kind = usb_kind(d["vid"], d["pid"], d.get("product", ""))
        if kind is None:
            continue
        # A ROM bootloader has no tty; a probe is listed here when it has no
        # serial port of its own (with one, it is in the ttys above).
        if kind.bootsel or (kind.probe and d["usb"] not in with_tty):
            boards.append(Board("usb", "", kind, serial=d["serial"], usb_path=d["usb"]))
    return boards


# ---------------------------------------------------------------- LAN


def parse_scout(text: str) -> list[Board]:
    """Boards in `mwctl scout`'s table, each with a router endpoint to reach it.

    Routers and peers are reached at their own address; a client (the
    RT1050) through the router named in VIA (a zid prefix).
    """
    lines = [ln for ln in text.splitlines() if ln.strip()]
    try:
        head = next(i for i, ln in enumerate(lines) if ln.startswith("KIND"))
    except StopIteration:
        return []
    rows = []
    for ln in lines[head + 1 :]:
        cells = re.split(r"\s{2,}", ln.strip())
        if len(cells) < 7:
            continue
        kind, zid, addr, via, node, chip, fw = cells[:7]
        rows.append(dict(kind=kind, zid=zid, addr=addr, via=via, node=node, chip=chip, fw=fw))

    def tcp(addrs: str) -> str | None:
        for a in addrs.split(","):
            if a.startswith("tcp/"):
                return a
        return None

    boards = []
    for r in rows:
        if r["node"] == "-":
            continue
        ep = None
        if r["kind"] in ("router", "peer"):
            ep = tcp(r["addr"])
        if ep is None:
            for v in r["via"].split(","):
                for other in rows:
                    if other["kind"] == "router" and other["zid"].startswith(v.rstrip("…")):
                        ep = ep or tcp(other["addr"])
        if ep is None:
            continue
        boards.append(Board("zenoh", ep, node=r["node"]))
    return boards


def boards_from_dnssd(services) -> list[Board]:
    """DNS-SD `_mw-node._tcp` instances (scripts/mdns-browse.py) as Zenoh
    boards: the instance label is the node id; the endpoint is the first
    address (IPv4 first) and the announced port."""
    boards = []
    for s in services:
        if not re.fullmatch(r"[0-9a-fA-F]{16}", s.label) or s.port is None:
            continue
        addrs = sorted(s.addresses, key=lambda a: ":" in a)  # IPv4 before IPv6
        host = addrs[0] if addrs else s.host
        if ":" in host:
            host = f"[{host}]"
        boards.append(Board("zenoh", f"tcp/{host}:{s.port}", node=s.label.lower()))
    return boards


def parse_lan_env(value: str) -> list[Board]:
    """MW_HIL_LAN: space- or comma-separated udp:/zenoh:/zenoh-listen: entries."""
    boards = []
    for item in re.split(r"[\s,]+", value.strip()):
        if not item:
            continue
        scheme, _, rest = item.partition(":")
        if scheme == "udp" and rest:
            boards.append(Board("udp", rest))
        elif scheme in ("zenoh", "zenoh-listen") and "@" in rest:
            ep, _, node = rest.rpartition("@")
            if not re.fullmatch(r"[0-9a-fA-F]{16}", node):
                raise ValueError(f"MW_HIL_LAN {item!r}: node must be 16 hex digits")
            boards.append(Board(scheme, ep, node=node.lower()))
        else:
            raise ValueError(
                f"MW_HIL_LAN {item!r}: expected udp:<host>, zenoh:<ep>@<node> or zenoh-listen:<ep>@<node>"
            )
    return boards


# ---------------------------------------------------------------- mwctl


def parse_fields(text: str) -> dict[str, str]:
    """`key:   value` lines (mwctl info, trust info, fw info) as a dict."""
    out = {}
    for ln in text.splitlines():
        m = re.match(r"^([A-Za-z][A-Za-z0-9 /_-]*?):\s+(.*)$", ln)
        if m and not ln.startswith("["):
            out.setdefault(m.group(1).strip(), m.group(2).strip())
    return out


class ScoutError(Exception):
    """`mwctl scout` failed: its exit status and what it wrote to stderr."""


# One mwctl for every recipe and HIL script, so nothing relinks between
# them: zenoh (scout, --zenoh, a TLS router with --zenoh-tls-dir) and auth
# (`mwctl auth`, the bearer token for the admin server). DNS-SD is not mwctl's:
# scripts/mdns-browse.py does it.
MWCTL_FEATURES = "zenoh,auth"


class Mwctl:
    """The mwctl binary. Without `exe` it is built (build_mwctl) when first
    used, so a command that finds nothing to ask builds nothing."""

    def __init__(self, exe: str | None = None, timeout_ms: int = TIMEOUT_MS):
        self._exe = exe
        self.timeout_ms = timeout_ms

    @property
    def exe(self) -> str:
        if self._exe is None:
            subprocess.run(
                ["cargo", "build", "--quiet", "--release", "-p", "mwctl", "--features", MWCTL_FEATURES],
                cwd=REPO, check=True,
            )
            self._exe = str(REPO / "target/release/mwctl")
        return self._exe

    def timeout_for(self, board: Board) -> int | None:
        """--timeout for this board's route in milliseconds: MW_USB_TIMEOUT_MS
        on a serial port, MW_NET_TIMEOUT_MS over UDP or Zenoh, else
        `timeout_ms`. None over zenoh-listen, where the board connects to us."""
        if board.transport == "zenoh-listen":
            return None
        if board.transport == "usb":
            return usb_timeout_ms(self.timeout_ms)
        return net_timeout_ms(self.timeout_ms)

    def run(self, board: Board, *args: str, timeout: float = 60, timeout_ms: int | None = None) -> subprocess.CompletedProcess:
        cmd = [self.exe, *board.link]
        ms = self.timeout_for(board)
        if ms is not None:
            cmd += ["--timeout", str(timeout_ms or ms)]
        cmd += list(args)
        return subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)

    def info(self, board: Board) -> dict[str, str]:
        # A KD240's console is also its bootloader's, and a byte that lands
        # in U-Boot's countdown stops the boot (the U-Boot section below).
        # So nothing is written while the console is printing a boot.
        kd240 = is_kd240_console(board) and bool(board.address)
        if kd240:
            console_settled(board.address, console_exchange)
        r = self.run(board, "info", timeout=30)
        # A Linux console answers only if a posix-node serves it, and a board
        # that is still booting (or stuck in U-Boot) does not. A board at the
        # U-Boot prompt is booted (a probe stopped it, ours or another's) and
        # waited for; with MW_HIL_KD240_WAIT_S any silent one is waited for
        # until that deadline, without lengthening any other probe.
        if r.returncode != 0 and kd240:
            deadline = time.monotonic() + kd240_wait_s()
            if at_uboot_prompt(board.address, console_exchange):
                uboot_boot(board.address, console_exchange)
                print(f"{board.address}: the KD240 was stopped at its U-Boot prompt; typed boot, "
                      f"waiting up to {KD240_BOOT_S} s for Linux", file=sys.stderr)
                deadline = max(deadline, time.monotonic() + KD240_BOOT_S)
            while r.returncode != 0 and time.monotonic() < deadline:
                time.sleep(1)
                r = self.run(board, "info", timeout=30)
        if r.returncode != 0:
            raise RuntimeError((r.stderr or r.stdout).strip())
        return parse_fields(r.stdout)

    def scout(self, seconds: float = SCAN_SECONDS) -> list[Board]:
        """The boards `mwctl scout` lists. `mwctl scout --seconds` takes a whole
        number: a fraction is rounded up. Raises ScoutError when mwctl fails."""
        whole = math.ceil(float(seconds))
        if whole < 1:
            raise ValueError(f"scout seconds must be positive, not {seconds}")
        r = subprocess.run(
            [self.exe, "scout", "--seconds", str(whole)],
            capture_output=True,
            text=True,
            timeout=whole + 60,
        )
        if r.returncode != 0:
            why = (r.stderr or r.stdout).strip() or "no output"
            raise ScoutError(f"mwctl scout failed (exit {r.returncode}): {why}")
        return parse_scout(r.stdout)


# What to tell someone with no signer, wherever one is needed.
NO_SIGNER = "set MW_SIGNER (pkcs11:<LABEL> or a key file)"


def signer(env=None) -> tuple[str, str] | None:
    """The payload signer and where it was named, as mwctl resolves it
    (tools/mwctl/src/signer.rs): MW_SIGNER, else the deprecated MW_HIL_PKCS11
    (as pkcs11:<LABEL>) or MW_HIL_KEY (as file:<PATH>), else `signer` in
    $XDG_CONFIG_HOME/mwctl/config.toml (~/.config when unset). An empty
    variable is unset. None when nothing names one."""
    env = os.environ if env is None else env
    if env.get("MW_SIGNER"):
        return env["MW_SIGNER"], "MW_SIGNER"
    if env.get("MW_HIL_PKCS11"):
        return "pkcs11:" + env["MW_HIL_PKCS11"], "MW_HIL_PKCS11"
    if env.get("MW_HIL_KEY"):
        return "file:" + env["MW_HIL_KEY"], "MW_HIL_KEY"
    if env.get("XDG_CONFIG_HOME"):
        path = Path(env["XDG_CONFIG_HOME"]) / "mwctl" / "config.toml"
    elif env.get("HOME"):
        path = Path(env["HOME"]) / ".config" / "mwctl" / "config.toml"
    else:
        return None
    try:
        value = tomllib.loads(path.read_text()).get("signer")
    except (OSError, ValueError):
        # Missing or unreadable: mwctl reads it again and names any error.
        return None
    return (value, str(path)) if isinstance(value, str) and value else None


def signing_args(env=None) -> list[str]:
    """--key/--pkcs11 for the signer (signer()), so the command line shows the
    key; [] when there is none, or for a value mwctl refuses, which mwctl then
    reports itself (it reads MW_SIGNER and config.toml as well)."""
    found = signer(env)
    if found is None:
        return []
    value = found[0]
    kind, sep, rest = value.partition(":")
    if sep and kind == "pkcs11" and rest:
        return ["--pkcs11", rest]
    if sep and kind == "file" and rest:
        return ["--key", rest]
    if sep and len(kind) > 1 and re.fullmatch(r"[A-Za-z0-9_-]+", kind):
        return []
    return ["--key", value]


# ---------------------------------------------------------------- payload


def _leb(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        out.append(b | (0x80 if n else 0))
        if not n:
            return bytes(out)


def _vec(items: list[bytes]) -> bytes:
    return _leb(len(items)) + b"".join(items)


def _name(s: str) -> bytes:
    return _leb(len(s)) + s.encode()


def _section(sid: int, body: bytes) -> bytes:
    return bytes([sid]) + _leb(len(body)) + body


def hil_payload(message: str = "hil: started") -> bytes:
    """A WASM payload whose `init` logs `message` through mw.log, and nothing else.

    Equivalent to:
      (module (import "mw" "log" (func $log (param i32 i32)))
        (memory (export "memory") 1 1)
        (data (i32.const 16) "<message>")
        (func (export "init") (call $log (i32.const 16) (i32.const <len>))))
    """
    msg = message.encode()
    i32 = 0x7F
    types = _section(1, _vec([bytes([0x60]) + _vec([bytes([i32]), bytes([i32])]) + _vec([]),
                              bytes([0x60]) + _vec([]) + _vec([])]))
    imports = _section(2, _vec([_name("mw") + _name("log") + b"\x00" + _leb(0)]))
    funcs = _section(3, _vec([_leb(1)]))
    memory = _section(5, _vec([b"\x01" + _leb(1) + _leb(1)]))
    exports = _section(7, _vec([_name("memory") + b"\x02" + _leb(0),
                                _name("init") + b"\x00" + _leb(1)]))
    code_body = b"\x00" + b"\x41" + _leb(16) + b"\x41" + _leb(len(msg)) + b"\x10" + _leb(0) + b"\x0b"
    code = _section(10, _vec([_leb(len(code_body)) + code_body]))
    data = _section(11, _vec([b"\x00" + b"\x41" + _leb(16) + b"\x0b" + _leb(len(msg)) + msg]))
    return b"\x00asm\x01\x00\x00\x00" + types + imports + funcs + memory + exports + code + data


# ---------------------------------------------------------------- install
#
# The install steps themselves are private justfile recipes (`_install-<chip>`),
# reached through `just provision` and the tests alike.


class InstallError(Exception):
    pass


class NotInstalled(Exception):
    """A board this tool finds but does not install: a Linux host, deployed
    with `just provision os` (design.md, Linux A/B root), or a debug probe
    whose target has to be named (`just provision flash <index> --chip`)."""


def esp_chip_of(port: str) -> str | None:
    """The chip in ROM download mode (espflash board-info), for a silent board."""
    r = subprocess.run(
        ["espflash", "board-info", "--port", port, "--non-interactive", "--skip-update-check"],
        capture_output=True, text=True, timeout=60,
    )
    m = re.search(r"Chip type:\s+(esp\w+)", r.stdout + r.stderr, re.I)
    return m.group(1).lower() if m else None


def chip_to_install(board: Board) -> str | None:
    """Which firmware the board needs: from sys/info, its USB id, or the ESP ROM."""
    if board.chip:
        return board.chip
    if board.kind and board.kind.probe:
        return None  # wired to something the USB id does not name
    if board.kind and (board.kind.bootsel or len(board.kind.chips) == 1):
        return next(iter(board.kind.chips))
    if board.transport == "usb" and board.kind and board.kind.family in ("uart-bridge", "esp-usb-jtag"):
        return esp_chip_of(board.address)
    return None


def install_command(board: Board, chip: str) -> list[str] | None:
    """`just _install-<chip> ...` for this board, or None (not installable here)."""
    port, ser = board.address, board.serial or ""
    if chip.startswith("linux-"):
        return None  # the Linux root is updated by `just provision os`
    if chip in ("esp32", "esp32s3", "esp32c3"):
        return ["just", "_install-esp", chip, port]
    if chip == "esp8266":
        return ["just", "_install-esp8266", port]
    if chip == "rp2040":
        return ["just", "_install-rp2040", ser]
    if chip == "rp2350":
        return ["just", "_install-rp2350", port or "-", ser]
    if chip in ("rt1050", "imxrt1052"):
        return ["just", "_install-rt1050", port]
    if chip == "nrf52833":
        # The probe's serial (the board's identity) selects the micro:bit.
        return ["just", "_install-nrf52", ser]
    if chip == "stm32g0b1":
        # The EBB42 is installed through its ROM's USB DFU (BOOT held at
        # reset) or an SWD probe; its own USB id (stm32-base) names neither.
        if board.kind and board.kind.family == "stm32-dfu":
            return ["just", "_install-stm32-dfu", ser]
        return None
    return None


def probe_selector(board: Board) -> str | None:
    """probe-rs's `VID:PID[:SERIAL]` for the USB device the board is (sysfs)."""
    if not board.usb_path:
        return None
    d = Path(board.usb_path)
    vid, pid = _read(d / "idVendor"), _read(d / "idProduct")
    if not vid or not pid:
        return None
    return f"{vid}:{pid}" + (f":{board.serial}" if board.serial else "")


def opensda_serials(devices: list[dict]) -> list[str]:
    """The serials of the attached EVKB on-board J-Links (1366:0105)."""
    return [d["serial"] for d in devices if (d["vid"], d["pid"]) == (0x1366, 0x0105)]


def bootstrap_chip(board: Board, asked: str | None = None, rom=esp_chip_of) -> str | None:
    """The chip `just provision flash` writes: the one asked for, else what
    the board said, else what its USB id or (an ESP) its ROM says. None for
    a probe whose target was not named, and for a silent rp-base (a Pico or
    a Pico 2: BOOTSEL tells them apart)."""
    kind = board.kind
    if asked:
        return asked
    if board.chip:
        return board.chip
    if kind is None or kind.probe:
        return None
    if kind.family == "rt1050-opensda":
        return "rt1050"
    if kind.bootsel or len(kind.chips) == 1:
        return next(iter(kind.chips))
    if kind.family in ("uart-bridge", "esp-usb-jtag") and board.address:
        return rom(board.address)
    return None


def bootstrap_command(board: Board, chip: str, devices: list[dict] | None = None) -> tuple[str, list[str]]:
    """How `chip` gets its first firmware through this USB device with
    nothing of ours on it -- a ROM bootloader or a debug probe, never
    `mwctl fw update` -- as (what the path is, the private recipe to run).
    Raises NotInstalled, saying why, when there is no such path here."""
    kind, port, ser = board.kind, board.address, board.serial or ""
    family = kind.family if kind else ""
    if chip.startswith("linux-"):
        raise NotInstalled(f"{chip}: a Linux board has no ROM path here; deploy with `just provision os`")
    if kind is not None and not kind.probe and chip not in kind.chips:
        raise NotInstalled(f"{chip}: not a chip a {family} device can be ({', '.join(sorted(kind.chips))})")
    if kind is not None and kind.probe or family == "microbit-daplink":
        probe = probe_selector(board)
        if chip not in PROBE_CHIPS:
            raise NotInstalled(f"{chip}: not written through a debug probe here ({', '.join(sorted(PROBE_CHIPS))})")
        if probe is None:
            raise NotInstalled("the probe's USB id could not be read from sysfs")
        if chip == "nrf52833":
            return "SWD (probe-rs)", ["just", "_install-nrf52", ser, ":".join(probe.split(":")[:2])]
        return "SWD (probe-rs)", ["just", "_install-stm32", probe]
    if chip in ("esp32", "esp32s3", "esp32c3") and port:
        return "ESP ROM (espflash)", ["just", "_install-esp", chip, port]
    if chip == "esp8266" and port:
        return "ESP ROM (esptool)", ["just", "_install-esp8266", port]
    if chip == "rp2040":
        return "BOOTSEL (picotool)", ["just", "_install-rp2040", ser]
    if chip == "rp2350":
        # Port "-": never the A/B update, always the factory image.
        return "BOOTSEL (picotool, factory image)", ["just", "_install-rp2350", "-", ser]
    if chip == "stm32g0b1" and family == "stm32-dfu":
        return "ROM DFU (dfu-util)", ["just", "_install-stm32-dfu", ser]
    if chip in ("rt1050", "imxrt1052"):
        # The EVKB's flash is written over SWD by its on-board J-Link; its
        # own USB port (imxrt-base) is the same board's other cable.
        probes = [ser] if family == "rt1050-opensda" else opensda_serials(devices or [])
        if len(probes) == 1:
            return "SWD (on-board J-Link, bootloader + slot A)", ["just", "_flash-rt1050", probes[0]]
        raise NotInstalled(
            f"{chip}: written through the EVKB's on-board J-Link (1366:0105), and "
            + ("none is attached" if not probes else f"{len(probes)} are attached: flash that one by its index"))
    if chip == "stm32g0b1":
        raise NotInstalled("stm32g0b1: hold BOOT and press RESET for the ROM's DFU (0483:df11), or flash its SWD probe with --chip stm32g0b1")
    raise NotInstalled(f"{chip}: no ROM or probe path from this USB device")


def reattach(b: Board, mw: Mwctl, seconds: float = 45) -> None:
    """After an install the board may come back on another tty (BOOTSEL ->
    rp-base, a re-enumerated USB CDC): find it by USB serial, then ask it."""
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if b.transport == "usb" and b.serial:
            for t in usb_ttys():
                kind = usb_kind(t["vid"], t["pid"], t["product"], t["interface"])
                if t["serial"].lower() == b.serial.lower() and kind and not kind.bootsel:
                    b.address, b.kind = t["path"], kind
        if b.address:
            try:
                b.info, b.error = mw.info(b), None
                return
            except Exception as e:  # noqa: BLE001
                b.error = str(e)
        time.sleep(1)


def install(b: Board, mw: Mwctl, build: bool) -> str:
    """Builds (optionally) and installs the current firmware; returns the chip."""
    chip = chip_to_install(b)
    if chip is None and b.kind and b.kind.probe:
        raise NotInstalled(
            "a debug probe: name its target with `just provision flash <index> --chip <chip>` "
            f"({', '.join(sorted(PROBE_CHIPS))})")
    if chip is None:
        raise InstallError(f"cannot tell which firmware {b.address or b.usb_path} needs: {b.error}")
    if chip.startswith("linux-"):
        raise NotInstalled(f"{chip}: deploy with `just provision os` (the Linux root is an A/B update)")
    cmd = install_command(b, chip)
    if cmd is None:
        raise InstallError(f"{chip}: no bootloader install path")
    if build:
        r = subprocess.run(["just", "provision", "build", chip], cwd=REPO)
        if r.returncode != 0:
            raise InstallError(f"{chip}: just provision build {chip} failed")
    env = dict(os.environ, MWCTL=mw.exe)
    r = subprocess.run(cmd, cwd=REPO, env=env, timeout=900)
    if r.returncode != 0:
        raise InstallError(f"{chip}: {' '.join(cmd)} failed (exit {r.returncode})")
    reattach(b, mw)
    return chip


# ---------------------------------------------------------------- discover


def build_mwctl() -> Mwctl:
    """The one mwctl everything here uses (MWCTL_FEATURES), built when first
    used; or the binary MWCTL names, as it is."""
    return Mwctl(os.environ.get("MWCTL") or None)


def dnssd_browse(seconds: float = SCAN_SECONDS) -> list[Board]:
    """`_mw-node._tcp` announcements on the link as boards; none when the
    multicast socket cannot be opened."""
    try:
        return boards_from_dnssd(_load_mdns().browse(seconds, "_mw-node._tcp"))
    except OSError:
        return []


KINDS = ("usb", "lan")


def kind_of(b: Board) -> str:
    """"usb" or "lan": where the board was found."""
    return "usb" if b.transport == "usb" else "lan"


def discover(
    mw: Mwctl,
    kinds: tuple[str, ...] = KINDS,
    scout_seconds: int = SCAN_SECONDS,
    mdns: bool = True,
    scout: bool = True,
    problems: list[str] | None = None,
) -> list[Board]:
    """Every supported board of `kinds` ("usb", "lan"), each asked for
    sys/info. A silent board stays in the list with `error` set.

    The order is the numbering every command shares: USB boards first (ttys
    in name order, then BOOTSEL devices), then the LAN boards by node id. A
    board found on both is listed once, under USB, so the USB boards keep
    their numbers whether or not the LAN is scanned.

    A scan that fails (`mwctl scout`) is written to stderr and appended to
    `problems`; the boards the other sources found are still returned.
    """
    for k in kinds:
        if k not in KINDS:
            raise ValueError(f"unknown kind {k!r}: usb or lan")
    usb: list[Board] = []
    lan: list[Board] = []
    if "usb" in kinds:
        only = {p for p in os.environ.get("MW_HIL_PORTS", "").split(",") if p}
        usb = [b for b in usb_candidates(usb_ttys(), usb_devices()) if not only or b.address in only]
    if "lan" in kinds:
        # Zenoh scouting and DNS-SD listen at the same time: one window, not two.
        from concurrent.futures import ThreadPoolExecutor

        if scout:
            with ThreadPoolExecutor(max_workers=2) as pool:
                scouted = pool.submit(mw.scout, scout_seconds)
                announced = pool.submit(dnssd_browse, scout_seconds) if mdns else None
                try:
                    lan += scouted.result()
                except (ScoutError, OSError, subprocess.SubprocessError) as e:
                    print(f"discover: {e}", file=sys.stderr)
                    if problems is not None:
                        problems.append(str(e))
                if announced is not None:
                    lan += announced.result()
        lan += parse_lan_env(os.environ.get("MW_HIL_LAN", ""))

    def ask(found: list[Board]) -> None:
        for b in found:
            if b.address or b.transport != "usb":  # a tty, or a LAN board
                try:
                    b.info = mw.info(b)
                except Exception as e:  # noqa: BLE001 - reported per board
                    b.error = str(e)

    ask(usb)
    ask(lan)
    lan.sort(key=lambda b: ((b.info or {}).get("node") or b.node or "", b.transport, b.address))
    seen, out = set(), []
    for b in usb + lan:
        key = (b.info or {}).get("node") or (b.transport, b.address, b.serial)
        if key in seen:  # one board over two links (VCOM and USB CDC, or USB and LAN)
            continue
        seen.add(key)
        out.append(b)
    return out


class SelectError(Exception):
    """No board, or more than one, for an index or a name."""


def waiting_as(b: Board) -> str:
    """What a device that is not asked for sys/info is: in a ROM bootloader
    ("BOOTSEL", "DFU"), or a debug probe with no serial port ("probe")."""
    if b.kind is None or b.info is not None:
        return ""
    if b.kind.bootsel:
        return "DFU" if b.kind.family == "stm32-dfu" else "BOOTSEL"
    return "probe" if b.kind.probe and not b.address else ""


def row(b: Board) -> str:
    """One board on one line: transport, where, chip, and what it said."""
    i = b.info or {}
    waiting = waiting_as(b)
    where = b.address or f"{waiting} {b.serial or b.usb_path}"
    if b.info is None:
        state = waiting or f"silent ({(b.error or '')[:60]})"
    else:
        state = f"{i.get('firmware')} ABI {i.get('ABI')} payload {i.get('payload status')}"
    return f"  {b.transport:<5} {where:<22} {b.chip or (b.kind.family if b.kind else '?'):<14} {state}"


def numbered(boards: list[Board], kinds: tuple[str, ...] = KINDS) -> list[str]:
    """One line per board of `kinds`, its index (1-based) first. The index is
    the board's place in `boards`, whatever `kinds` leaves out."""
    return [f"{i:>3}  {row(b).strip()}" for i, b in enumerate(boards, 1) if kind_of(b) in kinds]


def select(boards: list[Board], target: str) -> Board:
    """The board `target` names: a 1-based index (the one `numbered` prints),
    or a name matching the board's tty or host, USB serial, LAN node, chip or
    id (case-insensitive). Raises SelectError for no match or an ambiguous
    name."""
    if target.isdigit():
        i = int(target)
        if not 1 <= i <= len(boards):
            raise SelectError(f"no board with index {i} (there are {len(boards)}; list them with: just discover)")
        return boards[i - 1]
    t = target.lower()
    hits = [
        b
        for b in boards
        if t in {
            (b.address or "").lower(),
            (b.serial or "").lower(),
            (b.node or "").lower(),
            (b.chip or "").lower(),
            b.id.lower(),
        }
    ]
    if not hits:
        raise SelectError(f"no board named {target!r}; list them with: just discover")
    if len(hits) > 1:
        raise SelectError(
            f"{target!r} names {len(hits)} boards; use the index instead: "
            + ", ".join(str(boards.index(b) + 1) for b in hits)
        )
    return hits[0]


def needs_firmware(b: Board) -> bool:
    """Silent, in BOOTSEL, or on another ABI than this middleware."""
    return b.info is None or "expects" in b.info.get("ABI", "")


# ---------------------------------------------------------------- U-Boot
#
# A KD240's console is also its bootloader's. U-Boot counts down before it
# boots and any byte that arrives in that window stops it at its prompt, a
# probe's request among them: the board then sits there, silent to mwctl,
# until someone types `boot`. Seen 2026-12-07 on a board its watchdog had
# reset while `just discover` was asking it for sys/info.

UBOOT_PROMPT = b"ZynqMP>"
CONSOLE_BAUD = 115200
# A cold boot's Linux answers about 45 s after U-Boot starts the kernel.
KD240_BOOT_S = 90
# What the boot firmware prints, first-stage loader to U-Boot: while any of
# it is on the console, a write could land in the countdown.
# Phrases, not words: a running payload's log may say "usb" too.
BOOT_TEXT = (b"First Stage Boot Loader", b"PMU Firmware", b"NOTICE:  BL31", b"U-Boot 20", b"autoboot",
             b"DRAM:  ", b"Scanning usb", b"starting USB", b"Hit any key", b"Found U-Boot script",
             b"Retrieving file", b"Loading Ramdisk")
KERNEL_STARTED = b"Starting kernel"


def console_exchange(port: str, send: bytes, seconds: float) -> bytes:
    """Writes `send` to the console at `port` (raw, 115200) and returns what
    comes back within `seconds`. O_NOCTTY: the console must not become this
    process's controlling terminal."""
    import select
    import termios

    fd = os.open(port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    try:
        attrs = termios.tcgetattr(fd)
        attrs[0] = attrs[1] = attrs[3] = 0
        attrs[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
        attrs[4] = attrs[5] = termios.B115200
        termios.tcsetattr(fd, termios.TCSANOW, attrs)
        termios.tcflush(fd, termios.TCIFLUSH)
        if send:
            os.write(fd, send)
        got = b""
        end = time.monotonic() + seconds
        while (left := end - time.monotonic()) > 0:
            if select.select([fd], [], [], min(left, 0.2))[0]:
                got += os.read(fd, 4096)
        return got
    finally:
        os.close(fd)


def console_settled(port: str, exchange=console_exchange, window: float = 1.5, limit: float = 60.0) -> bool:
    """Listens, writing nothing, until the console at `port` is not printing a
    boot: a window of `window` seconds with no boot text in it (silence, or a
    running node's frames), or the boot reaching the kernel. U-Boot prints its
    countdown every second, so a quiet window is not inside one. False after
    `limit` seconds of boot text. A console that cannot be opened is settled:
    the probe that follows reports it."""
    heard = b""
    for _ in range(max(1, math.ceil(limit / window))):
        try:
            got = exchange(port, b"", window)
        except OSError:
            return True
        heard += got
        if KERNEL_STARTED in heard or not any(t in got for t in BOOT_TEXT):
            return True
    return False


def at_uboot_prompt(port: str, exchange=console_exchange) -> bool:
    """Whether the console at `port` answers a carriage return with U-Boot's
    prompt. Only asked of a console that did not answer sys/info, so the
    byte it sends cannot stop a boot that the probe has not already stopped;
    the NULs end any frame a running node was reading, which drops the rest."""
    try:
        return UBOOT_PROMPT in exchange(port, b"\x00\r\x00", 1.0)
    except OSError:
        return False


def uboot_boot(port: str, exchange=console_exchange) -> bool:
    """Types `boot` at the U-Boot prompt on `port` (after Ctrl-C, which
    clears a half-typed line). True when U-Boot answered, False when the
    console is not at the prompt, in which case nothing is typed."""
    if not at_uboot_prompt(port, exchange):
        return False
    return bool(exchange(port, b"\x03boot\r", 3.0))


def is_kd240_console(b: Board) -> bool:
    return b.kind is not None and b.kind.family == "kd240-console"


def boot_main(argv: list[str]) -> int:
    """`just provision boot [index]`: resume a KD240 stopped at U-Boot."""
    try:
        boards = discover(build_mwctl(), kinds=("usb",))
        consoles = [b for b in boards if is_kd240_console(b) and b.address]
        if argv:
            board = select(boards, argv[0])
        elif len(consoles) == 1:
            board = consoles[0]
        else:
            raise SelectError(f"{len(consoles)} KD240 consoles on USB; say which: just provision boot <index>")
    except (SelectError, ValueError) as e:
        print(f"provision boot: {e}", file=sys.stderr)
        return 1
    if not (is_kd240_console(board) and board.address):
        print(f"provision boot: {board.id} is not a KD240 console", file=sys.stderr)
        return 1
    if board.info is not None:
        print(f"{board.address} answers sys/info: it has booted, nothing to do")
        return 0
    if not uboot_boot(board.address):
        print(f"provision boot: {board.address} is not at a U-Boot prompt (no '{UBOOT_PROMPT.decode()}'); "
              "if the board is booting, wait a minute and run: just discover", file=sys.stderr)
        return 1
    print(f"typed boot at {board.address}; Linux and the node take about a minute\n"
          "next: just discover   (MW_HIL_KD240_WAIT_S=90 just discover waits for it)")
    return 0


# The three steps, in the order a new board meets them. `just` with no
# argument prints them (the justfile's default recipe calls `steps`), and
# `next_step` names the one a board is at.
STEPS = (
    ("just discover", "what is plugged in or on the LAN, and what each board needs next"),
    ("just provision [index]", "firmware where it is missing or old (flash <index> for a first one)"),
    ("just push lan <file>|hello [index]", "a payload (.wasm; hello is a built-in one) or a firmware image onto a board"),
)


def steps() -> list[str]:
    """The steps as `just` prints them."""
    width = max(len(cmd) for cmd, _ in STEPS)
    lines = ["Three steps; each command ends by naming the next one for each board:"]
    lines += [f"  {n}. {cmd:<{width}}  {what}" for n, (cmd, what) in enumerate(STEPS, 1)]
    return lines


def parse_trust(text: str) -> str | None:
    """"unclaimed" or "claimed" from `mwctl trust info`; None when it says neither."""
    for line in text.splitlines():
        if line.startswith("trust:"):
            return "unclaimed" if "unclaimed" in line else "claimed"
    return None


def next_step(b: Board, index: int, trust: str | None = None, signing: bool | None = None,
              router: bool | None = None, uboot: bool = False) -> list[str]:
    """What to run next for board `index`, from what it said: one line
    (`next:`, or `ready:` once a payload is installed), and a second for a
    Linux board on USB (`mesh:`, its mesh identity is a separate step).

    `trust` is parse_trust's answer when the board was asked. `signing` and
    `router` say whether a signing key and MW_ZENOH_ROUTER are set; None
    reads the environment and what `just remote` stored. `uboot`: a silent
    KD240 console was found at its U-Boot prompt (at_uboot_prompt)."""
    if signing is None:
        signing = bool(signing_args())
    waiting = waiting_as(b)
    if waiting == "probe":
        return [f"next: just provision flash {index} --chip <chip>   (a debug probe: name the chip it is wired to)"]
    if waiting:
        return [f"next: just provision flash {index}   (in its ROM bootloader, {waiting}: no firmware of ours yet)"]
    if b.info is None:
        if uboot:
            return [f"next: just provision boot {index}   (stopped at its U-Boot prompt: a byte that arrives "
                    f"during the boot countdown stops it, and a probe's request is such a byte)"]
        if is_kd240_console(b):
            return [f"next: just discover again   (nothing answers on the console; a board that is booting "
                    f"takes about a minute, and MW_HIL_KD240_WAIT_S=90 waits for it)"]
        return [f"next: just provision {index}   (silent: no firmware of ours answers)"]
    if "expects" in b.info.get("ABI", ""):
        return [f"next: just provision {index}   (its firmware is on another ABI)"]
    chip = b.chip or ""
    linux = chip.startswith("linux-")
    lines = []
    if chip in PROTOCOL_ONLY_CHIPS:
        lines.append("next: nothing; the firmware is current (this chip runs no payloads)")
    else:
        over_zenoh = b.transport in ("zenoh", "zenoh-listen")
        if trust == "claimed" or over_zenoh:
            why = "it pinned a key" if trust == "claimed" else "over Zenoh only signed uploads are taken"
            key = "signed with the key that is set" if signing else f"{NO_SIGNER} first"
            note = f"{why}: {key}"
        elif trust == "unclaimed":
            note = "unclaimed: an unsigned payload is accepted over this cable"
        else:
            note = "signed with MW_SIGNER when the board has pinned a key"
        status = b.info.get("payload status", "")
        if status == "empty":
            lines.append(f"next: just push lan hello {index}   (no payload yet; hello is the built-in test "
                         f"payload, or name a .wasm file; {note})")
        else:
            lines.append(f"ready: payload {status}. To replace it: just push lan <file.wasm> {index}   ({note})")
    if linux and b.transport == "usb":
        if router is None:
            import remote  # here, not at the top: remote.py has no need of boards.py
            router = bool(remote.lookup("MW_ZENOH_ROUTER")[0])
        first = "" if router else "after: just remote router <tls/host:port>; "
        lines.append(f"mesh: just provision {index}   ({first}gives it a mesh identity, kd240-<node id>)")
    return lines


if __name__ == "__main__":
    # `python3 tests/hil/boards.py`: build the one mwctl and print its path
    # (the justfile's recipes that call mwctl themselves). `steps`: the
    # three steps, for `just` with no argument.
    if sys.argv[1:] == ["steps"]:
        print("\n".join(steps()))
    elif sys.argv[1:2] == ["boot"] and len(sys.argv) <= 3:
        sys.exit(boot_main(sys.argv[2:]))
    else:
        print(build_mwctl().exe)
