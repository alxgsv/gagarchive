import { fileURLToPath } from "node:url";
import { text } from "../shared/values.js";

/** A path in the local file system. */
export type PathLike = string | URL;

export function path(name: string, value: PathLike): string {
  if (value instanceof URL) {
    if (value.protocol !== "file:") throw new TypeError(`${name} must be a path or a file: URL`);
    return fileURLToPath(value);
  }
  if (text(name, value) === "") throw new TypeError(`${name} must not be empty`);
  return value;
}

export function optionalPath(name: string, value: PathLike | undefined): string | undefined {
  return value === undefined ? undefined : path(name, value);
}
