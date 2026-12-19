export type ErrorKind =
  | "not_found"
  | "unavailable"
  | "malformed"
  | "integrity"
  | "unsupported"
  | "resource_limit"
  | "cancelled"
  | "already_exists"
  | "source_changed"
  | "other";

export interface GagaErrorOptions extends ErrorOptions {
  code?: string | undefined;
  reason?: string | undefined;
  status?: number | undefined;
}

/**
 * Base class of all errors reported by the library. Messages never contain
 * paths, URLs or provider diagnostics. Exceptions thrown by your own sources
 * and callbacks are passed through unchanged instead.
 */
export class GagaError extends Error {
  readonly kind: ErrorKind = "other";
  /** System error name, such as ENOENT, when the cause is known. */
  readonly code: string | undefined;
  /** Further detail for job errors, such as busy or published. */
  readonly reason: string | undefined;
  /** Status of the HTTP response that caused the error. */
  readonly status: number | undefined;

  constructor(message: string, options: GagaErrorOptions = {}) {
    const { cause } = options;
    super(message, cause === undefined ? undefined : { cause });
    this.name = new.target.name;
    this.code = options.code;
    this.reason = options.reason;
    this.status = options.status;
  }
}

/** The archive has no such entry, or a file or object does not exist. */
export class NotFoundError extends GagaError {
  override readonly kind = "not_found";
}
/** Data could not be read or written. Trying again may help. */
export class UnavailableError extends GagaError {
  override readonly kind = "unavailable";
}
/** The input does not follow the format. */
export class MalformedError extends GagaError {
  override readonly kind = "malformed";
}
/** A checksum or digest does not match the data. */
export class IntegrityError extends GagaError {
  override readonly kind = "integrity";
}
/** This operation is not possible for this input. */
export class UnsupportedError extends GagaError {
  override readonly kind = "unsupported";
}
/** A configured or built-in limit was reached. */
export class ResourceLimitError extends GagaError {
  override readonly kind = "resource_limit";
}
/** The operation was cancelled. `cause` is the reason given to the signal. */
export class CancelledError extends GagaError {
  override readonly kind = "cancelled";
}
/** The destination exists. Nothing was overwritten. */
export class AlreadyExistsError extends GagaError {
  override readonly kind = "already_exists";
}
/** The source changed while it was being read. Open it again. */
export class SourceChangedError extends GagaError {
  override readonly kind = "source_changed";
}

const classes: Record<ErrorKind, typeof GagaError> = {
  not_found: NotFoundError,
  unavailable: UnavailableError,
  malformed: MalformedError,
  integrity: IntegrityError,
  unsupported: UnsupportedError,
  resource_limit: ResourceLimitError,
  cancelled: CancelledError,
  already_exists: AlreadyExistsError,
  source_changed: SourceChangedError,
  other: GagaError,
};

/** An error as it crosses the language boundary. */
export interface Failure {
  kind: ErrorKind;
  errno: number;
  /** Request number under which the caller's exception was kept. */
  raised: number | undefined;
  detail: string;
  message: string;
}

/** Undo Failure::encode of crates/common/src/errors.rs. */
export function parseFailure(error: unknown): Failure | undefined {
  if (!(error instanceof Error)) return undefined;
  const match = /^gaga:(\w+):(\d+):(\d*):(\w*):([^]*)$/.exec(error.message);
  if (!match) return undefined;
  const [, kind, errno, raised, detail = "", message = ""] = match;
  return {
    kind: kind as ErrorKind,
    errno: Number(errno),
    raised: raised ? Number(raised) : undefined,
    detail,
    message,
  };
}

export function createError(failure: Failure, options?: GagaErrorOptions): GagaError {
  return new classes[failure.kind](failure.message, options);
}
