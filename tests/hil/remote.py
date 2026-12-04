"""The remote servers the commands talk to, and where they are named.

    just remote                              # what is in effect, and from where
    just remote auth https://auth.example/realms/mw
    just remote admin https://admin.example router tls/mesh.example:443 tls ~/mesh/tls
    just remote clear                        # forget the stored values

No server is built in. Each of the four is taken from the process environment
first, then from the file `just remote` writes, and is otherwise unset, which
is an error for the command that needs it:

    MW_AUTH_ISSUER     auth     the OpenID Connect issuer (`just auth`, enrolment)
    MW_ADMIN_URL       admin    the enrolment server (`just provision`)
    MW_ZENOH_ROUTER    router   the mesh router, tls/host:port (`just push remote`)
    MW_ZENOH_TLS_DIR   tls      the directory with ca, cert and key for the router

The file is $XDG_CONFIG_HOME/mwctl/remote.env, else ~/.config/mwctl/remote.env
(beside mwctl's auth.json), mode 0600. It is read as text and never run: only
`NAME=value` lines for exactly those four names count, and the value is the
rest of the line as it stands.
"""

from __future__ import annotations

import os
import re
import shlex
import sys
import tempfile
import urllib.parse
from pathlib import Path

# The variables, and the word `just remote` takes for each.
WORDS = {
    "auth": "MW_AUTH_ISSUER",
    "admin": "MW_ADMIN_URL",
    "router": "MW_ZENOH_ROUTER",
    "tls": "MW_ZENOH_TLS_DIR",
}
NAMES = tuple(WORDS.values())
HINTS = {
    "MW_AUTH_ISSUER": "auth <issuer-url>",
    "MW_ADMIN_URL": "admin <url>",
    "MW_ZENOH_ROUTER": "router <tls/host:port>",
    "MW_ZENOH_TLS_DIR": "tls <dir>",
}
USAGE = "usage: just remote [auth <issuer-url>] [admin <url>] [router <tls/host:port>] [tls <dir>] [clear]"
_LINE = re.compile(r"(%s)=(.*)" % "|".join(NAMES))
_ROUTER = re.compile(r"tls/(\[[0-9A-Fa-f:.]+\]|[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?):([0-9]{1,5})")


class RemoteError(Exception):
    pass


def path(env=None) -> Path:
    """The file: beside mwctl's auth.json (tools/mwctl/src/auth.rs)."""
    env = os.environ if env is None else env
    if env.get("XDG_CONFIG_HOME"):
        base = Path(env["XDG_CONFIG_HOME"])
    elif env.get("HOME"):
        base = Path(env["HOME"]) / ".config"
    else:
        raise RemoteError("neither XDG_CONFIG_HOME nor HOME is set, so there is no place for mwctl/remote.env")
    return base / "mwctl" / "remote.env"


def read(p: Path) -> dict[str, str]:
    """The four names' values in the file; {} when there is none. Every other
    line is ignored, and no value is expanded, unquoted or run."""
    try:
        text = p.read_text()
    except (FileNotFoundError, NotADirectoryError):
        return {}
    except (OSError, UnicodeDecodeError) as e:
        raise RemoteError(f"{p}: {e}") from None
    out = {}
    for line in text.splitlines():
        m = _LINE.fullmatch(line.strip())
        if m and m.group(2).strip():
            out[m.group(1)] = m.group(2).strip()
    return out


def lookup(name: str, env=None) -> tuple[str | None, str]:
    """(value, source) for one of the four names; the source is "environment",
    "file" or "unset" (then the value is None)."""
    if name not in NAMES:
        raise RemoteError(f"{name} is not one of {', '.join(NAMES)}")
    env = os.environ if env is None else env
    if env.get(name):
        return env[name], "environment"
    value = read(path(env)).get(name)
    return (value, "file") if value else (None, "unset")


def require(name: str, env=None) -> str:
    """The value, or RemoteError naming the variable and `just remote`."""
    value, _ = lookup(name, env)
    if value is None:
        raise RemoteError(f"{name} is not set: export it, or store it with: just remote {HINTS[name]}")
    return value


def environ(env=None) -> dict[str, str]:
    """The environment for a child process (mwctl): `env` plus each of the
    four names the file gives and the environment does not."""
    env = os.environ if env is None else env
    out = dict(env)
    for name in NAMES:
        value, source = lookup(name, env)
        if source == "file":
            out[name] = value
    return out


def exports(names, env=None) -> str:
    """`export NAME='value'` lines a shell can eval for `names` (each one of
    the four, each required): the value is quoted, so it is never evaluated."""
    return "".join(f"export {name}={shlex.quote(require(name, env))}\n" for name in names)


def url_ok(url: str) -> bool:
    """`https://<host>`, or plain `http://` to localhost or 127.0.0.1 only;
    never with userinfo (`user@`). Raises ValueError for a malformed URL."""
    u = urllib.parse.urlsplit(url)
    _ = u.port  # raises ValueError for a bad port
    if "@" in u.netloc or u.username is not None or u.password is not None or not u.hostname:
        return False
    if u.scheme == "https":
        return True
    return u.scheme == "http" and u.hostname in ("localhost", "127.0.0.1")


def router_ok(router: str) -> bool:
    """`tls/host:port`: a host name, an IPv4 address or a bracketed IPv6 one."""
    m = _ROUTER.fullmatch(router)
    return bool(m) and 1 <= int(m.group(3)) <= 65535


def validate(name: str, value: str) -> str:
    """`value` as it is stored for `name`, or RemoteError saying what it must be."""
    if name not in NAMES:
        raise RemoteError(f"{name} is not one of {', '.join(NAMES)}")
    if "\n" in value or "\r" in value or "\0" in value:
        raise RemoteError(f"{name}: the value must be one line")
    value = value.strip()
    if not value:
        raise RemoteError(f"{name}: the value is empty")
    if name in ("MW_AUTH_ISSUER", "MW_ADMIN_URL"):
        try:
            ok = url_ok(value)
        except ValueError as e:
            raise RemoteError(f"{name}: {value} is not a valid URL: {e}") from None
        if not ok or any(c.isspace() for c in value):
            raise RemoteError(
                f"{name} must be https://<host>[/path] (plain http only to localhost or 127.0.0.1, no user@), not {value}")
        return value.rstrip("/")
    if name == "MW_ZENOH_ROUTER":
        if not router_ok(value):
            raise RemoteError(f"{name} must be tls/host:port (the mesh router, over mTLS), not {value}")
        return value
    d = Path(value).expanduser()
    if not d.is_dir():
        raise RemoteError(f"{name}: {value} is not a directory (it holds ca, cert and key for the router)")
    return str(d.resolve())


def write(p: Path, values: dict[str, str]) -> None:
    """Replaces the file with `values` (mode 0600, its directory 0700 when
    made here); with no values, removes it."""
    if not values:
        p.unlink(missing_ok=True)
        return
    p.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    text = "# Written by `just remote`. Read as NAME=value lines, never run as shell.\n"
    text += "".join(f"{name}={values[name]}\n" for name in NAMES if name in values)
    fd, tmp = tempfile.mkstemp(dir=p.parent, prefix=".remote.env.")  # created 0600
    try:
        with os.fdopen(fd, "w") as f:
            f.write(text)
        os.replace(tmp, p)
    except BaseException:
        Path(tmp).unlink(missing_ok=True)
        raise


def show(env=None) -> list[str]:
    """One line per name: its value in effect and where it came from."""
    env = os.environ if env is None else env
    p = path(env)
    stored = read(p)
    lines = []
    for word, name in WORDS.items():
        value, source = lookup(name, env)
        if source == "environment":
            note = "environment"
            if stored.get(name) and stored[name] != value:
                note += f"; the file has {stored[name]}"
        elif source == "file":
            note = f"file {p}"
        else:
            note = f"unset; set it with: just remote {HINTS[name]}"
        lines.append(f"{name:<17} {value or '-':<40} ({note})")
    return lines


def main(argv: list[str], env=None) -> int:
    env = os.environ if env is None else env
    try:
        if argv[:1] == ["--export"]:  # the justfile's _remote-env
            sys.stdout.write(exports(argv[1:], env))
            return 0
        if not argv:
            print("\n".join(show(env)))
            return 0
        p = path(env)
        clear = "clear" in argv
        pairs = [a for a in argv if a != "clear"]
        if len(pairs) % 2 or any(w not in WORDS for w in pairs[::2]):
            print(USAGE, file=sys.stderr)
            return 2
        values = {} if clear else read(p)
        for word, value in zip(pairs[::2], pairs[1::2]):
            values[WORDS[word]] = validate(WORDS[word], value)
        write(p, values)
        print(f"removed {p}" if not values else f"wrote {p}")
        print("\n".join(show(env)))
        return 0
    except RemoteError as e:
        print(f"remote: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
