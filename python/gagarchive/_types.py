"""Results returned by the native module."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from uuid import UUID


@dataclass(frozen=True)
class ArchiveInfo:
    archive_id: UUID
    archive_size: int
    index_size: int
    entry_count: int
    page_count: int


@dataclass(frozen=True)
class WritePosition:
    """Logical sizes at a checkpoint. They do not imply durable storage."""

    archive_offset: int
    entry_count: int
    page_count: int
    page_bytes: int
    descriptor_bytes: int


@dataclass(frozen=True)
class Progress:
    """Cumulative counters of one operation."""

    completed_entries: int
    input_bytes: int
    output_bytes: int


@dataclass(frozen=True)
class PackReport:
    archive_id: UUID
    archive_size: int
    index_size: int
    entries: int


@dataclass(frozen=True)
class IndexReport:
    destination: Path
    info: ArchiveInfo


@dataclass(frozen=True)
class ReadReport:
    info: ArchiveInfo
    progress: Progress


@dataclass(frozen=True)
class PackJobStatus:
    id: str
    phase: str
    running: bool
    pause_requested: bool
    completed_entries: int
    total_entries: int
    durable_bytes: int
    destination: Path


@dataclass(frozen=True)
class Identity:
    account: str
    arn: str


@dataclass(frozen=True)
class ObjectMetadata:
    """HeadObject fields. Object metadata alone cannot verify a pairing."""

    size: int
    version_id: str | None
    etag: str | None
    storage_class: str
    restore: str | None
    archive_status: str | None
    archive_id: str | None
    index_sha256: str | None


@dataclass(frozen=True)
class S3Object:
    uri: str
    key: str
    size: int
    storage_class: str


@dataclass(frozen=True)
class RestoreStatus:
    object: ObjectMetadata
    #: "online", "cold", "restoring", "restored" or "expired".
    state: str
    available: bool
    expires_at: datetime | None


@dataclass(frozen=True)
class RestorePlan:
    """Status just before the decision and what was or would be requested."""

    before: RestoreStatus
    tier: str
    days: int
    #: "would_request", "accepted", "already_in_progress" or "already_available".
    action: str
    restore_bytes: int


@dataclass(frozen=True)
class RecoveryReport:
    archive: str
    index: str
    archive_id: UUID
    index_size: int
    already_published: bool


@dataclass(frozen=True)
class TransferPlan:
    archive: str
    index: str
    stage: str
    archive_id: UUID
    storage_class: str
    max_archive_bytes: int
    max_index_bytes: int
    part_bytes: int
    scratch_bytes: int
    job_dir: Path


@dataclass(frozen=True)
class TransferReport:
    archive: PackReport
    index_sha256: str
    parts: int
    peak_part_bytes: int


@dataclass(frozen=True)
class UploadJobStatus:
    id: str
    phase: str
    running: bool
    pause_requested: bool
    confirmed_bytes: int
    #: An upper bound while archive_bytes_estimated is true.
    archive_bytes: int
    archive_bytes_estimated: bool
    direct_pack: bool
    profile: str | None
    region: str | None


@dataclass(frozen=True)
class ResumeReport:
    """Bytes handled by one resume() call, excluding SDK retries."""

    sent_bytes: int
    reused_bytes: int
    source_bytes_read: int
