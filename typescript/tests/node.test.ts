/** Files, writing and the event loop, which only the Node.js package has. */
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { EventEmitter, getEventListeners } from "node:events";
import { createWriteStream, existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Readable, Writable } from "node:stream";
import { describe, test } from "node:test";
import { setImmediate, setTimeout } from "node:timers/promises";
import { pathToFileURL } from "node:url";
import { Worker } from "node:worker_threads";
import * as ga from "gagarchive";
import { fromHex } from "./suite/check.ts";
import {
  checkInRust,
  interop,
  load,
  manifest,
  noise,
  root,
  script,
  temporary,
  vectors,
  watchEventLoop,
} from "./support.ts";

async function collect<T>(items: AsyncIterable<T>): Promise<T[]> {
  const result = [];
  for await (const item of items) result.push(item);
  return result;
}

function memory(): { parts: Uint8Array[]; output: ga.Output; bytes: () => Uint8Array } {
  const parts: Uint8Array[] = [];
  return {
    parts,
    output: (bytes) => void parts.push(bytes),
    bytes: () => new Uint8Array(Buffer.concat(parts)),
  };
}

describe("reading", () => {
  test("files are read by native code", async () => {
    for (const name of Object.keys(manifest.valid)) {
      const [archive, index] = [join(vectors, `${name}.gga`), join(vectors, `${name}.ggi`)];
      const embedded = await ga.openArchive(archive);
      const matched = await ga.openArchive(pathToFileURL(archive), { index });
      const detached = await ga.openIndex(index);
      assert.deepEqual(
        [embedded.pairing, matched.pairing, detached.pairing],
        ["embedded", "matched", "unchecked"],
      );
      const entries = await collect(embedded.entries());
      for (const reader of [matched, detached]) {
        assert.deepEqual(await collect(reader.entries()), entries);
        await reader.verifyIndex();
      }
      for (const [i, { path, kind }] of entries.entries()) {
        if (kind === "directory") continue;
        const expected = Buffer.from(manifest.valid[name]!.entries[i]!.data_hex!, "hex");
        assert.deepEqual(Buffer.from(await matched.read(path)), expected);
      }
      await embedded.verify();
      await matched.verify();
    }
    for (const name of Object.keys(manifest.invalid)) {
      const path = join(vectors, `invalid/${name}.gga`);
      await assert.rejects(async () => (await ga.openArchive(path)).verify(), ga.GagaError);
    }
  });

  test("a file and memory can be combined", async () => {
    const archive = join(vectors, "mixed.gga");
    const reader = await ga.openArchive(archive, { index: await load("mixed.ggi") });
    await reader.verify();
    const other = await ga.openArchive(await load("mixed.gga"), {
      index: join(vectors, "mixed.ggi"),
    });
    await other.verify();
    assert.deepEqual(await collect(other.entries()), await collect(reader.entries()));
  });

  test("errors have codes and no paths", async (t) => {
    const missing = join(temporary(t), "private.gga");
    await assert.rejects(ga.openArchive(missing), (error: ga.GagaError) => {
      assert.ok(error instanceof ga.UnavailableError && error instanceof Error);
      assert.deepEqual([error.name, error.kind, error.code], [
        "UnavailableError",
        "unavailable",
        "ENOENT",
      ]);
      assert.doesNotMatch(`${error.message} ${error.stack}`, /private/);
      return true;
    });
    await assert.rejects(ga.openArchive(vectors), ga.UnsupportedError);
    for (const url of ["https://example.com/a.gga", new URL("https://example.com/a.gga")]) {
      await assert.rejects(ga.openArchive(url), /fetchSource/);
    }
    for (const wrong of ["", "a\ud800", "a\0b"]) {
      await assert.rejects(ga.openArchive(wrong), (error) => {
        return error instanceof TypeError || error instanceof ga.GagaError;
      });
    }
    ga.checkPath("a/b");
    for (const path of ["../a", "/a", "a//b", ""]) {
      assert.throws(() => ga.checkPath(path), ga.MalformedError);
    }
  });

  test("a reader can be used in worker threads", async () => {
    const code = `
      import { parentPort } from "node:worker_threads";
      import { openArchive } from "gagarchive";
      const reader = await openArchive(${JSON.stringify(join(vectors, "multipage.gga"))});
      await reader.verify();
      parentPort.postMessage(reader.info);
    `;
    const path = join(root, "typescript/tests/worker.tmp.mjs");
    writeFileSync(path, code);
    try {
      const infos = await Promise.all(
        Array.from({ length: 4 }, async () => {
          const worker = new Worker(path);
          const info = await new Promise((resolve, reject) => {
            worker.once("message", resolve).once("error", reject);
          });
          await worker.terminate();
          return info;
        }),
      );
      const { info } = await ga.openArchive(join(vectors, "multipage.gga"));
      for (const other of infos) assert.deepEqual(other, info);
    } finally {
      execFileSync("rm", [path]);
    }
  });

  test("abandoned operations neither block the process nor the event loop", async () => {
    const lines = script(
      `import { openArchive } from "gagarchive";
       const path = process.argv[1];
       const reader = await openArchive(path);
       for await (const _ of reader.entries("", { batchSize: 1 })) break;
       const entries = await Array.fromAsync(reader.entries());
       const stream = await reader.stream(entries.find((entry) => entry.kind === "file").path);
       await stream.getReader().read();
       const listing = reader.entries("", { batchSize: 1 });
       await listing.next();
       console.log("done");`,
      [join(vectors, "multipage.gga")],
    );
    assert.equal(await lines.next(), "done");
    const code = await Promise.race([
      new Promise((resolve) => lines.child.once("close", resolve)),
      setTimeout(10_000, "still running"),
    ]);
    if (code === "still running") await lines.kill();
    assert.equal(code, 0);
  });

  test("the event loop stays responsive while a file is decoded", async () => {
    const { output, bytes } = memory();
    const writer = await ga.createWriter(output);
    await writer.addFile("zeros", function* (): Iterable<Uint8Array> {
      const block = new Uint8Array(1 << 20);
      for (let i = 0; i < 500; i++) yield block;
    }());
    await writer.finish();
    const reader = await ga.openArchive(bytes());
    const stop = watchEventLoop();
    await reader.verify();
    await stop();
  });

  test("a large file can be cancelled while it is decoded", async (t) => {
    const path = join(temporary(t), "zeros.gga");
    const writer = await ga.createWriter(path);
    await writer.addFile("zeros", Array<Uint8Array>(500).fill(new Uint8Array(1 << 20)));
    await writer.finish();
    const reader = await ga.openArchive(path);
    let started = performance.now();
    await reader.verify();
    const complete = performance.now() - started;
    started = performance.now();
    await assert.rejects(reader.verify({ signal: AbortSignal.timeout(20) }), (error: Error) => {
      return error instanceof ga.CancelledError && (error.cause as Error).name === "TimeoutError";
    });
    const elapsed = performance.now() - started;
    assert.ok(elapsed < complete / 2, `${elapsed} ms of ${complete} ms`);
  });
});

describe("writing", () => {
  test("the writer reproduces every vector", async () => {
    for (const [name, test] of Object.entries(manifest.valid)) {
      const [archive, index] = [memory(), memory()];
      const writer = await ga.createWriter(archive.output, {
        index: index.output,
        archiveId: test.archive_id,
      });
      const original = await ga.openArchive(join(vectors, `${name}.gga`));
      const entries = await collect(original.entries());
      let page = 1;
      for (const [i, entry] of entries.entries()) {
        const item = test.entries[i]! as (typeof test.entries)[0] & { page: number };
        if (item.page !== page) {
          assert.equal((await writer.checkpoint()).pageCount, BigInt(page));
          page = item.page;
        }
        const { path, mode, mtimeNs, codec } = entry;
        const added =
          entry.kind === "directory"
            ? await writer.addDirectory(path, { mode, mtimeNs })
            : await writer.addFile(path, fromHex(item.data_hex!), { mode, mtimeNs, codec });
        assert.deepEqual(added.contentDigest, entry.contentDigest);
      }
      const info = await writer.finish();
      assert.equal(writer.archiveId, test.archive_id);
      const bytes = Buffer.from(archive.bytes());
      assert.ok(bytes.subarray(-Number(info.indexSize)).equals(index.bytes()));
      if (entries.every((entry) => entry.codec === "store")) {
        assert.ok(bytes.equals(await load(`${name}.gga`)), name);
        assert.ok(Buffer.from(index.bytes()).equals(await load(`${name}.ggi`)), name);
      }
      const reader = await ga.openArchive(archive.bytes(), { index: index.bytes() });
      await reader.verify();
      assert.deepEqual(reader.info, info);
    }
  });

  test("Rust verifies an archive from Node.js", async (t) => {
    const directory = temporary(t);
    const [archive, index] = [join(directory, "a.gga"), join(directory, "a.ggi")];
    const large = noise(2_300_000);
    const contents: [string, Uint8Array | null][] = [
      ["empty", new Uint8Array()],
      ["фото", null],
      ["фото/large", large],
      ["фото/\ufeff🪿", new TextEncoder().encode("гусь")],
    ];
    const writer = await ga.createWriter(archive, { index, pageSize: 1 });
    await writer.addFile("empty", new Uint8Array());
    await writer.addDirectory("фото", { mode: 0o750, mtimeNs: -1n });
    await writer.addFile("фото/large", Readable.from([large.subarray(0, 7), large.subarray(7)]), {
      mtimeNs: 2n ** 63n - 1n,
    });
    await writer.addFile("фото/\ufeff🪿", new Blob(["гусь"]), { codec: "store", mode: 0 });
    assert.ok(!existsSync(archive) && !existsSync(index));
    await writer.finish();
    assert.deepEqual(readdirSync(directory).sort(), ["a.gga", "a.ggi"]);

    for (const paths of [[archive], [archive, index]] as [string, ...string[]][]) {
      const rows = checkInRust(...paths);
      assert.deepEqual(
        rows.map((row) => [Buffer.from(row.path_hex, "hex").toString(), row.sha256]),
        contents.map(([path, data]) => [
          path,
          data && createHash("sha256").update(data).digest("hex"),
        ]),
      );
      assert.deepEqual([rows[1]!.mode, rows[1]!.mtime_ns], [0o750, -1]);
      assert.deepEqual([rows[2]!.mode, rows[3]!.mode, rows[3]!.codec], [null, 0, "store"]);
    }
    // JSON.parse cannot represent this number, so compare the text.
    assert.match(interop("check", archive), /"mtime_ns":9223372036854775807,/);
  });

  test("Node.js verifies an archive from Rust", async (t) => {
    const directory = temporary(t);
    const [archive, index] = [join(directory, "r.gga"), join(directory, "r.ggi")];
    interop("write", archive, index);
    const reader = await ga.openArchive(archive, { index });
    await reader.verify();
    const rows = checkInRust(archive);
    const entries = await collect(reader.entries());
    assert.equal(entries.length, rows.length);
    for (const [i, entry] of entries.entries()) {
      const row = rows[i]!;
      assert.equal(Buffer.from(entry.path).toString("hex"), row.path_hex);
      assert.deepEqual([entry.kind, entry.codec, entry.mode], [row.kind, row.codec, row.mode]);
      if (entry.kind === "directory") continue;
      const hash = createHash("sha256");
      for await (const part of await reader.stream(entry.path)) hash.update(part);
      assert.equal(hash.digest("hex"), row.sha256);
    }
    assert.equal((await reader.lookup("фото")).mtimeNs, 2n ** 63n - 1n);
  });

  test("every kind of input and output carries the same bytes", async () => {
    const data = noise(2_500_000);
    const slices = function* () {
      for (let i = 0; i < data.length; i += 333_333) yield data.subarray(i, i + 333_333);
    };
    const inputs: Record<string, () => ga.Input> = {
      bytes: () => data,
      buffer: () => Buffer.from(data),
      arrayBuffer: () => data.slice().buffer,
      blob: () => new Blob([data.slice()]),
      iterable: slices,
      array: () => [...slices()],
      asyncIterable: async function* () {
        yield* slices();
      },
      readable: () => Readable.from(slices()),
      webStream: () => new Blob([data.slice()]).stream(),
      oneLargePart: () => [data],
    };
    const archiveId = "11111111-2222-4333-8444-555555555555";
    let expected: Uint8Array | undefined;
    for (const [name, input] of Object.entries(inputs)) {
      const { output, bytes } = memory();
      const writer = await ga.createWriter(output, { archiveId });
      await writer.addFile("a", input(), { codec: "store" });
      await writer.finish();
      expected ??= bytes();
      assert.ok(Buffer.from(bytes()).equals(expected), name);
    }

    const parts: Uint8Array[] = [];
    let waiting = 0;
    const slow = new Writable({
      highWaterMark: 1000,
      write(chunk: Uint8Array, _, callback) {
        assert.equal(++waiting, 1);
        parts.push(Uint8Array.from(chunk));
        globalThis.setTimeout(() => {
          waiting -= 1;
          callback();
        }, 1);
      },
    });
    let web: Uint8Array[] = [];
    const stream = new WritableStream<Uint8Array>({ write: (chunk) => void web.push(chunk) });
    const writer = await ga.createWriter(slow, { archiveId, index: stream });
    await writer.addFile("a", data, { codec: "store" });
    const info = await writer.finish();
    // Outputs stay open and can be used for something else.
    assert.ok(!slow.writableEnded && !stream.locked);
    assert.equal(slow.listenerCount("error") + slow.listenerCount("drain"), 0);
    await new Promise((resolve) => slow.end(resolve));
    assert.ok(Buffer.concat(parts).equals(expected!));
    assert.equal(Buffer.concat(web).length, Number(info.indexSize));
    web = [];
  });

  test("an output that fails stops the writer with its own error", async () => {
    const failure = new Error("disk on fire");
    const stream = new Writable({
      write: (_chunk, _encoding, callback) => callback(failure),
    });
    stream.on("error", () => {});
    for (const output of [
      () => Promise.reject(failure),
      () => {
        throw failure;
      },
      stream,
    ]) {
      const writer = await ga.createWriter(output).catch((error: unknown) => {
        assert.equal(error, failure);
      });
      if (!writer) continue;
      await assert.rejects(
        async () => {
          for (let i = 0; i < 50; i++) await writer.addFile(`f${i + 100}`, noise(100_000));
          await writer.finish();
        },
        (error) => error === failure,
      );
      assert.ok(writer.closed);
    }
  });

  test("a stream that fails after accepting the bytes", async (t) => {
    // One small file reaches the stream only in finish(), in a single write.
    const failure = new Error("disk on fire");
    const late = () => new Writable({
      write: (_chunk, _encoding, callback) => void globalThis.setImmediate(() => callback(failure)),
    });
    const closing = () => new Writable({
      write() {
        globalThis.setImmediate(() => this.destroy());
      },
    });
    const file = () => createWriteStream(join(temporary(t), "missing", "a.gga"));
    const expected: [() => Writable, (error: Error) => boolean][] = [
      [late, (error) => error === failure],
      [closing, (error) => /output stream was closed|destroyed/.test(error.message)],
      [file, (error) => (error as NodeJS.ErrnoException).code === "ENOENT"],
    ];
    for (const [open, check] of expected) {
      const write = async () => {
        const writer = await ga.createWriter(open());
        await writer.addFile("a", noise(10));
        await writer.finish();
      };
      await assert.rejects(write, check);
    }
    // An error event without a listener would end this process.
    await setTimeout(50);
  });

  test("a cancelled writer does not wait for its stream", async () => {
    let finish = () => {};
    const stuck = new Writable({
      highWaterMark: 1,
      write: (_chunk, _encoding, callback) => void (finish = () => callback(new Error("late"))),
    });
    const controller = new AbortController();
    const writer = await ga.createWriter(stuck, { signal: controller.signal });
    const work = writer.addFile("a", noise(3_000_000), { codec: "store" });
    work.catch(() => {});
    await setTimeout(50);
    controller.abort();
    await assert.rejects(work, ga.CancelledError);
    assert.equal(stuck.listenerCount("close") + stuck.listenerCount("drain"), 0);
    // The write is still under way. Its failure must not end this process.
    finish();
    await setTimeout(20);
  });

  test("an input is read only as fast as it is written and closed early", async () => {
    let produced = 0;
    let closed = false;
    const input = async function* () {
      try {
        for (;;) {
          produced += 1;
          yield new Uint8Array(1 << 16).fill(produced);
        }
      } finally {
        closed = true;
      }
    };
    let release = () => {};
    let blocked = false;
    const writer = await ga.createWriter(async (bytes) => {
      if (bytes.length < 1000) return;
      blocked = true;
      await new Promise<void>((resolve) => (release = resolve));
      throw new Error("enough");
    });
    const added = writer.addFile("endless", input(), { codec: "store" });
    added.catch(() => {});
    while (!blocked) await setTimeout(5);
    await setTimeout(50);
    const before = produced;
    assert.ok(before < 100, `${before} parts were read ahead`);
    release();
    await assert.rejects(added, /enough/);
    assert.ok(closed, "the input was told to clean up");
  });

  test("failed or abandoned writers publish nothing", async (t) => {
    const directory = temporary(t);
    const path = join(directory, "a.gga");
    const index = join(directory, "a.ggi");
    const failure = new Error("from the input");
    const uses: [(writer: ga.Writer) => Promise<unknown>, (error: unknown) => boolean][] = [
      [
        (writer) =>
          writer.addFile("b", (function* (): Iterable<Uint8Array> {
            yield noise(100_000);
            throw failure;
          })()),
        (error) => error === failure,
      ],
      [
        async (writer) => {
          await writer.addFile("b", noise(10));
          await writer.addFile("a", noise(10));
        },
        (error) => error instanceof ga.MalformedError,
      ],
      [
        (writer) => writer.addFile("b", ["text"] as unknown as Uint8Array[]),
        (error) => error instanceof TypeError,
      ],
    ];
    for (const [use, check] of uses) {
      const writer = await ga.createWriter(path, { index });
      await assert.rejects(use(writer), check);
      assert.ok(writer.closed);
      // An error that was ignored cannot lead to a partial archive.
      await assert.rejects(writer.finish(), /closed/);
      assert.deepEqual(readdirSync(directory), []);
    }
    // This is what `await using` calls. Node.js 22 does not know its syntax.
    const unfinished = await ga.createWriter(path, { index });
    await unfinished.addFile("a", noise(10));
    await unfinished[Symbol.asyncDispose]();
    assert.deepEqual(readdirSync(directory), []);

    writeFileSync(path, "keep");
    await assert.rejects(ga.createWriter(path), ga.AlreadyExistsError);
    const other = join(directory, "b.gga");
    const writer = await ga.createWriter(other);
    writeFileSync(other, "raced");
    await assert.rejects(writer.finish(), ga.AlreadyExistsError);
    assert.equal(readFileSync(path, "utf8") + readFileSync(other, "utf8"), "keepraced");
    assert.equal(readdirSync(directory).length, 2);
  });

  test("a signal ends the writer and removes its temporary files", async (t) => {
    const directory = temporary(t);
    const controller = new AbortController();
    const { signal } = controller;
    const writer = await ga.createWriter(join(directory, "a.gga"), { signal });
    await writer.addFile("a", noise(100));
    const endless = async function* () {
      for (;;) {
        yield noise(1000);
        await setImmediate();
      }
    };
    const added = writer.addFile("b", endless());
    globalThis.setTimeout(() => controller.abort("reason"), 20);
    await assert.rejects(added, (error: Error) => {
      return error instanceof ga.CancelledError && error.cause === "reason";
    });
    await writer.close();
    assert.deepEqual(readdirSync(directory), []);
    await assert.rejects(writer.finish(), ga.CancelledError);
    assert.equal(getEventListeners(signal, "abort").length, 0);
    await assert.rejects(ga.createWriter(join(directory, "b.gga"), { signal }), ga.CancelledError);
  });

  test("arguments are checked before anything is written", async () => {
    const { output, bytes } = memory();
    const writer = await ga.createWriter(output);
    const wrong: [unknown, unknown, object?][] = [
      ["a", "text"],
      ["a", 5],
      ["a", null],
      ["a\ud800", noise(1)],
      [5, noise(1)],
      ["a", noise(1), { codec: "gzip" }],
      ["a", noise(1), { mtimeNs: 5 }],
      ["a", noise(1), { mtimeNs: 2n ** 63n }],
      ["a", noise(1), { mode: 0o1000 }],
    ];
    for (const [name, data, options] of wrong) {
      await assert.rejects(
        writer.addFile(name as string, data as Uint8Array, options),
        (error) => error instanceof TypeError || error instanceof RangeError,
        `${String(name)} ${JSON.stringify(options, (_, v) => String(v))}`,
      );
      assert.ok(!writer.closed, `${String(name)} ${typeof data}`);
    }
    await writer.addFile("a", noise(10));
    await writer.finish();
    await (await ga.openArchive(bytes())).verify();
    for (const options of [{ archiveId: "x" }, { pageSize: 0 }, { zstdLevel: 0.5 }]) {
      await assert.rejects(ga.createWriter(output, options), (error) => {
        return error instanceof TypeError || error instanceof RangeError;
      });
    }
    for (const value of [undefined, null, 5, {}, new EventEmitter()]) {
      await assert.rejects(ga.createWriter(value as ga.Output), TypeError);
    }
  });

  test("overlapping calls fail instead of waiting for each other", async () => {
    const { output } = memory();
    const writer = await ga.createWriter(output);
    const first = writer.addFile("a", noise(1_000_000));
    await assert.rejects(writer.addFile("b", noise(10)), /busy/);
    await first;
    const nested = writer.addFile("c", {
      async *[Symbol.asyncIterator]() {
        await writer.addFile("d", noise(10));
        yield noise(10);
      },
    });
    await assert.rejects(nested, /busy/);
    assert.ok(writer.closed);
  });
});
