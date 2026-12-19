"""Pack directories, list, verify and safely extract archives.

Each call passes the whole request to Rust and runs without the GIL. No AWS
configuration, credentials or gaga executable are needed for local archives.
"""

from ._native import (
    CancellationToken,
    Limits,
    PackJob,
    PackJobs,
    Selection,
    Source,
    build_index,
    extract,
    list_entries,
    pack,
    verify,
)
from ._types import IndexReport, PackJobStatus, PackReport, Progress, ReadReport

__all__ = [
    "CancellationToken",
    "IndexReport",
    "Limits",
    "PackJob",
    "PackJobStatus",
    "PackJobs",
    "PackReport",
    "Progress",
    "ReadReport",
    "Selection",
    "Source",
    "build_index",
    "extract",
    "list_entries",
    "pack",
    "verify",
]
