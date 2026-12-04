"""The remote servers (`just remote`, remote.py): the process environment
first, then ~/.config/mwctl/remote.env, else an error. Pure: only files under
tmp_path are touched."""

from __future__ import annotations

import os
import stat

import pytest

import remote as R


def env(tmp_path, **extra) -> dict[str, str]:
    return {"HOME": str(tmp_path / "home"), **extra}


def test_the_file_sits_beside_auth_json(tmp_path):
    assert R.path({"HOME": "/h"}) == R.Path("/h/.config/mwctl/remote.env")
    assert R.path({"HOME": "/h", "XDG_CONFIG_HOME": "/x"}) == R.Path("/x/mwctl/remote.env")
    assert R.path({"HOME": "/h", "XDG_CONFIG_HOME": ""}) == R.Path("/h/.config/mwctl/remote.env")
    with pytest.raises(R.RemoteError, match="neither XDG_CONFIG_HOME nor HOME"):
        R.path({})


def test_environment_wins_over_the_file_and_unset_is_named(tmp_path):
    e = env(tmp_path)
    R.write(R.path(e), {"MW_AUTH_ISSUER": "https://file.example/realms/a", "MW_ADMIN_URL": "https://admin.example"})
    assert R.lookup("MW_AUTH_ISSUER", e) == ("https://file.example/realms/a", "file")
    e["MW_AUTH_ISSUER"] = "https://env.example"
    assert R.lookup("MW_AUTH_ISSUER", e) == ("https://env.example", "environment")
    e["MW_AUTH_ISSUER"] = ""  # an empty variable is not a value
    assert R.lookup("MW_AUTH_ISSUER", e) == ("https://file.example/realms/a", "file")
    assert R.lookup("MW_ZENOH_ROUTER", e) == (None, "unset")


def test_unset_is_an_error_naming_the_variable_and_just_remote(tmp_path):
    e = env(tmp_path)
    for name, word in (("MW_AUTH_ISSUER", "auth"), ("MW_ADMIN_URL", "admin"),
                       ("MW_ZENOH_ROUTER", "router"), ("MW_ZENOH_TLS_DIR", "tls")):
        with pytest.raises(R.RemoteError) as err:
            R.require(name, e)
        assert f"{name} is not set" in str(err.value)
        assert f"just remote {word} " in str(err.value)


def test_only_the_four_names_are_read_and_nothing_is_evaluated(tmp_path):
    e = env(tmp_path)
    p = R.path(e)
    p.parent.mkdir(parents=True)
    marker = tmp_path / "evaluated"
    p.write_text(
        "# a comment\n"
        "PATH=/nowhere\n"
        "LD_PRELOAD=/tmp/x.so\n"
        "export MW_ADMIN_URL=https://exported.example\n"
        f"MW_ZENOH_ROUTER=$(touch {marker})\n"
        "MW_AUTH_ISSUER='https://quoted.example'; echo hi\n"
        "MW_ZENOH_TLS_DIR=\n"
        "not a line\n"
    )
    got = R.read(p)
    assert set(got) == {"MW_ZENOH_ROUTER", "MW_AUTH_ISSUER"}
    assert got["MW_ZENOH_ROUTER"] == f"$(touch {marker})"  # the text, not its result
    assert got["MW_AUTH_ISSUER"] == "'https://quoted.example'; echo hi"
    merged = R.environ(e)
    assert "PATH" not in merged or merged["PATH"] != "/nowhere"
    assert "LD_PRELOAD" not in merged
    assert not marker.exists()


def test_exports_are_quoted_so_a_shell_never_evaluates_a_value(tmp_path):
    import subprocess

    marker = tmp_path / "evaluated"
    e = env(tmp_path, MW_AUTH_ISSUER=f"https://a.example/$(touch {marker})'; touch {marker}; '")
    text = R.exports(["MW_AUTH_ISSUER"], e)
    assert text.startswith("export MW_AUTH_ISSUER=")
    out = subprocess.run(["bash", "-c", text + '\nprintf %s "$MW_AUTH_ISSUER"'], capture_output=True, text=True)
    assert out.stdout == e["MW_AUTH_ISSUER"]
    assert not marker.exists()
    with pytest.raises(R.RemoteError, match="not one of"):
        R.exports(["PATH"], e)
    with pytest.raises(R.RemoteError, match="MW_ADMIN_URL is not set"):
        R.exports(["MW_ADMIN_URL"], e)


def test_the_file_is_written_0600_in_a_0700_directory(tmp_path):
    e = env(tmp_path)
    p = R.path(e)
    R.write(p, {"MW_ADMIN_URL": "https://admin.example"})
    assert stat.S_IMODE(p.stat().st_mode) == 0o600
    assert stat.S_IMODE(p.parent.stat().st_mode) == 0o700
    os.chmod(p, 0o644)  # a file someone loosened is tightened on the next write
    R.write(p, {"MW_ADMIN_URL": "https://admin2.example"})
    assert stat.S_IMODE(p.stat().st_mode) == 0o600
    assert R.read(p) == {"MW_ADMIN_URL": "https://admin2.example"}
    assert [f.name for f in p.parent.iterdir()] == ["remote.env"]  # no temporary file left


def test_values_are_validated_before_they_are_stored(tmp_path):
    d = tmp_path / "tls"
    d.mkdir()
    assert R.validate("MW_AUTH_ISSUER", "https://auth.example/realms/mw/") == "https://auth.example/realms/mw"
    assert R.validate("MW_ADMIN_URL", "http://127.0.0.1:8443") == "http://127.0.0.1:8443"
    assert R.validate("MW_ZENOH_ROUTER", "tls/mesh.example:443") == "tls/mesh.example:443"
    assert R.validate("MW_ZENOH_ROUTER", "tls/[fd00::1]:7447") == "tls/[fd00::1]:7447"
    assert R.validate("MW_ZENOH_TLS_DIR", str(d)) == str(d)
    for name, bad in (
        ("MW_AUTH_ISSUER", "auth.example"),
        ("MW_AUTH_ISSUER", "http://auth.example"),  # plain http only to localhost
        ("MW_ADMIN_URL", "https://user@admin.example"),
        ("MW_ADMIN_URL", "https://admin.example\nMW_ZENOH_ROUTER=tls/evil:1"),
        ("MW_ZENOH_ROUTER", "tcp/mesh.example:7447"),
        ("MW_ZENOH_ROUTER", "tls/mesh.example"),
        ("MW_ZENOH_ROUTER", "tls/mesh.example:99999"),
        ("MW_ZENOH_ROUTER", "tls/mesh.example:443\n"),
        ("MW_ZENOH_TLS_DIR", str(tmp_path / "missing")),
        ("MW_ZENOH_TLS_DIR", str(d) + "\n"),
    ):
        with pytest.raises(R.RemoteError):
            R.validate(name, bad)


def run(tmp_path, *argv, **extra):
    return R.main(list(argv), env(tmp_path, **extra))


def test_set_show_and_clear_round_trip(tmp_path, capsys):
    d = tmp_path / "tls"
    d.mkdir()
    assert run(tmp_path, "auth", "https://auth.example/realms/mw", "admin", "https://admin.example",
               "router", "tls/mesh.example:443", "tls", str(d)) == 0
    capsys.readouterr()
    assert R.read(R.path(env(tmp_path))) == {
        "MW_AUTH_ISSUER": "https://auth.example/realms/mw",
        "MW_ADMIN_URL": "https://admin.example",
        "MW_ZENOH_ROUTER": "tls/mesh.example:443",
        "MW_ZENOH_TLS_DIR": str(d),
    }
    # One value changed: the others stay.
    assert run(tmp_path, "router", "tls/other.example:7447") == 0
    capsys.readouterr()
    assert run(tmp_path, MW_ADMIN_URL="https://env.example") == 0
    out = capsys.readouterr().out
    # Each line: NAME, value, (source ...). Compared as fields, not substrings.
    rows = {f[0]: (f[1], f[2].strip("(;)")) for f in (line.split() for line in out.splitlines()) if len(f) > 2}
    assert rows["MW_AUTH_ISSUER"] == ("https://auth.example/realms/mw", "file")
    assert rows["MW_ADMIN_URL"] == ("https://env.example", "environment")
    assert rows["MW_ZENOH_ROUTER"] == ("tls/other.example:7447", "file")
    assert run(tmp_path, "clear") == 0
    assert not R.path(env(tmp_path)).exists()
    capsys.readouterr()
    assert run(tmp_path) == 0
    assert capsys.readouterr().out.count("unset") == 4


def test_a_bad_value_stores_nothing_and_an_unknown_word_is_a_usage_error(tmp_path, capsys):
    assert run(tmp_path, "auth", "https://auth.example", "router", "tcp/x:1") == 1
    assert not R.path(env(tmp_path)).exists()
    assert "MW_ZENOH_ROUTER" in capsys.readouterr().err
    assert run(tmp_path, "server", "https://x.example") == 2
    assert "usage: just remote" in capsys.readouterr().err
    assert run(tmp_path, "auth") == 2  # a word without its value
    assert "usage: just remote" in capsys.readouterr().err
