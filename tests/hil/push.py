"""Send a payload or a firmware image to one board.

    just push lan <file> [index]      # a board `just discover` lists, directly
    just push lan hello [index]       # the built-in test payload, no file needed
    just push remote <file> <node>    # node <node> through the mesh router, over mTLS

A `.wasm` file is a payload: `mwctl upload <file> --start`. A firmware image
(`.uf2`, `.bin`, `.slot`) goes into the inactive A/B slot: `mwctl fw update`.
Both are signed by the signer: MW_SIGNER (pkcs11:<LABEL> or a key file), else
`signer` in mwctl's config.toml (boards.signer; MW_HIL_PKCS11 and MW_HIL_KEY
are deprecated names for MW_SIGNER); over Zenoh a board accepts nothing
unsigned.

`hello` in place of a file is the payload the hardware tests start
(boards.hil_payload): it logs one line and stops, which is enough to see a
board take, start and report a payload before there is one of your own.

`lan`: the index is the one `just discover` prints. With none and exactly one
board, that board; with several, they are listed and nothing is sent.

`remote`: <node> is the board's node id (16 hex digits). The router is
MW_ZENOH_ROUTER (tls/host:port) and the client certificate, key and CA are in
MW_ZENOH_TLS_DIR; each from the environment, else from what `just remote`
stored (remote.py). Neither has a default.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile

import boards as B
import remote

USAGE = "usage: just push lan <file>|hello [index] | just push remote <file>|hello <node>"
HELLO = "hello"
FIRMWARE_SUFFIXES = (".uf2", ".bin", ".slot")
NO_KEY = B.NO_SIGNER
# A firmware update erases, writes, reboots and confirms: its ceiling, not a
# discovery wait.
CEILING_S = 900


class PushError(Exception):
    pass


def file_kind(path: str) -> str:
    """"payload" for a .wasm file, "firmware" for an image mwctl fw update takes."""
    name = path.lower()
    if name.endswith(".wasm"):
        return "payload"
    if name.endswith(FIRMWARE_SUFFIXES):
        return "firmware"
    raise PushError(
        f"{path}: neither a payload (.wasm) nor a firmware image ({', '.join(FIRMWARE_SUFFIXES)})")


def command(exe: str, link: list[str], path: str, sign: list[str], timeout_ms: int | None) -> list[str]:
    """mwctl's argv: `upload <file> --start` or `fw update <file>` on `link`."""
    cmd = [exe, *link]
    if timeout_ms is not None:
        cmd += ["--timeout", str(timeout_ms)]
    if file_kind(path) == "payload":
        return [*cmd, "upload", path, "--start", *sign]
    return [*cmd, "fw", "update", path, *sign]


def lan_command(exe: str, board: B.Board, path: str, sign: list[str]) -> list[str]:
    """The argv for a discovered board, on its own link."""
    kind = file_kind(path)
    if not board.address:
        raise PushError(f"{board.id} is in its bootloader (BOOTSEL): install the firmware first with: just provision <index>")
    if board.transport == "udp" and kind == "firmware":
        raise PushError(f"{board.id}: mwctl has no firmware update over UDP")
    if board.transport in ("zenoh", "zenoh-listen") and not sign:
        raise PushError(f"over Zenoh a board accepts only signed uploads and updates: {NO_KEY}")
    return command(exe, board.link, path, sign, B.Mwctl(exe).timeout_for(board))


def remote_command(exe: str, router: str, tls_dir: str, node: str, path: str, sign: list[str]) -> list[str]:
    """The argv for node `node` through the router, over mTLS."""
    file_kind(path)
    if not re.fullmatch(r"[0-9a-fA-F]{16}", node):
        raise PushError(f"{node!r} is not a node id (16 hex digits, as `just discover` and `mwctl info` print it)")
    if not remote.router_ok(router):
        raise PushError(f"MW_ZENOH_ROUTER must be tls/host:port (the mesh router, over mTLS), not {router}")
    if not sign:
        raise PushError(f"over Zenoh a board accepts only signed uploads and updates: {NO_KEY}")
    link = ["--zenoh", router, "--zenoh-tls-dir", tls_dir, "--node", node.lower()]
    return command(exe, link, path, sign, B.net_timeout_ms())


def pick(boards: list[B.Board], index: str | None) -> B.Board:
    """The board `index` names (boards.select); with no index, the only one."""
    try:
        if index is not None:
            return B.select(boards, index)
    except B.SelectError as e:
        raise PushError(str(e)) from None
    if not boards:
        raise PushError("no board found on USB or the LAN (just discover)")
    if len(boards) > 1:
        raise PushError(
            f"{len(boards)} boards found; say which: just push lan <file> <index>\n" + "\n".join(B.numbered(boards)))
    return boards[0]


def run(cmd: list[str]) -> int:
    print("+ " + " ".join(cmd), flush=True)
    return subprocess.run(cmd, cwd=B.REPO, timeout=CEILING_S).returncode


def main(argv: list[str]) -> int:
    if len(argv) < 2 or argv[0] not in ("lan", "remote") \
            or (argv[0] == "lan" and len(argv) > 3) or (argv[0] == "remote" and len(argv) != 3):
        print(USAGE, file=sys.stderr)
        return 2
    where, path = argv[0], argv[1]
    if path == HELLO and not os.path.exists(path):
        # A directory of this run's own (mode 0700, a fresh name), removed
        # afterwards: a fixed name in a shared /tmp could be replaced by
        # another user between the write and mwctl signing what it reads.
        with tempfile.TemporaryDirectory(prefix="mw-hello-") as own:
            path = os.path.join(own, "hello.wasm")
            with open(path, "xb") as f:
                f.write(B.hil_payload("hello from just push"))
            return send(where, path, argv)
    return send(where, path, argv)


def send(where: str, path: str, argv: list[str]) -> int:
    try:
        file_kind(path)
        if not os.path.isfile(path):
            raise PushError(f"{path}: no such file")
        path = os.path.abspath(path)
        sign = B.signing_args()
        if where == "remote":
            router = remote.require("MW_ZENOH_ROUTER")
            tls_dir = remote.require("MW_ZENOH_TLS_DIR")
            # Checked with a placeholder first, so nothing is built for a bad request.
            remote_command("mwctl", router, tls_dir, argv[2], path, sign)
            cmd = remote_command(B.build_mwctl().exe, router, tls_dir, argv[2], path, sign)
        else:
            mw = B.build_mwctl()
            problems: list[str] = []
            board = pick(B.discover(mw, problems=problems), argv[2] if len(argv) > 2 else None)
            print(f"pushing to {board.id} ({board.address or board.serial})")
            cmd = lan_command(mw.exe, board, path, sign)
        code = run(cmd)
        if code == 0:
            print("next: just discover   (the board's payload status and firmware, as it reports them now)")
        return code
    except (PushError, remote.RemoteError, ValueError) as e:
        print(f"push: {e}", file=sys.stderr)
        return 1
    except subprocess.TimeoutExpired:
        print(f"push: mwctl did not finish in {CEILING_S} s", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
