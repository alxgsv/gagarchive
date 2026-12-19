import { type OperationOptions, run } from "../shared/operation.js";
import {
  Reader as BaseReader,
  type ReadLimits,
  type ReaderState,
  startTransfer,
} from "../shared/reader.js";
import { type ByteSource, type MemorySource, toSource } from "../shared/source.js";
import { limit, size, text } from "../shared/values.js";
import type * as Binding from "./binding.js";
import { backend, call, native } from "./native.js";
import { type PathLike, path } from "./paths.js";

/** A local file, or an archive in memory, or an object that reads ranges. */
export type ArchiveSource = PathLike | MemorySource;

/** A reader of one archive. Create it with openArchive or openIndex. */
export class Reader extends BaseReader {
  /** @internal */
  static create(state: ReaderState): Reader {
    return new Reader(state);
  }

  /**
   * Check the whole index without reading any files. This also works for a
   * detached index, which is then not compared with an archive.
   */
  async verifyIndex(options: OperationOptions = {}): Promise<void> {
    return this.single(options.signal, (reader, session) =>
      (reader as Binding.Reader).verifyIndex(session as Binding.Session),
    );
  }

  /** The same as close(), for `using`. */
  [Symbol.dispose](): void {
    this.close();
  }
}

export interface OpenOptions extends ReadLimits, OperationOptions {}

export interface OpenArchiveOptions extends OpenOptions {
  /** A detached index to use in place of the embedded one. It must match. */
  index?: ArchiveSource | undefined;
}

export function limits(options: ReadLimits): Binding.Limits {
  return {
    maxRootBytes: limit("maxRootBytes", options.maxRootBytes),
    maxOutputBytes: limit("maxOutputBytes", options.maxOutputBytes),
    maxDirectoryBytes: limit("maxDirectoryBytes", options.maxDirectoryBytes),
  };
}

/** Files are read by native code, everything else by JavaScript. */
interface Located {
  source?: ByteSource;
  location: string | bigint;
}

function locate(value: ArchiveSource): Located {
  if (typeof value === "string" || value instanceof URL) {
    if (/^https?:/i.test(String(value))) {
      throw new TypeError("open a URL with fetchSource or with Source.http of gagarchive/app");
    }
    return { location: path("source", value) };
  }
  const source = toSource(value);
  return { source, location: size("size of the source", source.size) };
}

async function open(
  archive: Located | undefined,
  index: Located | undefined,
  options: OpenOptions,
): Promise<Reader> {
  const sources = [archive?.source, index?.source];
  const allowed = limits(options);
  const { operation, transfer } = startTransfer(backend, sources, options.signal);
  try {
    const reader = await run(operation, (session) =>
      native.openReader(
        session as Binding.Session,
        archive?.location,
        index?.location,
        allowed,
      ),
    );
    return Reader.create({ backend, native: reader, sources });
  } finally {
    transfer.close();
  }
}

/** Open an archive, optionally with a detached index. */
export async function openArchive(
  archive: ArchiveSource,
  options: OpenArchiveOptions = {},
): Promise<Reader> {
  const { index } = options;
  return open(locate(archive), index === undefined ? index : locate(index), options);
}

/** Open a detached index to list and look up entries without the archive. */
export async function openIndex(index: ArchiveSource, options: OpenOptions = {}): Promise<Reader> {
  return open(undefined, locate(index), options);
}

/** Throw a MalformedError unless this can be the path of an entry. */
export function checkPath(path: string): void {
  text("path", path);
  call(() => native.checkPath(path));
}
