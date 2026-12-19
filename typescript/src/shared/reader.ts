import type { Backend, NativeReader, NativeSession, Pull } from "./backend.js";
import { ResourceLimitError, UnsupportedError } from "./errors.js";
import { Operation, type OperationOptions, cancelled, run } from "./operation.js";
import { type ByteSource, Transfer } from "./source.js";
import {
  type ArchiveInfo,
  type Entry,
  count,
  decodeEntries,
  decodeEntry,
  decodeInfo,
  text,
} from "./values.js";

/** How far an index and an archive have been compared so far. */
export type Pairing = "embedded" | "matched" | "unchecked";

export interface ReadLimits {
  /** Largest index root to load. Default 64 MiB. */
  maxRootBytes?: number | bigint | undefined;
  /** Decoded bytes per read or verification. Default 16 TiB. */
  maxOutputBytes?: number | bigint | undefined;
  /** Directory names held during verification. Default 64 MiB. */
  maxDirectoryBytes?: number | bigint | undefined;
}

export interface ListOptions extends OperationOptions {
  /** Entries to fetch at once. Default 1000. */
  batchSize?: number | undefined;
}

const ARCHIVE = 0;
const INDEX = 1;
/** Not a source. WebAssembly asks only for a pause. */
const PAUSE = 2 ** 32 - 1;
const HEADER = 32n;
const FOOTER = 64n;

/** Internal state. Create readers with openArchive or openIndex. */
export interface ReaderState {
  backend: Backend;
  native: NativeReader;
  /** The archive, then the detached index. Files are read by native code. */
  sources: readonly (ByteSource | undefined)[];
}

/** Start an operation whose reads are answered by these sources. */
export function startTransfer(
  backend: Backend,
  sources: readonly (ByteSource | undefined)[],
  signal: AbortSignal | undefined,
  guard?: (read: () => Promise<Uint8Array>) => Promise<Uint8Array>,
): { operation: Operation; transfer: Transfer } {
  const transfer = new Transfer(sources);
  const operation = new Operation(backend, signal, async (request, signal) => {
    await backend.pause?.();
    if (request.target === PAUSE || signal.aborted) return null;
    const read = () => transfer.read(request, signal);
    return guard ? guard(read) : read();
  });
  return { operation, transfer };
}

/**
 * A reader of one archive. Any number of operations can run at the same time,
 * and each of them can be cancelled separately.
 */
export class Reader {
  readonly info: ArchiveInfo;
  readonly pairing: Pairing;
  readonly #backend: Backend;
  readonly #sources: readonly (ByteSource | undefined)[];
  #native: NativeReader | undefined;
  #reading = false;

  protected constructor({ backend, native, sources }: ReaderState) {
    this.#backend = backend;
    this.#native = native;
    this.#sources = sources;
    this.info = decodeInfo(native.id(), native.info());
    this.pairing = native.pairing() as Pairing;
  }

  /** Whether close() was called. */
  get closed(): boolean {
    return this.#native === undefined;
  }

  /** Reject new operations. Running ones keep the sources until they end. */
  close(): void {
    this.#native = undefined;
  }

  /** @internal */
  protected start(signal: AbortSignal | undefined) {
    const native = this.#native;
    if (!native) throw new Error("the reader is closed");
    // Its own source would wait for this reader forever.
    if (this.#reading) throw new Error("a source must not use the reader that reads it");
    const started = startTransfer(this.#backend, this.#sources, signal, (read) => {
      this.#reading = true;
      try {
        return read();
      } finally {
        this.#reading = false;
      }
    });
    return { native, ...started };
  }

  /** @internal */
  protected async single<T>(
    signal: AbortSignal | undefined,
    work: (native: NativeReader, session: NativeSession, transfer: Transfer) => Promise<T>,
  ): Promise<T> {
    const { native, operation, transfer } = this.start(signal);
    try {
      return await run(operation, (session) => work(native, session, transfer));
    } finally {
      transfer.close();
    }
  }

  /** Find one entry. At most one index page is read. */
  async lookup(path: string, options: OperationOptions = {}): Promise<Entry> {
    text("path", path);
    return this.single(options.signal, async (native, session) =>
      decodeEntry(await native.lookup(session, path)),
    );
  }

  /**
   * List everything below a directory in the byte order of the paths. Entries
   * that precede an error are delivered before it is thrown.
   */
  entries(directory = "", options: ListOptions = {}): AsyncGenerator<Entry, void, void> {
    return flatten(this.entryBatches(directory, options), options.signal);
  }

  /** The same listing in arrays, which takes less time for large archives. */
  entryBatches(directory = "", options: ListOptions = {}): AsyncGenerator<Entry[], void, void> {
    text("directory", directory);
    const size = count("batchSize", options.batchSize ?? 1000, 1, 1 << 20);
    return this.#list(directory, size, options.signal);
  }

  async *#list(
    directory: string,
    size: number,
    signal: AbortSignal | undefined,
  ): AsyncGenerator<Entry[], void, void> {
    const { native, operation, transfer } = this.start(signal);
    const { archiveSize, indexSize } = this.info;
    if (directory === "") {
      // A complete listing reads all pages in order. Use one transfer.
      const detached = this.pairing !== "embedded";
      const base = detached ? 0n : archiveSize - indexSize;
      transfer.expect(detached ? INDEX : ARCHIVE, base, base + indexSize - FOOTER);
    }
    const pull = native.entries(operation.session, directory, size);
    const batches = new Results(operation, transfer, pull, decodeEntries);
    try {
      for (let batch; (batch = await batches.next()); ) yield batch;
    } finally {
      await batches.close();
    }
  }

  /**
   * Read a whole file into memory. It is returned only after its digest has
   * been checked.
   */
  async read(path: string, options: OperationOptions = {}): Promise<Uint8Array> {
    const { entry, blocks } = await this.#content(path, options);
    try {
      // The limits are checked before the first block is decoded. Do not
      // reserve what an untrusted index claims before that.
      let block = await blocks.next();
      const data = allocate(block ? entry.originalSize : 0n);
      let length = 0;
      for (; block; block = await blocks.next()) {
        data.set(block, length);
        length += block.length;
      }
      return data;
    } finally {
      await blocks.close();
    }
  }

  /**
   * Stream a file. Data is decoded only as fast as it is read. The bytes are
   * provisional until the end: the last part is withheld until the digest has
   * been checked, and a mismatch makes the stream fail instead.
   */
  async stream(path: string, options: OperationOptions = {}): Promise<ReadableStream<Uint8Array>> {
    const { blocks } = await this.#content(path, options);
    const { operation } = blocks;
    return new ReadableStream<Uint8Array>(
      {
        start(controller) {
          const { signal } = operation;
          const stop = () => {
            controller.error(signal.reason);
            void blocks.close();
          };
          if (signal.aborted) stop();
          else signal.addEventListener("abort", stop);
        },
        async pull(controller) {
          const block = await blocks.next();
          if (block) controller.enqueue(block);
          else if (!operation.signal.aborted) controller.close();
        },
        cancel: () => blocks.close(),
      },
      { highWaterMark: 0 },
    );
  }

  /** Look up a file first, so that a wrong path is reported at once. */
  async #content(path: string, options: OperationOptions) {
    text("path", path);
    const { native, operation, transfer } = this.start(options.signal);
    const { session } = operation;
    try {
      const entry = decodeEntry(await operation.step(() => native.lookup(session, path)));
      if (entry.kind === "directory") throw new UnsupportedError("read directory as file");
      transfer.expect(ARCHIVE, entry.dataOffset, entry.dataOffset + entry.storedSize);
      const pull = native.stream(session, path);
      return { entry, blocks: new Results(operation, transfer, pull, (block) => block) };
    } catch (error) {
      transfer.close();
      operation.finish();
      throw error;
    }
  }

  /**
   * Check every byte: the whole index, the digests of all files, and the
   * detached index against the archive when there is one.
   */
  async verify(options: OperationOptions = {}): Promise<void> {
    const { archiveSize, indexSize } = this.info;
    const data = archiveSize - indexSize;
    return this.single(options.signal, (native, session, transfer) => {
      if (this.pairing === "matched") {
        transfer.expect(ARCHIVE, data, archiveSize);
        transfer.expect(INDEX, 0n, indexSize);
      }
      transfer.expect(ARCHIVE, HEADER, data);
      return native.verify(session);
    });
  }
}

function allocate(size: bigint): Uint8Array {
  try {
    return new Uint8Array(Number(size));
  } catch (error) {
    throw new ResourceLimitError("the file does not fit into memory", { cause: error });
  }
}

/** Deliver batches item by item. A cancelled listing stops between two items. */
export async function* flatten<T>(
  batches: AsyncIterable<T[]>,
  signal: AbortSignal | undefined,
): AsyncGenerator<T, void, void> {
  for await (const batch of batches) {
    for (const item of batch) {
      if (signal?.aborted) throw cancelled(signal);
      yield item;
    }
  }
}

/** Results of one operation, taken one by one. */
export class Results<T, R> {
  readonly operation: Operation;
  readonly #transfer: Transfer;
  readonly #decode: (value: T) => R;
  #pull: Pull<T> | undefined;
  #pending: Promise<unknown> = Promise.resolve();

  constructor(operation: Operation, transfer: Transfer, pull: Pull<T>, decode: (value: T) => R) {
    this.operation = operation;
    this.#transfer = transfer;
    this.#pull = pull;
    this.#decode = decode;
    // A producer can be waiting for somebody to take its last result.
    const stop = () => this.#pull?.close?.();
    operation.signal.addEventListener("abort", stop, { once: true });
  }

  /** Undefined is the verified end. A failure closes the operation. */
  async next(): Promise<R | undefined> {
    const pull = this.#pull;
    if (!pull) return undefined;
    const pending = this.operation.step(() => pull.next());
    this.#pending = pending.catch(() => {});
    try {
      const value = await pending;
      if (value !== null && value !== undefined) return this.#decode(value);
    } catch (error) {
      await this.close();
      throw error;
    }
    this.#release();
    return undefined;
  }

  /** Stop before the end. Memory is released once native code has stopped. */
  async close(): Promise<void> {
    if (!this.#pull) return;
    this.operation.cancel();
    this.#pull.close?.();
    await this.#pending;
    this.#release();
  }

  #release(): void {
    this.operation.finish();
    this.#transfer.close();
    this.#pull?.close?.();
    this.#pull?.free?.();
    this.#pull = undefined;
  }
}
