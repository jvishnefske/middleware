"""node_name() in admin.py: only a node name, rebuilt from its number, reaches mw-pki.

    pytest -q scripts/demo/test_admin_node_name.py
"""

import importlib.util
import os

import pytest

_SPEC = importlib.util.spec_from_file_location("admin", os.path.join(os.path.dirname(__file__), "admin.py"))
admin = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(admin)


@pytest.mark.parametrize(
    "cn",
    ["kd240-0123456789abcdef", "kd240-0000000000000000", "kd240-ffffffffffffffff"],
)
def test_a_node_name_comes_back_unchanged(cn):
    assert admin.node_name(cn) == cn


@pytest.mark.parametrize(
    "cn",
    [
        "",
        "kd240-",
        "kd240-0123456789abcde",  # 15 digits
        "kd240-0123456789abcdef0",  # 17 digits
        "kd240-0123456789ABCDEF",  # upper case
        "kd240-0123456789abcdeg",
        "kd240-0123456789abcdef\n",
        " kd240-0123456789abcdef",
        "--key=other",
        "kd240-0123456789abcdef --key other",
    ],
)
def test_anything_else_is_refused(cn):
    assert admin.node_name(cn) is None
