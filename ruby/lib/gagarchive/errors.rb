# frozen_string_literal: true

module Gagarchive
  # Base class of all archive and operation failures.
  #
  # Messages are fixed descriptions without paths, URLs or AWS diagnostics. An
  # exception raised by a caller's IO object or block passes through unchanged
  # instead of being wrapped in one of these classes.
  class Error < StandardError
    # Stable category as a Symbol, such as :not_found or :integrity.
    attr_reader :kind
    # Operating system error number if a local file operation failed. The
    # matching Errno exception is the cause.
    attr_reader :errno
    # Why a job refused an operation: :busy, :missing_upload, :cancelling,
    # :cancelled, :invalid_journal or :published.
    attr_reader :reason

    def initialize(message = nil, kind: :other, errno: nil, reason: nil)
      super(message)
      @kind = kind
      @errno = errno
      @reason = reason
    end
  end

  # A completed lookup established that the path or job is absent.
  class NotFoundError < Error; end
  # Required data could not be read or written, including short reads.
  class UnavailableError < Error; end
  # The bytes or arguments violate the format.
  class MalformedError < Error; end
  # A digest, checksum or identity does not match. Discard the output.
  class IntegrityError < Error; end
  # The format version, file type or request is not supported.
  class UnsupportedError < Error; end
  # A configured limit or the available disk space was exceeded.
  class ResourceLimitError < Error; end
  # The operation stopped after a cancellation or pause request.
  class CancelledError < Error; end
  # The destination exists. Outputs are never overwritten.
  class AlreadyExistsError < Error; end
  # An input changed while it was in use.
  class SourceChangedError < Error; end
  # AWS refused a request for a reason the caller can fix.
  class AwsError < UnavailableError; end
  # No region was passed or configured.
  class MissingRegionError < AwsError; end
  # No valid credentials were found for this client.
  class CredentialsError < AwsError; end
  # Renew the session, create a new S3::Client and retry or resume.
  class ExpiredSessionError < AwsError; end
  # The caller identity lacks a permission for this operation.
  class AccessDeniedError < AwsError; end
  # The archive is in cold storage. Request a restore before reading.
  class RestoreRequiredError < AwsError; end

  # Raises the errors of the native module.
  module Failures # :nodoc:
    CLASSES = {
      not_found: NotFoundError,
      unavailable: UnavailableError,
      malformed: MalformedError,
      integrity: IntegrityError,
      unsupported: UnsupportedError,
      resource_limit: ResourceLimitError,
      cancelled: CancelledError,
      already_exists: AlreadyExistsError,
      source_changed: SourceChangedError,
      missing_region: MissingRegionError,
      credentials: CredentialsError,
      expired_session: ExpiredSessionError,
      access_denied: AccessDeniedError,
      restore_required: RestoreRequiredError
    }.freeze
    private_constant :CLASSES

    def self.fail(name, kind, message, errno, reason)
      error = CLASSES.fetch(name, Error).new(message, kind:, errno:, reason:)
      error.set_backtrace(caller(1))
      raise error unless errno

      raise error, cause: SystemCallError.new(nil, errno)
    end
  end
  private_constant :Failures
end
