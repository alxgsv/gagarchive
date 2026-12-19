"""gagarchive works alone and gains gagarchive.s3 from a second package."""

from __future__ import annotations

import subprocess
import sys
from importlib import import_module
from importlib.metadata import requires, version

import pytest

import gagarchive
from gagarchive import _native

needs_s3 = pytest.mark.skipif(not _native.S3, reason="gagarchive-s3 is not installed")

PROBE = """
from gagarchive import _native, app
assert app.Source is _native.Source and not _native.S3
try:
    import gagarchive.s3
except ImportError as error:
    print(error.name, error)
"""


def failing_import(name: str, error: str) -> str:
    """Return code that makes one import fail."""
    return f"""
import sys
class Finder:
    def find_spec(self, name, path, target=None):
        if name == {name!r}:
            raise {error}
sys.meta_path.insert(0, Finder())
"""


def probe(setup: str) -> str:
    result = subprocess.run(
        [sys.executable, "-I", "-c", setup + PROBE], capture_output=True, text=True
    )
    assert result.returncode == 0, result.stderr
    return result.stdout.strip()


def test_versions_are_pinned_to_each_other() -> None:
    current = version("gagarchive")
    extras = [item.replace(" ", "") for item in requires("gagarchive") or []]
    assert any(item.startswith(f"gagarchive-s3=={current};") for item in extras)
    if _native.S3:
        assert version("gagarchive-s3") == current
        assert requires("gagarchive-s3") == [f"gagarchive=={current}"]


def test_local_use_without_s3() -> None:
    hide = failing_import("gagarchive_s3", "ModuleNotFoundError(name=name)")
    shown = probe(hide if _native.S3 else "")
    assert shown.startswith("gagarchive.s3 gagarchive has no S3 support")
    assert 'pip install "gagarchive[s3]"' in shown


@needs_s3
def test_one_native_module_is_loaded() -> None:
    full = import_module("gagarchive_s3._native")
    assert gagarchive._native is full
    assert gagarchive.Entry is full.Entry
    code = "import sys, gagarchive.s3; print(sum('_native' in name for name in sys.modules))"
    result = subprocess.run([sys.executable, "-I", "-c", code], capture_output=True, text=True)
    # Both names refer to the module of gagarchive-s3.
    assert result.stdout == "2\n", result.stderr


@needs_s3
def test_other_versions_are_not_mixed() -> None:
    setup = """
import importlib.metadata as metadata
metadata.version = {"gagarchive": "0.0.9", "gagarchive-s3": "0.0.10rc1"}.get
"""
    assert "gagarchive-s3 0.0.10rc1 does not match gagarchive 0.0.9" in probe(setup)


@needs_s3
def test_a_broken_s3_package_leaves_local_use_working() -> None:
    setup = failing_import("gagarchive_s3._native", "ImportError('cannot load library')")
    assert probe(setup) == "gagarchive.s3 cannot load library"
