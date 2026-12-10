"""The payload signer the bench uses: MW_SIGNER, the deprecated MW_HIL_*
names, and mwctl's config.toml (boards.signer, boards.signing_args)."""

from __future__ import annotations

import boards as B


def test_mw_signer_is_the_one_setting(tmp_path):
    env = {"MW_SIGNER": "pkcs11:mw-payload", "HOME": str(tmp_path)}
    assert B.signer(env) == ("pkcs11:mw-payload", "MW_SIGNER")
    assert B.signing_args(env) == ["--pkcs11", "mw-payload"]
    env["MW_SIGNER"] = "file:/k/a:b.key"
    assert B.signing_args(env) == ["--key", "/k/a:b.key"]
    env["MW_SIGNER"] = "/k/release.key"
    assert B.signing_args(env) == ["--key", "/k/release.key"]


def test_the_old_names_are_used_only_when_mw_signer_is_unset(tmp_path):
    env = {"HOME": str(tmp_path), "MW_HIL_KEY": "/k/a.key"}
    assert B.signer(env) == ("file:/k/a.key", "MW_HIL_KEY")
    assert B.signing_args(env) == ["--key", "/k/a.key"]
    env["MW_HIL_PKCS11"] = "mw-release"
    assert B.signer(env) == ("pkcs11:mw-release", "MW_HIL_PKCS11")
    assert B.signing_args(env) == ["--pkcs11", "mw-release"]
    env["MW_SIGNER"] = "pkcs11:mw-payload"
    assert B.signing_args(env) == ["--pkcs11", "mw-payload"]
    # An empty MW_SIGNER (what the justfile exports when nothing is set) is unset.
    env["MW_SIGNER"] = ""
    assert B.signing_args(env) == ["--pkcs11", "mw-release"]


def test_mwctls_config_file_comes_last(tmp_path):
    cfg = tmp_path / "x" / "mwctl"
    cfg.mkdir(parents=True)
    (cfg / "config.toml").write_text('# bench\nsigner = "pkcs11:mw-payload"\n')
    env = {"XDG_CONFIG_HOME": str(tmp_path / "x"), "HOME": "/nonexistent"}
    assert B.signer(env) == ("pkcs11:mw-payload", str(cfg / "config.toml"))
    assert B.signing_args(env) == ["--pkcs11", "mw-payload"]
    assert B.signing_args({**env, "MW_HIL_KEY": "/k/a.key"}) == ["--key", "/k/a.key"]
    # No file, no setting.
    assert B.signer({"HOME": str(tmp_path)}) is None
    assert B.signing_args({"HOME": str(tmp_path)}) == []
    assert B.signing_args({}) == []


def test_a_value_mwctl_refuses_is_left_to_mwctl(tmp_path):
    # mwctl reads MW_SIGNER itself and says what is wrong with it.
    env = {"MW_SIGNER": "p256:/k/id.key", "HOME": str(tmp_path)}
    assert B.signer(env) == ("p256:/k/id.key", "MW_SIGNER")
    assert B.signing_args(env) == []
