"""Exceptions raised by the native module.

Messages are fixed descriptions without paths, URLs or AWS diagnostics.
An exception raised by a caller's file object or progress callback
propagates unchanged instead of being wrapped in one of these classes.
"""

from __future__ import annotations


class GagaError(Exception):
    """Base class of all archive and operation failures."""

    #: Stable category, such as "not_found" or "integrity".
    kind: str = "other"
    #: Operating system error number, if a local file operation failed.
    errno: int | None = None
    #: Why a job refused an operation: "busy", "missing_upload", "cancelling",
    #: "cancelled", "invalid_journal" or "published".
    reason: str | None = None


class NotFoundError(GagaError):
    """A completed lookup established that the path or job is absent."""


class UnavailableError(GagaError):
    """Required data could not be read or written, including short reads."""


class MalformedError(GagaError):
    """The bytes or arguments violate the format."""


class IntegrityError(GagaError):
    """A digest, checksum or identity does not match. Discard the output."""


class UnsupportedError(GagaError):
    """The format version, file type or request is not supported."""


class ResourceLimitError(GagaError):
    """A configured limit or the available disk space was exceeded."""


class CancelledError(GagaError):
    """The operation stopped after a cancellation or pause request."""


class AlreadyExistsError(GagaError):
    """The destination exists. Outputs are never overwritten."""


class SourceChangedError(GagaError):
    """An input changed while it was in use."""


class AwsError(UnavailableError):
    """AWS refused a request for a reason the caller can fix."""


class MissingRegionError(AwsError):
    """No region was passed or configured."""


class CredentialsError(AwsError):
    """No valid credentials were found for this client."""


class ExpiredSessionError(AwsError):
    """Renew the session, create a new S3Client and retry or resume."""


class AccessDeniedError(AwsError):
    """The caller identity lacks a permission for this operation."""


class RestoreRequiredError(AwsError):
    """The archive is in cold storage. Request a restore before reading."""
