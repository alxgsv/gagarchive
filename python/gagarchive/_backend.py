"""Choose the native module before anything imports it.

The module in gagarchive-s3 is this one built with S3 support. It replaces
gagarchive._native as a whole, because two native modules cannot share types
such as Source and CancellationToken.
"""

from __future__ import annotations

import sys
from importlib import import_module
from importlib.metadata import PackageNotFoundError, version

HINT = 'Install it with pip install "gagarchive[s3]"'


def _mismatch() -> ImportError | None:
    try:
        base, full = version("gagarchive"), version("gagarchive-s3")
    except PackageNotFoundError:
        # A frozen application can leave out package metadata.
        return None
    if base == full:
        return None
    return ImportError(f"gagarchive-s3 {full} does not match gagarchive {base}. {HINT}")


def _select() -> ImportError | None:
    """Return why S3 support is unavailable. Local use works regardless."""
    try:
        import_module("gagarchive_s3")
        if error := _mismatch():
            return error
        native = import_module("gagarchive_s3._native")
    except ModuleNotFoundError as error:
        if error.name == "gagarchive_s3":
            return ImportError(f"gagarchive has no S3 support. {HINT}")
        return error
    except ImportError as error:
        return error
    if not native.S3:
        return ImportError("this gagarchive-s3 was built without S3 support")
    # Importing a submodule normally does both of these.
    sys.modules["gagarchive._native"] = native
    sys.modules["gagarchive"]._native = native  # type: ignore[attr-defined]
    return None


s3_error = _select()
