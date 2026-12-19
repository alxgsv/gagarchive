"""Read and write Gagarchive v1 files.

This module binds the Format API. It works with paths, bytes and binary file
objects and makes no policy decisions. See gagarchive.app for operations on
directories and local jobs. The optional gagarchive.s3 covers Amazon S3.
"""

# isort: off
from . import _backend as _backend  # Choose the native module first.
# isort: on

from ._errors import (
    AlreadyExistsError,
    CancelledError,
    GagaError,
    IntegrityError,
    MalformedError,
    NotFoundError,
    ResourceLimitError,
    SourceChangedError,
    UnavailableError,
    UnsupportedError,
)
from ._native import (
    Entries,
    Entry,
    Reader,
    Writer,
    check_path,
    open_archive,
    open_index,
)
from ._types import ArchiveInfo, WritePosition

__all__ = [
    "AlreadyExistsError",
    "ArchiveInfo",
    "CancelledError",
    "Entries",
    "Entry",
    "GagaError",
    "IntegrityError",
    "MalformedError",
    "NotFoundError",
    "Reader",
    "ResourceLimitError",
    "SourceChangedError",
    "UnavailableError",
    "UnsupportedError",
    "WritePosition",
    "Writer",
    "check_path",
    "open_archive",
    "open_index",
]
