import {
  type Failure,
  type GagaError,
  type GagaErrorOptions,
  UnavailableError,
  createError,
} from "../shared/errors.js";
import { getSystemErrorName } from "node:util";

/** No AWS region is configured. */
export class MissingRegionError extends UnavailableError {}
/** AWS credentials are missing or invalid. */
export class CredentialsError extends UnavailableError {}
/** Temporary AWS credentials have expired. Create a new client with fresh ones. */
export class ExpiredSessionError extends UnavailableError {}
/** AWS denied the request. */
export class AccessDeniedError extends UnavailableError {}
/** The object is archived. Request a temporary copy with S3Client.restore first. */
export class RestoreRequiredError extends UnavailableError {}

const aws: Record<string, typeof UnavailableError> = {
  missing_region: MissingRegionError,
  credentials: CredentialsError,
  expired_session: ExpiredSessionError,
  access_denied: AccessDeniedError,
  restore_required: RestoreRequiredError,
};

export function createNodeError(failure: Failure): GagaError {
  const { detail, errno, message } = failure;
  const options: GagaErrorOptions = {
    code: errno === 0 ? undefined : getSystemErrorName(-errno),
  };
  const special = aws[detail];
  if (special) return new special(message, options);
  if (detail !== "") options.reason = detail;
  return createError(failure, options);
}
