/** Choose and load the native module. */
import { createRequire } from "node:module";
import { UnsupportedError, parseFailure } from "../shared/errors.js";
import type { Backend } from "../shared/backend.js";
import { createNodeError } from "./failures.js";
import type * as Binding from "./binding.js";

const require = createRequire(import.meta.url);
const { version } = require("../../package.json") as { version: string };

function platform(): string {
  let musl = false;
  if (process.platform === "linux") {
    const report = process.report.getReport() as { header: { glibcVersionRuntime?: string } };
    musl = !report.header.glibcVersionRuntime;
  }
  return `${process.platform}-${process.arch}${musl ? "-musl" : ""}`;
}

/** Why S3 cannot be used, or nothing when it can. */
let missing: string | undefined;

function loadS3(): typeof Binding | undefined {
  const install = `Run npm install gagarchive-s3@${version}`;
  let found: string;
  try {
    found = (require("gagarchive-s3/package.json") as { version: string }).version;
  } catch {
    missing = `S3 support is not installed. ${install}`;
    return undefined;
  }
  if (found !== version) {
    missing = `gagarchive-s3 ${found} does not match gagarchive ${version}. ${install}`;
    return undefined;
  }
  try {
    const loaded = require(`gagarchive-s3/native/${platform()}.node`) as Partial<typeof Binding>;
    if (loaded.openS3Client) return loaded as typeof Binding;
    missing = "gagarchive-s3 was built without S3 support. Reinstall it";
  } catch {
    missing = `gagarchive-s3 could not be loaded on ${platform()}. Reinstall it for this system`;
  }
  return undefined;
}

function loadBase(): typeof Binding {
  const path = `../../native/${platform()}.node`;
  try {
    return require(path);
  } catch (cause) {
    const message = `gagarchive has no working native module for ${platform()}`;
    throw new UnsupportedError(message, { cause });
  }
}

// The module with S3 contains everything else too. Loading it replaces the
// base module, and a problem with it must not affect local archives.
export const native: typeof Binding = loadS3() ?? loadBase();

/** Explain what to install before any S3 function can be called. */
export function requireS3(): void {
  if (missing !== undefined) throw new UnsupportedError(missing);
}

export const backend: Backend = {
  createSession: (notify) => new native.Session(notify),
  createError: createNodeError,
};

/** Call a native function that returns or throws at once. */
export function call<T>(work: () => T): T {
  try {
    return work();
  } catch (error) {
    const failure = parseFailure(error);
    throw failure ? createNodeError(failure) : error;
  }
}
