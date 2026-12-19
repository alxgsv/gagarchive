/**
 * Behavior that Node.js and browsers share. The same cases run against the
 * native module, and against WebAssembly in Node.js and in a real browser.
 */
import type * as Package from "gagarchive-browser";
import type { ByteSource, Entry, MemorySource, Reader } from "gagarchive-browser";
import { collect, concat, drain, equal, fromHex, ok, rejects } from "./check.ts";

export type Api = Pick<
  typeof Package,
  Exclude<keyof typeof Package, "Reader" | "initialize" | "openArchive" | "openIndex">
> & {
  openArchive(
    archive: MemorySource,
    options?: Package.OpenArchiveOptions,
  ): Promise<Reader>;
  openIndex(index: MemorySource, options?: Package.OpenOptions): Promise<Reader>;
};

interface Item {
  path_hex: string;
  kind: number;
  codec: number;
  mode: number;
  mtime_ns: string | number;
  data_offset: number;
  stored_size: number;
  original_size: number;
  content_digest: string;
  data_hex: string | null;
}

interface Valid {
  archive_id: string;
  archive_size: number;
  index_size: number;
  entries: Item[];
  subtrees?: Record<string, string[]>;
  absent?: string[];
}

interface Manifest {
  version: number;
  valid: Record<string, Valid>;
  invalid: Record<string, unknown>;
  reject_pairs: [string, string][];
  reject_lookup: { archive: string; path: string };
  oversized_root: { index_size: string; footer_hex: string };
}

export interface Context {
  api: Api;
  /**
   * Read a file of tests/vectors, or "large.gga", which has 3 MB of stored
   * noise, or "zeros.gga", which has 256 MiB in one compressed block.
   */
  load(name: string): Promise<Uint8Array>;
  manifest: Manifest;
}

const decoder = new TextDecoder("utf-8", { ignoreBOM: true, fatal: true });

function expected(item: Item): Entry {
  const time = BigInt(item.mtime_ns);
  return {
    path: decoder.decode(fromHex(item.path_hex)),
    kind: item.kind ? "directory" : "file",
    codec: item.codec ? "zstd" : "store",
    mode: item.mode === 0xffff ? null : item.mode,
    mtimeNs: time === -(2n ** 63n) ? null : time,
    dataOffset: BigInt(item.data_offset),
    storedSize: BigInt(item.stored_size),
    originalSize: BigInt(item.original_size),
    contentDigest: fromHex(item.content_digest),
  };
}

/** A source that also counts its requests and can be told to fail. */
class Recorder implements ByteSource {
  readonly size: bigint;
  readonly bytes: Uint8Array;
  readonly requests: [string, bigint, bigint][] = [];
  failure: unknown;
  before: (() => unknown) | undefined;
  stopped = 0;

  constructor(bytes: Uint8Array) {
    this.bytes = bytes;
    this.size = BigInt(bytes.length);
  }

  async read(offset: bigint, length: number): Promise<Uint8Array> {
    this.requests.push(["read", offset, BigInt(length)]);
    await this.before?.();
    if (this.failure) throw this.failure;
    return this.bytes.slice(Number(offset), Number(offset) + length);
  }
}

class Streaming extends Recorder {
  async *stream(offset: bigint, length: bigint): AsyncGenerator<Uint8Array, void, void> {
    this.requests.push(["stream", offset, length]);
    try {
      // Parts that match neither blocks nor pages.
      for (let i = Number(offset); i < Number(offset + length); i += 1000) {
        await this.before?.();
        if (this.failure) throw this.failure;
        yield this.bytes.slice(i, Math.min(i + 1000, Number(offset + length)));
      }
    } finally {
      this.stopped += 1;
    }
  }
}

const sources: Record<string, (bytes: Uint8Array) => MemorySource> = {
  bytes: (bytes) => bytes,
  buffer: (bytes) => bytes.slice().buffer as ArrayBuffer,
  blob: (bytes) => new Blob([bytes.slice() as Uint8Array<ArrayBuffer>]),
  custom: (bytes) => new Recorder(bytes),
  streaming: (bytes) => new Streaming(bytes),
};

async function checkReader(context: Context, reader: Reader, test: Valid): Promise<void> {
  const { api } = context;
  equal(reader.info, {
    archiveId: test.archive_id,
    archiveSize: BigInt(test.archive_size),
    indexSize: BigInt(test.index_size),
    entryCount: BigInt(test.entries.length),
    pageCount: reader.info.pageCount,
  });
  const entries = await collect(reader.entries("", { batchSize: 2 }));
  equal(entries, test.entries.map(expected));
  equal(await collect(reader.entries()), entries);
  equal((await collect(reader.entryBatches("", { batchSize: 1 }))).flat(), entries);
  for (const [i, entry] of entries.entries()) {
    equal(await reader.lookup(entry.path), entry);
    const data = test.entries[i]!.data_hex;
    if (reader.pairing === "unchecked" || data === null) {
      const wrong = data === null ? api.UnsupportedError : api.UnavailableError;
      await rejects(() => reader.read(entry.path), wrong);
      await rejects(async () => drain(await reader.stream(entry.path)), wrong);
      continue;
    }
    equal(await reader.read(entry.path), fromHex(data));
    equal(await drain(await reader.stream(entry.path)), fromHex(data));
  }
  for (const [directory, paths] of Object.entries(test.subtrees ?? {})) {
    equal((await collect(reader.entries(directory))).map((entry) => entry.path), paths);
  }
  for (const path of test.absent ?? []) {
    equal((await rejects(() => reader.lookup(path), api.NotFoundError)).kind, "not_found");
  }
  if (reader.pairing === "unchecked") await rejects(() => reader.verify(), api.UnavailableError);
  else await reader.verify();
}

export const cases: Record<string, (context: Context) => Promise<void>> = {
  async "reads every valid vector from every kind of source"(context) {
    const { api, load, manifest } = context;
    equal(manifest.version, 1);
    equal(Object.keys(manifest.valid).length, 9);
    for (const [name, test] of Object.entries(manifest.valid)) {
      const [archive, index] = [await load(`${name}.gga`), await load(`${name}.ggi`)];
      for (const [kind, make] of Object.entries(sources)) {
        const readers = {
          embedded: await api.openArchive(make(archive)),
          matched: await api.openArchive(make(archive), { index: make(index) }),
          unchecked: await api.openIndex(make(index)),
        };
        for (const [pairing, reader] of Object.entries(readers)) {
          try {
            equal(reader.pairing, pairing);
            await checkReader(context, reader, test);
          } catch (error) {
            throw new Error(`${name} ${kind} ${pairing}`, { cause: error });
          }
          reader.close();
        }
      }
    }
  },

  async "rejects every invalid vector"({ api, load, manifest }) {
    const integrity = ["uuid", "content", "page", "root", "footer", "checksum"];
    equal(Object.keys(manifest.invalid).length, 21);
    for (const name of Object.keys(manifest.invalid)) {
      const bytes = await load(`invalid/${name}.gga`);
      const wrong = integrity.includes(name) ? api.IntegrityError : api.MalformedError;
      for (const make of Object.values(sources)) {
        const verify = async () => (await api.openArchive(make(bytes))).verify();
        const error = await rejects(verify, wrong, name);
        ok(error instanceof api.GagaError);
        ok(!error.message.includes("gaga:"), "the encoding of errors must not leak");
      }
    }
    for (const [archive, index] of manifest.reject_pairs) {
      const wrong = /uuid|footer/.test(archive) ? api.IntegrityError : api.MalformedError;
      const options = { index: await load(index) };
      await rejects(async () => api.openArchive(await load(archive), options), wrong);
    }
    const { archive, path } = manifest.reject_lookup;
    const reader = await api.openArchive(await load(archive));
    await rejects(() => reader.lookup(path), api.MalformedError);
  },

  async "keeps offsets beyond 2^53 exact and reads only the footer of a huge index"(context) {
    const { api, manifest } = context;
    const size = BigInt(manifest.oversized_root.index_size);
    equal(size, 2n ** 61n + 136n);
    const requests: [bigint, number][] = [];
    const read = (offset: bigint, length: number) => {
      requests.push([offset, length]);
      return fromHex(manifest.oversized_root.footer_hex);
    };
    await rejects(() => api.openIndex({ size, read }), api.MalformedError);
    equal(requests, [[size - 64n, 64]]);
    const rounded = { size: Number(size), read };
    await rejects(() => api.openIndex(rounded), TypeError);
  },

  async "orders paths by UTF-8 bytes and keeps U+FEFF"({ api, load }) {
    const reader = await api.openArchive(await load("unicode.gga"));
    const paths = (await collect(reader.entries())).map((entry) => entry.path);
    equal([...paths].reverse().sort(api.comparePaths), paths);
    ok(JSON.stringify([...paths].sort()) !== JSON.stringify(paths), "the order must differ");
    const bom = await api.openArchive(await load("bom.gga"));
    const names = (await collect(bom.entries())).map((entry) => entry.path);
    ok(names.includes("\ufeffa"));
    equal((await bom.lookup("\ufeffa")).path, "\ufeffa");
    // A lone surrogate would otherwise find the entry of U+FFFD.
    for (const path of ["\ud800", "a\udc00"]) await rejects(() => bom.lookup(path), TypeError);
  },

  async "keeps nanoseconds that a number cannot represent"({ api, load }) {
    const reader = await api.openArchive(await load("large.gga"));
    const time = 1_700_000_000_123_456_789n;
    ok(BigInt(Number(time)) !== time);
    equal((await reader.lookup("large")).mtimeNs, time);
    for await (const { mtimeNs } of reader.entries()) equal(mtimeNs, time);
  },

  async "reads known files with few requests"({ api, load }) {
    const bytes = await load("large.gga");
    for (const Source of [Recorder, Streaming]) {
      const source = new Source(bytes);
      const reader = await api.openArchive(source);
      const entry = await reader.lookup("large");
      source.requests.length = 0;
      await reader.read("large");
      const [page, ...content] = source.requests;
      ok(page![1] >= entry.dataOffset + entry.storedSize, "the first request is an index page");
      const total = content.reduce((sum, [, , length]) => sum + length, 0n);
      equal(total, entry.storedSize, "each byte is requested once");
      const blocks = Math.ceil(Number(entry.storedSize) / 65536);
      equal(content.length, Source === Streaming ? 1 : blocks);
      equal(source.stopped, Source === Streaming ? 1 : 0);
    }
  },

  async "withholds the end of a file until its digest matches"({ api, load }) {
    const bytes = await load("large.gga");
    const good = await api.openArchive(bytes);
    const { dataOffset, storedSize } = await good.lookup("large");
    const content = bytes.slice(Number(dataOffset), Number(dataOffset + storedSize));
    equal(await drain(await good.stream("large")), content);

    const broken = bytes.slice();
    broken[Number(dataOffset + storedSize) - 1]! ^= 1;
    const reader = await api.openArchive(broken);
    await rejects(() => reader.read("large"), api.IntegrityError);
    await rejects(() => reader.verify(), api.IntegrityError);
    const stream = (await reader.stream("large")).getReader();
    const parts: Uint8Array[] = [];
    const error = await rejects(async () => {
      for (;;) {
        const { done, value } = await stream.read();
        if (done) return "the end";
        parts.push(value);
      }
    }, api.IntegrityError);
    equal(error.kind, "integrity");
    const received = concat(parts);
    ok(received.length > 0 && received.length < content.length, "nobody holds a complete file");
    equal(received, content.slice(0, received.length));
    // A caller that carries on cannot mistake the failure for the end.
    for (let i = 0; i < 2; i++) await rejects(() => stream.read(), api.IntegrityError);
  },

  async "reads a stream only as fast as it is consumed"({ api, load }) {
    const source = new Recorder(await load("large.gga"));
    const reader = await api.openArchive(source);
    const stream = (await reader.stream("large")).getReader();
    await stream.read();
    await new Promise((resolve) => setTimeout(resolve, 50));
    const { length } = source.requests;
    ok(length < 20, `${length} requests for one part`);
    await stream.cancel();
    await new Promise((resolve) => setTimeout(resolve, 20));
    ok(source.requests.length <= length + 1, "a cancelled stream must stop");
    equal(await stream.read(), { done: true, value: undefined });
  },

  async "passes exceptions of a source through unchanged"({ api, load }) {
    const failure = new Error("from the caller");
    for (const Source of [Recorder, Streaming]) {
      const source = new Source(await load("large.gga"));
      const reader = await api.openArchive(source);
      source.failure = failure;
      const uses = [
        () => reader.lookup("large"),
        () => reader.read("large"),
        () => reader.stream("large"),
        () => collect(reader.entries()),
        () => reader.verify(),
      ];
      for (const use of uses) ok((await rejects(use, Error)) === failure);
      source.failure = undefined;
      await rejects(() => reader.lookup("missing"), api.NotFoundError);
      const stream = await reader.stream("large");
      source.failure = failure;
      ok((await rejects(() => drain(stream), Error)) === failure);
    }
  },

  async "rejects sources that do not keep their contract"({ api, load }) {
    const bytes = await load("single.gga");
    const size = bytes.length;
    const slice = (offset: bigint, length: number) =>
      bytes.slice(Number(offset), Number(offset) + length);
    let armed = false;
    const short = { size, read: (o: bigint, n: number) => slice(o, armed ? n - 1 : n) };
    const empty = { size, read: (o: bigint, n: number) => slice(o, armed ? 0 : n) };
    const extra = (bytes: Uint8Array) => (armed ? concat([bytes, new Uint8Array(1)]) : bytes);
    const long = { size, read: (o: bigint, n: number) => extra(slice(o, n)) };
    for (const source of [short, empty, long]) {
      armed = false;
      const reader = await api.openArchive(source);
      armed = true;
      await rejects(() => reader.verify(), api.UnavailableError);
    }
    const text = { size, read: () => "text" } as unknown as ByteSource;
    await rejects(() => api.openArchive(text), TypeError);
    for (const value of [undefined, null, 5, {}, { size }, { size: -1, read() {} }]) {
      const open = () => api.openArchive(value as unknown as ByteSource);
      const error = await rejects(open, Error);
      ok(error instanceof TypeError || error instanceof RangeError);
    }
    await rejects(() => api.openArchive(new Uint8Array(10)), api.MalformedError);
    const limited = { maxRootBytes: 1 };
    await rejects(() => api.openArchive(bytes, limited), api.ResourceLimitError);
    const output = await api.openArchive(bytes, { maxOutputBytes: 0n });
    await rejects(() => output.read("a"), api.ResourceLimitError);
    // What an untrusted index claims must not be reserved before the check.
    const large = await api.openArchive(await load("large.gga"), { maxOutputBytes: 1000 });
    const reserved: number[] = [];
    const original = globalThis.Uint8Array;
    globalThis.Uint8Array = new Proxy(original, {
      construct(target, args, self) {
        if (typeof args[0] === "number") reserved.push(args[0]);
        return Reflect.construct(target, args, self);
      },
    });
    try {
      await rejects(() => large.read("large"), api.ResourceLimitError);
    } finally {
      globalThis.Uint8Array = original;
    }
    ok(reserved.every((length) => length < 1_000_000), `reserved ${Math.max(...reserved)} bytes`);
    await rejects(() => api.openArchive(bytes, { maxOutputBytes: 0.5 }), TypeError);
  },

  async "stops promptly when a signal is aborted"({ api, load }) {
    const bytes = await load("large.gga");
    const reason = { why: "test" };
    const source = new Recorder(bytes);
    const reader = await api.openArchive(source);
    const uses = {
      lookup: (signal: AbortSignal) => reader.lookup("large", { signal }),
      read: (signal: AbortSignal) => reader.read("large", { signal }),
      stream: async (signal: AbortSignal) => drain(await reader.stream("large", { signal })),
      entries: (signal: AbortSignal) => collect(reader.entries("", { signal })),
      verify: (signal: AbortSignal) => reader.verify({ signal }),
      open: (signal: AbortSignal) => api.openArchive(source, { signal }),
    };
    for (const [name, use] of Object.entries(uses)) {
      source.requests.length = 0;
      const early = await rejects(() => use(AbortSignal.abort(reason)), api.CancelledError, name);
      ok(early.cause === reason);
      equal(source.requests, [], "an aborted signal must prevent all requests");

      // Cancel while the source never answers.
      const controller = new AbortController();
      source.before = () => {
        setTimeout(() => controller.abort(reason));
        return new Promise(() => {});
      };
      const late = await rejects(() => use(controller.signal), api.CancelledError, name);
      ok(late.cause === reason);
      source.before = undefined;
    }
    // The signal of one operation does not affect others.
    await reader.verify();

    const controller = new AbortController();
    const stream = (await reader.stream("large", { signal: controller.signal })).getReader();
    await stream.read();
    controller.abort(reason);
    const error = await rejects(() => stream.read(), api.CancelledError);
    ok(error.cause === reason);
    const wrong = { signal: {} as AbortSignal };
    await rejects(() => reader.lookup("large", wrong), TypeError);
  },

  async "stops inside one compressed block"({ api, load }) {
    const reader = await api.openArchive(await load("zeros.gga"));
    const { storedSize, originalSize } = await reader.lookup("zeros");
    ok(storedSize < 1n << 16n && originalSize === 1n << 28n, "one read must return everything");
    let started = performance.now();
    await reader.verify();
    const complete = performance.now() - started;
    const uses = {
      verify: (signal: AbortSignal) => reader.verify({ signal }),
      read: (signal: AbortSignal) => reader.read("zeros", { signal }),
      stream: async (signal: AbortSignal) => drain(await reader.stream("zeros", { signal })),
    };
    for (const [name, use] of Object.entries(uses)) {
      const controller = new AbortController();
      started = performance.now();
      // In a browser this timer needs the thread that decodes.
      setTimeout(() => controller.abort());
      await rejects(() => use(controller.signal), api.CancelledError, name);
      const elapsed = performance.now() - started;
      ok(elapsed < complete / 2, `${name} took ${elapsed} ms of ${complete} ms`);
    }
  },

  async "delivers entries that precede a damaged page"({ api, load }) {
    const bytes = (await load("multipage.gga")).slice();
    const all = await collect((await api.openArchive(bytes)).entries());
    // The last record of the last page ends just before the root.
    const root = [...bytes.keys()].findLast((i) => {
      return String.fromCharCode(...bytes.subarray(i, i + 8)) === "GAGROOT\0";
    })!;
    bytes[root - 1]! ^= 1;
    const reader = await api.openArchive(bytes);
    const received: Entry[] = [];
    await rejects(async () => {
      for await (const entry of reader.entries()) received.push(entry);
    }, api.IntegrityError);
    ok(received.length > 0 && received.length < all.length);
    equal(received, all.slice(0, received.length));
  },

  async "runs many operations of one reader at the same time"({ api, load }) {
    const source = new Streaming(await load("multipage.gga"));
    const reader = await api.openArchive(source);
    const entries = await collect(reader.entries());
    const listing = reader.entries("", { batchSize: 1 });
    const first = await listing.next();
    await Promise.all(
      Array.from({ length: 20 }, async () => {
        equal(await collect(reader.entries("", { batchSize: 3 })), entries);
        for (const entry of entries) equal(await reader.lookup(entry.path), entry);
        await reader.verify();
      }),
    );
    // A listing keeps its place and its sources, even after close().
    reader.close();
    ok(reader.closed);
    equal([first.value as Entry, ...(await collect(listing))], entries);
    for (const use of [() => reader.lookup("a"), () => reader.verify(), () => reader.read("a")]) {
      ok(/closed/.test((await rejects(use, Error)).message));
    }
    equal(reader.info.entryCount, BigInt(entries.length));
  },

  async "rejects a source that uses its own reader"({ api, load }) {
    const bytes = await load("single.gga");
    let reader: Reader | undefined;
    const source: ByteSource = {
      size: bytes.length,
      read(offset, length) {
        const result = bytes.slice(Number(offset), Number(offset) + length);
        return reader ? reader.verify().then(() => result) : result;
      },
    };
    reader = await api.openArchive(source);
    const error = await rejects(() => reader!.verify(), Error);
    ok(/must not use the reader/.test(error.message));
  },

  async "leaves no work behind when a listing is abandoned"({ api, load }) {
    const source = new Streaming(await load("multipage.gga"));
    const reader = await api.openArchive(source);
    for await (const entry of reader.entries("", { batchSize: 1 })) {
      ok(entry.path);
      break;
    }
    const { length } = source.requests;
    await new Promise((resolve) => setTimeout(resolve, 20));
    equal(source.requests.length, length);
    equal(source.stopped, 1);
    await rejects(() => reader.entries("", { batchSize: 0 }), RangeError);
  },
};
