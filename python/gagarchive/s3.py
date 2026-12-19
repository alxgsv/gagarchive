"""Optional Amazon S3 operations and resumable uploads.

Importing this module neither reads AWS configuration nor opens connections.
Each S3Client resolves its own profile, region and credentials.
"""

from . import _backend, _native

if not _native.S3:
    raise ImportError(str(_backend.s3_error), name=__name__) from _backend.s3_error

from ._errors import (
    AccessDeniedError,
    AwsError,
    CredentialsError,
    ExpiredSessionError,
    MissingRegionError,
    RestoreRequiredError,
)
from ._native import Objects, S3Client, Transfer, UploadJob, UploadJobs
from ._types import (
    Identity,
    ObjectMetadata,
    RecoveryReport,
    RestorePlan,
    RestoreStatus,
    ResumeReport,
    S3Object,
    TransferPlan,
    TransferReport,
    UploadJobStatus,
)

__all__ = [
    "AccessDeniedError",
    "AwsError",
    "CredentialsError",
    "ExpiredSessionError",
    "Identity",
    "MissingRegionError",
    "ObjectMetadata",
    "Objects",
    "RecoveryReport",
    "RestorePlan",
    "RestoreRequiredError",
    "RestoreStatus",
    "ResumeReport",
    "S3Client",
    "S3Object",
    "Transfer",
    "TransferPlan",
    "TransferReport",
    "UploadJob",
    "UploadJobStatus",
    "UploadJobs",
]
