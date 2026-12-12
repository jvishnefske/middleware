#!/usr/bin/env python3
"""Worst-case stack depth of an entry symbol: per-function frames from
LLVM's .stack_sizes (-Z emit-stack-sizes), call edges from the
disassembly (bl/blx to symbols; b/b.w tail calls reuse the frame).

usage: stack.py ARCHIVE.a ENTRY...
The LLVM tools are the nightly toolchain's (`rustc +nightly --print sysroot`).
"""
import argparse, os, re, subprocess, sys, tempfile


def nightly_bindir():
    sysroot = subprocess.run(["rustc", "+nightly", "--print", "sysroot"], capture_output=True, text=True,
                             check=True).stdout.strip()
    host = subprocess.run(["rustc", "+nightly", "-vV"], capture_output=True, text=True, check=True).stdout
    triple = re.search(r"host: (\S+)", host).group(1)
    return os.path.join(sysroot, "lib", "rustlib", triple, "bin")


def die(msg: str) -> None:
    sys.exit(f"stack.py: {msg}")


# This script's directory: run.sh builds the library under it.
HERE = os.path.realpath(os.path.dirname(os.path.abspath(__file__)))


def archive_file(path: str) -> str:
    """`path` resolved (symlinks too), which must be a file under the
    working directory or this script's directory, or exit."""
    full = os.path.realpath(path)
    cwd = os.path.realpath(os.getcwd())
    if not (full.startswith(cwd + os.sep) or full.startswith(HERE + os.sep)):
        die(f"{path}: not under the working directory nor this script's directory")
    if not os.path.isfile(full):
        die(f"{path}: not a file")
    return full


def staged_archive(path: str, d: str) -> str:
    """A copy of the static library at `path` (`!<arch>`, see `archive_file`)
    as `d`/input.a, a name this script chose: llvm-ar is given only that, so
    nothing from the command line reaches its own (where a path starting with
    `-` would be read as an option), and it reads the bytes that were checked."""
    with open(archive_file(path), "rb") as f:
        data = f.read()
    if data[:8] != b"!<arch>\n":
        sys.exit(f"{path}: not an ar archive")
    copy = os.path.join(d, "input.a")
    with open(copy, "wb") as f:
        f.write(data)
    return copy


ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
ap.add_argument("archive", help="the static library (ARCHIVE.a), under the working directory or this script's")
ap.add_argument("entries", nargs="+", metavar="ENTRY", help="an entry symbol")
args = ap.parse_args()
entries = args.entries
bindir = nightly_bindir()
archive = staged_archive(args.archive, tempfile.mkdtemp())
objs = subprocess.run([f"{bindir}/llvm-ar", "t", archive], capture_output=True, text=True).stdout.split()
d = tempfile.mkdtemp()
subprocess.run([f"{bindir}/llvm-ar", "x", archive], cwd=d, check=True)
frames, calls, tails, indirect = {}, {}, {}, set()
for o in objs:
    p = os.path.join(d, o)
    rs = subprocess.run([f"{bindir}/llvm-readobj", "--stack-sizes", p], capture_output=True, text=True).stdout
    for fn, sz in re.findall(r"Functions: \[([^\]]+)\]\s+Size: (0x[0-9A-Fa-f]+|\d+)", rs):
        for f in fn.split(","):
            frames[f.strip()] = int(sz, 0)
    dis = subprocess.run([f"{bindir}/llvm-objdump", "-dr", "--no-show-raw-insn", p], capture_output=True, text=True).stdout
    cur = None
    for line in dis.splitlines():
        m = re.match(r"^[0-9a-f]+ <(.+)>:$", line)
        if m:
            cur = m.group(1); calls.setdefault(cur, set()); tails.setdefault(cur, set()); continue
        if cur is None: continue
        m = re.search(r"R_(?:ARM_THM|RISCV)_(CALL_PLT|CALL|JUMP24|JUMP11|JUMP8)\s+(\S+)", line)
        if m:
            tgt = m.group(2)
            (calls if m.group(1).startswith("CALL") else tails)[cur].add(tgt)
        elif re.search(r"\tbl\s+0x[0-9a-f]+ <([^>+]+)>", line):
            tgt = re.search(r"<([^>+]+)", line.split("bl",1)[1]).group(1)
            if tgt != cur: calls[cur].add(tgt)
        elif re.search(r"\tblx\s+r\d", line):
            indirect.add(cur)
memo = {}
def depth(f, stack=()):
    if f in stack: return 0, [f + " (recursion!)"]
    if f in memo: return memo[f]
    own = frames.get(f)
    best, path = 0, []
    for c in calls.get(f, ()):
        dd, pp = depth(c, stack + (f,))
        if dd > best: best, path = dd, pp
    tail_best, tail_path = 0, []
    for c in tails.get(f, ()):
        if c == f: continue
        dd, pp = depth(c, stack + (f,))
        if dd > tail_best: tail_best, tail_path = dd, pp
    total = max((own or 0) + best, tail_best)
    res = (total, [f"{f} [{own if own is not None else '?'}]"] + (path if (own or 0) + best >= tail_best else tail_path))
    memo[f] = res
    return res
for e in entries:
    tot, path = depth(e)
    print(f"{e}: {tot} bytes worst case")
    for p in path[:40]: print("   ", p)
unknown = [f for f in calls if f not in frames and calls[f]]
print("indirect calls in:", sorted(indirect)[:10])
