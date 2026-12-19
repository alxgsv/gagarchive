/**
 * Read Gagarchive archives in a browser.
 *
 * @packageDocumentation
 */
import * as wasm from "../wasm/gaga_wasm.js";
import type { Backend } from "../shared/backend.js";
import { createError } from "../shared/errors.js";
import { type OperationOptions, run } from "../shared/operation.js";
import {
  Reader as BaseReader,
  type ReadLimits,
  type ReaderState,
  startTransfer,
} from "../shared/reader.js";
import { type ByteSource, type MemorySource, toSource } from "../shared/source.js";
import { limit } from "../shared/values.js";

export * from "../shared/index.js";

/** Time in milliseconds after which other work of the page gets its turn. */
const TURN = 10;
let resumed = -TURN;

/**
 * Decoding and promises alone would never let timers, input and rendering run.
 * Timers wait at least 4 ms when they are nested, messages do not.
 */
async function pause(): Promise<void> {
  if (performance.now() - resumed < TURN) return;
  const { port1, port2 } = new MessageChannel();
  await new Promise((resolve) => {
    port1.onmessage = resolve;
    port2.postMessage(null);
  });
  port1.close();
  resumed = performance.now();
}

const backend: Backend = {
  createSession: (notify) => new wasm.Session(notify),
  pause,
  createError,
};

let ready: Promise<unknown> | undefined;

/** The compiled module, its bytes, or where to find them. */
export type ModuleSource = WebAssembly.Module | BufferSource | string | URL | Response;

/**
 * Load the WebAssembly module. Calling this is optional. Pass a location if
 * your bundler does not handle `new URL("...", import.meta.url)`.
 */
export async function initialize(module?: ModuleSource): Promise<void> {
  ready ??= wasm.default({
    module_or_path: module ?? new URL("../wasm/gaga_wasm_bg.wasm", import.meta.url),
  });
  try {
    await ready;
  } catch (error) {
    // Let the caller try again, for example with another location.
    ready = undefined;
    throw error;
  }
}

/** A reader of one archive. Create it with openArchive or openIndex. */
export class Reader extends BaseReader {
  /** @internal */
  static create(state: ReaderState): Reader {
    return new Reader(state);
  }
}

export interface OpenOptions extends ReadLimits, OperationOptions {}

export interface OpenArchiveOptions extends OpenOptions {
  /** A detached index to use in place of the embedded one. It must match. */
  index?: MemorySource | undefined;
}

async function open(
  archive: ByteSource | undefined,
  index: ByteSource | undefined,
  options: OpenOptions,
): Promise<Reader> {
  const sources = [archive, index];
  const limits = [
    limit("maxRootBytes", options.maxRootBytes),
    limit("maxOutputBytes", options.maxOutputBytes),
    limit("maxDirectoryBytes", options.maxDirectoryBytes),
  ] as const;
  await initialize();
  const { operation, transfer } = startTransfer(backend, sources, options.signal);
  const [first, second] = sources.map((source) => source && BigInt(source.size));
  try {
    const native = await run(operation, (session) =>
      wasm.openReader(session as wasm.Session, first, second, ...limits),
    );
    return Reader.create({ backend, native, sources });
  } finally {
    transfer.close();
  }
}

/** Open an archive, optionally with a detached index. */
export async function openArchive(
  archive: MemorySource,
  options: OpenArchiveOptions = {},
): Promise<Reader> {
  const { index } = options;
  return open(toSource(archive), index === undefined ? index : toSource(index), options);
}

/** Open a detached index to list and look up entries without the archive. */
export async function openIndex(index: MemorySource, options: OpenOptions = {}): Promise<Reader> {
  return open(undefined, toSource(index), options);
}
