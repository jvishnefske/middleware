"""bundle_file() in kria-update.py: only the bundle's own names, and never a path out of the bundle.

    pytest -q scripts/test_kria_update_paths.py
"""

import importlib.util
import os
import sys

import pytest

_SPEC = importlib.util.spec_from_file_location(
    "kria_update", os.path.join(os.path.dirname(__file__), "kria-update.py")
)
kria = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(kria)


def test_a_bundle_name_resolves_inside_the_bundle(tmp_path):
    (tmp_path / "Image").write_bytes(b"x")
    assert kria.bundle_file(str(tmp_path), "Image") == os.path.realpath(tmp_path / "Image")


def test_a_name_that_is_not_a_bundle_file_is_refused(tmp_path):
    with pytest.raises(SystemExit):
        kria.bundle_file(str(tmp_path), "../etc/passwd")
    with pytest.raises(SystemExit):
        kria.bundle_file(str(tmp_path), "notes.txt")


@pytest.mark.skipif(sys.platform == "win32", reason="symlinks")
def test_a_bundle_file_that_links_out_of_the_bundle_is_refused(tmp_path):
    outside = tmp_path / "outside"
    outside.write_bytes(b"secret")
    bundle = tmp_path / "bundle"
    bundle.mkdir()
    # an allowed name, so only the containment check can refuse it
    (bundle / "initrd").symlink_to(outside)
    with pytest.raises(SystemExit):
        kria.bundle_file(str(bundle), "initrd")


def test_a_symlinked_bundle_directory_still_works(tmp_path):
    real = tmp_path / "real"
    real.mkdir()
    (real / "dtb").write_bytes(b"x")
    link = tmp_path / "link"
    link.symlink_to(real, target_is_directory=True)
    assert kria.bundle_file(str(link), "dtb") == os.path.realpath(real / "dtb")
