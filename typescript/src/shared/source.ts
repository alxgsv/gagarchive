import { UnavailableError } from "./errors.js";
import { size } from "./values.js";

type Awaitable<T> = T | PromiseLike<T>;

export interface SourceOptions {
  /** Aborted when the result is no longer needed. */
  readonly signal: AbortSignal;
}

/**
 * One immutable object with random access. Exceptions thrown here reach the
 * caller of the reader unchanged.
 */
export interface ByteSource {
  readonly size: number | bigint;
  /** Return exactly this range. Several calls can be pending at once. */
  read(offset: bigint, length: number, options: SourceOptions): Awaitable<Uint8Array>;
  /**
   * Optionally return a long range in order, in parts of any size. The reader
   * takes the next part only when it needs one and may stop early.
   */
  stream?(
    offset: bigint,
    length: bigint,
    options: SourceOptions,
  ): Awaitable<AsyncIterable<Uint8Array>>;
}

/** Everything that can be opened without access to files. */
export type MemorySource = Uint8Array | ArrayBuffer | Blob | ByteSource;

function bytesSource(bytes: Uint8Array): ByteSource {
  return {
    size: bytes.byteLength,
    read: (offset, length) => bytes.subarray(Number(offset), Number(offset) + length),
  };
}

function blobSource(blob: Blob): ByteSource {
  return {
    size: blob.size,
    async read(offset, length) {
      const start = Number(offset);
      return new Uint8Array(await blob.slice(start, start + length).arrayBuffer());
    },
  };
}

export function toSource(value: MemorySource): ByteSource {
  if (value instanceof Uint8Array) return bytesSource(value);
  if (value instanceof ArrayBuffer) return bytesSource(new Uint8Array(value));
  if (value instanceof Blob) return blobSource(value);
  if (typeof value?.read !== "function") {
    throw new TypeError("expected bytes, a Blob or an object with size and read()");
  }
  size("size of the source", value.size);
  return value;
}

const incomplete = () => new UnavailableError("read complete range from source");

function checkPart(part: unknown): Uint8Array {
  if (part instanceof Uint8Array) return part;
  throw new TypeError("a source must return Uint8Array");
}

/** One long transfer, divided into the ranges that native code asks for. */
class Sequence {
  #parts: AsyncIterator<Uint8Array>;
  #rest = new Uint8Array();

  constructor(parts: AsyncIterable<Uint8Array>) {
    this.#parts = parts[Symbol.asyncIterator]();
  }

  async read(length: number): Promise<Uint8Array> {
    if (this.#rest.length >= length) return this.#take(length);
    const result = new Uint8Array(length);
    let filled = 0;
    while (filled < length) {
      if (this.#rest.length === 0) {
        const { done, value } = await this.#parts.next();
        if (done) throw incomplete();
        this.#rest = checkPart(value) as Uint8Array<ArrayBuffer>;
      }
      const part = this.#take(Math.min(length - filled, this.#rest.length));
      result.set(part, filled);
      filled += part.length;
    }
    return result;
  }

  #take(length: number): Uint8Array {
    const part = this.#rest.subarray(0, length);
    this.#rest = this.#rest.subarray(length);
    return part;
  }

  close(): void {
    // A failed or finished transfer has nobody left to report to.
    void Promise.resolve(this.#parts.return?.()).catch(() => {});
  }
}

interface Region {
  target: number;
  end: bigint;
  start: bigint;
  open?: { sequence: Sequence; position: bigint };
}

interface Range {
  target: number;
  offset: bigint;
  length: number;
}

/** Serve the reads of one operation with as few requests as possible. */
export class Transfer {
  readonly #sources: readonly (ByteSource | undefined)[];
  #regions: Region[] = [];
  #last: (Range & { data: Uint8Array }) | undefined;

  constructor(sources: readonly (ByteSource | undefined)[]) {
    this.#sources = sources;
  }

  /** Announce a range that will be read in order, starting anywhere in it. */
  expect(target: number, start: bigint, end: bigint): void {
    if (start < end && this.#sources[target]?.stream) {
      this.#regions.push({ target, start, end });
    }
  }

  async read(range: Range, signal: AbortSignal): Promise<Uint8Array> {
    const { target, offset, length } = range;
    const last = this.#last;
    if (last?.target === target && last.offset === offset && last.length === length) {
      return last.data;
    }
    const end = offset + BigInt(length);
    const region = this.#regions.find(
      (r) =>
        r.target === target &&
        end <= r.end &&
        (r.open ? r.open.position === offset : r.start <= offset),
    );
    if (region) return this.#sequential(region, offset, length, signal);
    const data = checkPart(await this.#sources[target]!.read(offset, length, { signal }));
    if (data.length !== length) throw incomplete();
    // A lookup reads the same index page again when the content follows.
    this.#last = { ...range, data };
    return data;
  }

  async #sequential(
    region: Region,
    offset: bigint,
    length: number,
    signal: AbortSignal,
  ): Promise<Uint8Array> {
    if (!region.open) {
      const source = this.#sources[region.target]!;
      const parts = await source.stream!(offset, region.end - offset, { signal });
      region.open = { sequence: new Sequence(parts), position: offset };
    }
    const data = await region.open.sequence.read(length);
    region.open.position += BigInt(length);
    if (region.open.position === region.end) this.#close(region);
    return data;
  }

  #close(region: Region): void {
    this.#regions = this.#regions.filter((other) => other !== region);
    region.open?.sequence.close();
  }

  close(): void {
    for (const region of this.#regions) this.#close(region);
    this.#last = undefined;
  }
}
