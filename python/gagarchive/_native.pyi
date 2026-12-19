from collections.abc import Callable, Iterable, Iterator
from datetime import timedelta
from io import BufferedReader
from os import PathLike
from typing import Literal, Protocol, TypeAlias, final
from uuid import UUID

from ._types import (
    ArchiveInfo,
    Identity,
    IndexReport,
    ObjectMetadata,
    PackJobStatus,
    PackReport,
    Progress,
    ReadReport,
    RecoveryReport,
    RestorePlan,
    RestoreStatus,
    ResumeReport,
    S3Object,
    TransferPlan,
    TransferReport,
    UploadJobStatus,
    WritePosition,
)

__all__ = [
    "CancellationToken",
    "Chunks",
    "Entries",
    "Entry",
    "HTTP",
    "Limits",
    "Objects",
    "PackJob",
    "PackJobs",
    "Reader",
    "S3",
    "S3Client",
    "Selection",
    "Source",
    "Transfer",
    "UploadJob",
    "UploadJobs",
    "Writer",
    "build_index",
    "check_path",
    "extract",
    "list_entries",
    "open_archive",
    "open_index",
    "pack",
    "verify",
]

class _Readable(Protocol):
    def read(self, size: int, /) -> bytes: ...

class _Seekable(_Readable, Protocol):
    def seek(self, offset: int, whence: int = ..., /) -> object: ...
    def tell(self) -> int: ...

class _Writable(Protocol):
    def write(self, data: bytes, /) -> int: ...

_Path: TypeAlias = str | PathLike[str]
_Bytes: TypeAlias = bytes | bytearray | memoryview
_OnProgress: TypeAlias = Callable[[Progress], object]
_Codec: TypeAlias = Literal["store", "zstd"]
_Compression: TypeAlias = Literal["auto", "store", "zstd"]
_StorageClass: TypeAlias = Literal["DEEP_ARCHIVE", "STANDARD"]
_Tier: TypeAlias = Literal["bulk", "standard"]

HTTP: bool
S3: bool

@final
class Entry:
    """One archive entry. Unknown mode and mtime_ns values are None."""

    @property
    def path(self) -> str: ...
    @property
    def kind(self) -> Literal["file", "directory"]: ...
    @property
    def codec(self) -> _Codec: ...
    @property
    def mode(self) -> int | None: ...
    @property
    def mtime_ns(self) -> int | None: ...
    @property
    def data_offset(self) -> int: ...
    @property
    def stored_size(self) -> int: ...
    @property
    def original_size(self) -> int: ...
    @property
    def content_digest(self) -> bytes: ...
    def is_file(self) -> bool: ...
    def is_dir(self) -> bool: ...
    def __hash__(self) -> int: ...
    def __eq__(self, other: object, /) -> bool: ...

@final
class Entries:
    """Entries in index order, fetched in batches."""

    def __iter__(self) -> Iterator[Entry]: ...
    def __next__(self) -> Entry: ...
    def next_batch(self) -> list[Entry]: ...
    def close(self) -> None: ...
    def __enter__(self) -> Entries: ...
    def __exit__(self, *_args: object) -> None: ...

@final
class Chunks:
    def next(self) -> bytes | None: ...
    def close(self) -> None: ...

@final
class Reader:
    """An open archive or detached index. Safe to share between threads."""

    @property
    def info(self) -> ArchiveInfo: ...
    @property
    def pairing(self) -> Literal["embedded", "unchecked", "matched"]: ...
    @property
    def closed(self) -> bool: ...
    def lookup(self, path: str) -> Entry: ...
    def entries(self, directory: str = "", *, batch_size: int = 1000) -> Entries: ...
    def read(self, path: str) -> bytes: ...
    def read_to(self, path: str, file: _Writable) -> Entry: ...
    def open(self, path: str) -> BufferedReader: ...
    def verify(self) -> None: ...
    def verify_index(self) -> None: ...
    def close(self) -> None: ...
    def __enter__(self) -> Reader: ...
    def __exit__(self, *_args: object) -> None: ...

def open_archive(
    archive: _Path | _Bytes | _Seekable,
    index: _Path | _Bytes | _Seekable | None = None,
    *,
    max_root_bytes: int | None = None,
    max_output_bytes: int | None = None,
    max_directory_bytes: int | None = None,
) -> Reader: ...
def open_index(
    index: _Path | _Bytes | _Seekable,
    *,
    max_root_bytes: int | None = None,
    max_directory_bytes: int | None = None,
) -> Reader: ...
def check_path(path: str) -> None: ...

@final
class Writer:
    """Write strictly ordered entries to a path or a sequential file object."""

    def __new__(
        cls,
        archive: _Path | _Writable,
        index: _Path | _Writable | None = None,
        *,
        archive_id: UUID | None = None,
        page_size: int | None = None,
        zstd_level: int | None = None,
    ) -> Writer: ...
    @property
    def archive_id(self) -> UUID: ...
    @property
    def info(self) -> ArchiveInfo | None: ...
    @property
    def closed(self) -> bool: ...
    def add_file(
        self,
        path: str,
        data: _Bytes | _Readable,
        *,
        codec: _Codec = "zstd",
        mode: int | None = None,
        mtime_ns: int | None = None,
    ) -> Entry: ...
    def add_directory(
        self, path: str, *, mode: int | None = None, mtime_ns: int | None = None
    ) -> Entry: ...
    def checkpoint(self) -> WritePosition: ...
    def finish(self) -> ArchiveInfo: ...
    def close(self) -> None: ...
    def __enter__(self) -> Writer: ...
    def __exit__(self, exc_type: type[BaseException] | None, *_args: object) -> None: ...

@final
class CancellationToken:
    """Request cancellation from any thread. A cancelled token stays cancelled."""

    def __new__(cls) -> CancellationToken: ...
    def cancel(self) -> None: ...
    @property
    def cancelled(self) -> bool: ...

@final
class Limits:
    def __new__(
        cls,
        *,
        max_entries: int | None = None,
        max_output_bytes: int | None = None,
        max_root_bytes: int | None = None,
        max_directory_bytes: int | None = None,
    ) -> Limits: ...

@final
class Selection:
    """A union of paths, directory trees and globs for listing and extraction."""

    def __new__(cls, patterns: Iterable[str]) -> Selection: ...
    @staticmethod
    def literal(paths: Iterable[str]) -> Selection: ...

@final
class Source:
    """An explicit local, HTTP(S) or S3 archive. See also S3Client.open."""

    @staticmethod
    def local(path: _Path, *, embedded_only: bool = False) -> Source: ...
    @staticmethod
    def http(
        url: str,
        index_url: str | None = None,
        *,
        suffix_bytes: int | None = None,
        timeout: timedelta | None = None,
        retries: int | None = None,
    ) -> Source: ...

def pack(
    source: _Path,
    destination: _Path,
    *,
    index: bool = False,
    compression: _Compression = "auto",
    max_inventory_bytes: int | None = None,
    limits: Limits | None = None,
    progress: _OnProgress | None = None,
    cancel: CancellationToken | None = None,
) -> PackReport: ...
def build_index(
    archive: _Path | Source,
    destination: _Path | None = None,
    *,
    limits: Limits | None = None,
    progress: _OnProgress | None = None,
    cancel: CancellationToken | None = None,
) -> IndexReport: ...
def list_entries(
    archive: _Path | Source,
    selection: Selection | None = None,
    *,
    batch_size: int = 1000,
    limits: Limits | None = None,
    cancel: CancellationToken | None = None,
) -> Entries: ...
def verify(
    archive: _Path | Source,
    *,
    limits: Limits | None = None,
    progress: _OnProgress | None = None,
    cancel: CancellationToken | None = None,
) -> ReadReport: ...
def extract(
    archive: _Path | Source,
    destination: _Path,
    selection: Selection | None = None,
    *,
    limits: Limits | None = None,
    progress: _OnProgress | None = None,
    cancel: CancellationToken | None = None,
) -> ReadReport: ...

@final
class PackJobs:
    """Durable local packing jobs in a private directory outside the input."""

    def __new__(cls, root: _Path) -> PackJobs: ...
    def create(
        self,
        source: _Path,
        destination: _Path,
        *,
        index: bool = False,
        compression: _Compression = "auto",
        max_inventory_bytes: int | None = None,
        limits: Limits | None = None,
        cancel: CancellationToken | None = None,
    ) -> PackJob: ...
    def open(self, id: str) -> PackJob: ...
    def list(self) -> list[PackJobStatus]: ...

@final
class PackJob:
    @property
    def id(self) -> str: ...
    def status(self) -> PackJobStatus: ...
    def pause(self) -> None: ...
    def resume(
        self,
        *,
        progress: _OnProgress | None = None,
        cancel: CancellationToken | None = None,
    ) -> PackReport: ...
    def cancel(self) -> None: ...

@final
class S3Client:
    """One AWS configuration with its own credential cache."""

    def __new__(cls, *, profile: str | None = None, region: str | None = None) -> S3Client: ...
    def identity(self) -> Identity: ...
    def head(self, uri: str) -> ObjectMetadata: ...
    def list_objects(
        self, prefix: str, *, batch_size: int = 1000, cancel: CancellationToken | None = None
    ) -> Objects: ...
    def open(
        self,
        uri: str,
        *,
        version_id: str | None = None,
        index_uri: str | None = None,
        cancel: CancellationToken | None = None,
    ) -> Source: ...
    def pack(
        self,
        source: _Path,
        destination: str,
        *,
        compression: _Compression = "auto",
        storage_class: _StorageClass = "DEEP_ARCHIVE",
        part_bytes: int | None = None,
        work_dir: _Path | None = None,
        max_inventory_bytes: int | None = None,
        limits: Limits | None = None,
        cancel: CancellationToken | None = None,
    ) -> Transfer: ...
    def upload(
        self,
        archive: _Path,
        destination: str,
        *,
        storage_class: _StorageClass = "DEEP_ARCHIVE",
        part_bytes: int | None = None,
        work_dir: _Path | None = None,
        limits: Limits | None = None,
        cancel: CancellationToken | None = None,
    ) -> Transfer: ...
    def restore_status(self, uri: str, *, version_id: str | None = None) -> RestoreStatus: ...
    def plan_restore(
        self,
        uri: str,
        *,
        version_id: str | None = None,
        tier: _Tier = "bulk",
        days: int = 1,
    ) -> RestorePlan: ...
    def restore(
        self,
        uri: str,
        *,
        version_id: str | None = None,
        tier: _Tier = "bulk",
        days: int = 1,
        cancel: CancellationToken | None = None,
    ) -> RestorePlan: ...
    def recover_index(
        self,
        stage_uri: str,
        *,
        part_bytes: int | None = None,
        work_dir: _Path | None = None,
        limits: Limits | None = None,
        progress: _OnProgress | None = None,
        cancel: CancellationToken | None = None,
    ) -> RecoveryReport: ...

@final
class Objects:
    def __iter__(self) -> Iterator[S3Object]: ...
    def __next__(self) -> S3Object: ...
    def close(self) -> None: ...
    def __enter__(self) -> Objects: ...
    def __exit__(self, *_args: object) -> None: ...

@final
class Transfer:
    """A prepared one-shot transfer. Closing it removes unused scratch files."""

    @property
    def plan(self) -> TransferPlan: ...
    def execute(
        self,
        *,
        progress: _OnProgress | None = None,
        cancel: CancellationToken | None = None,
    ) -> TransferReport: ...
    def close(self) -> None: ...
    def __enter__(self) -> Transfer: ...
    def __exit__(self, *_args: object) -> None: ...

@final
class UploadJobs:
    """Durable S3 jobs in a private directory outside the input."""

    def __new__(cls, root: _Path) -> UploadJobs: ...
    def create_pack(
        self,
        client: S3Client,
        source: _Path,
        destination: str,
        *,
        compression: _Compression = "auto",
        storage_class: _StorageClass = "DEEP_ARCHIVE",
        part_bytes: int | None = None,
        max_inventory_bytes: int | None = None,
        limits: Limits | None = None,
        cancel: CancellationToken | None = None,
    ) -> UploadJob: ...
    def create_upload(
        self,
        client: S3Client,
        archive: _Path,
        destination: str,
        *,
        storage_class: _StorageClass = "DEEP_ARCHIVE",
        part_bytes: int | None = None,
        limits: Limits | None = None,
        cancel: CancellationToken | None = None,
    ) -> UploadJob: ...
    def open(self, id: str) -> UploadJob: ...
    def list(self) -> list[UploadJobStatus]: ...

@final
class UploadJob:
    @property
    def id(self) -> str: ...
    def status(self) -> UploadJobStatus: ...
    def pause(self) -> None: ...
    def resume(
        self,
        client: S3Client,
        *,
        progress: _OnProgress | None = None,
        cancel: CancellationToken | None = None,
    ) -> ResumeReport: ...
    def cancel(self, client: S3Client) -> None: ...
