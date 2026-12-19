/** The Application API on local archives, without the command line or AWS. */
import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { type TestContext, describe, test } from "node:test";
import { setTimeout } from "node:timers/promises";
import * as ga from "gagarchive";
import * as app from "gagarchive/app";
import {
  Server,
  checkInRust,
  makeBig,
  makeTree,
  script,
  snapshot,
  temporary,
  treePaths,
  watchEventLoop,
} from "./support.ts";

/** Files of 1 MiB in the big fixture. */
const BIG = 100;

async function listed(archive: app.Archive, selection?: app.Selection): Promise<string[]> {
  const paths = [];
  for await (const entry of app.listEntries(archive, selection)) paths.push(entry.path);
  return paths;
}

async function packed(t: TestContext) {
  const directory = temporary(t);
  const tree = makeTree(directory);
  const archive = join(directory, "photos.gga");
  const report = await app.pack(tree, archive, { index: true });
  return { directory, tree, archive, report };
}

describe("operations", () => {
  test("pack, list, verify and extract", async (t) => {
    const { directory, tree, archive, report } = await packed(t);
    const index = join(directory, "photos.ggi");
    assert.equal(report.entries, 6n);
    assert.equal(report.archiveSize, BigInt(readFileSync(archive).length));
    assert.equal(report.indexSize, BigInt(readFileSync(index).length));
    assert.deepEqual(await listed(archive), treePaths);

    const result = await app.verify(archive);
    assert.equal(result.info.archiveId, report.archiveId);
    assert.equal(result.progress.completedEntries, 6n);
    await app.extract(archive, join(directory, "out"));
    assert.deepEqual(snapshot(join(directory, "out")), snapshot(tree));

    // The format API and the Rust library read the same archive.
    const reader = await ga.openArchive(archive, { index });
    assert.equal((await reader.read("2024/birthday.jpg")).length, 150_000);
    const names = checkInRust(archive, index).map((row) => Buffer.from(row.path_hex, "hex"));
    assert.deepEqual(names.map(String), treePaths);
    const entries = await Array.fromAsync(app.listEntries(archive, undefined, { batchSize: 1 }));
    assert.deepEqual(entries, await Array.fromAsync(reader.entries()));
  });

  test("compression", async (t) => {
    const { directory, tree } = await packed(t);
    const sizes: Record<string, bigint> = {};
    for (const compression of ["auto", "store", "zstd"] as const) {
      const path = join(directory, `${compression}.gga`);
      sizes[compression] = (await app.pack(tree, path, { compression })).archiveSize;
      assert.ok(!existsSync(path.replace(".gga", ".ggi")));
    }
    assert.ok(sizes["zstd"]! < sizes["store"]!);
  });

  test("building an index", async (t) => {
    const { directory, archive } = await packed(t);
    const original = join(directory, "photos.ggi");
    await assert.rejects(app.buildIndex(archive), ga.AlreadyExistsError);
    const report = await app.buildIndex(archive, join(directory, "copy.ggi"));
    assert.equal(report.destination, join(directory, "copy.ggi"));
    assert.ok(readFileSync(report.destination).equals(readFileSync(original)));
    rmSync(original);
    assert.equal((await app.buildIndex(archive)).destination, original);
  });

  test("listing and extraction share selections", async (t) => {
    const { directory, tree, archive } = await packed(t);
    const original = snapshot(tree);
    const cases: [app.Selection, string[]][] = [
      [new app.Selection(["2024"]), ["2024", ...treePaths.slice(2, 5)]],
      [new app.Selection(["2024/[[]a]*"]), ["2024/[a]*"]],
      [new app.Selection(["2024/*.jpg", "🐣"]), ["2024/birthday.jpg", "🐣"]],
      [app.Selection.literal(["2024/[a]*"]), ["2024/[a]*"]],
      [app.Selection.literal(new Set(["2024-"])), ["2024-"]],
    ];
    for (const [i, [selection, expected]] of cases.entries()) {
      assert.ok(selection instanceof app.Selection);
      assert.deepEqual(await listed(archive, selection), expected);
      const out = join(directory, `out${i}`);
      await app.extract(archive, out, { selection });
      const extracted = snapshot(out);
      const parents = expected.some((path) => path.startsWith("2024/")) ? ["2024"] : [];
      assert.deepEqual(new Set(Object.keys(extracted)), new Set([...expected, ...parents]));
      for (const path of expected) assert.deepEqual(extracted[path], original[path]);
    }
    for (const make of [(p: string[]) => new app.Selection(p), app.Selection.literal]) {
      assert.throws(() => make("2024" as unknown as string[]), TypeError);
      assert.throws(() => make([5 as unknown as string]), TypeError);
      assert.throws(() => make(["a\ud800"]), TypeError);
      assert.throws(() => make(["../escape"]), ga.GagaError);
    }
    for (const selection of [new app.Selection(["*.png"]), app.Selection.literal(["missing"])]) {
      await assert.rejects(listed(archive, selection), ga.NotFoundError);
      const out = join(directory, "none");
      await assert.rejects(app.extract(archive, out, { selection }), ga.NotFoundError);
      assert.ok(!existsSync(out));
    }
  });

  test("existing files are kept and damage is reported", async (t) => {
    const { directory, tree, archive } = await packed(t);
    const before = readFileSync(archive);
    await assert.rejects(app.pack(tree, archive), ga.AlreadyExistsError);
    assert.ok(readFileSync(archive).equals(before));
    const out = join(directory, "out");
    mkdirSync(out);
    writeFileSync(join(out, "2024-"), "keep");
    await assert.rejects(app.extract(archive, out), ga.AlreadyExistsError);
    assert.equal(readFileSync(join(out, "2024-"), "utf8"), "keep");

    const { dataOffset } = await (await ga.openArchive(archive)).lookup("2024/[a]*");
    before[Number(dataOffset)]! ^= 1;
    writeFileSync(archive, before);
    await assert.rejects(app.verify(archive), { name: "IntegrityError", kind: "integrity" });
    await assert.rejects(app.extract(archive, join(directory, "bad")), ga.IntegrityError);
    await assert.rejects(app.verify(join(directory, "secret.gga")), (error: ga.GagaError) => {
      assert.doesNotMatch(`${error.message}${error.stack}`, /secret/);
      return error instanceof ga.UnavailableError && error.code === "ENOENT";
    });
  });

  test("limits and the choice of the index", async (t) => {
    const { directory, archive } = await packed(t);
    const out = join(directory, "out");
    const few = { maxOutputBytes: 100 };
    await assert.rejects(app.extract(archive, out, { limits: few }), ga.ResourceLimitError);
    const limits = { maxEntries: 2n };
    await assert.rejects(app.verify(archive, { limits }), ga.ResourceLimitError);
    writeFileSync(join(directory, "photos.ggi"), "damaged");
    await assert.rejects(app.verify(archive), ga.GagaError);
    await app.verify(app.Source.local(archive, { embeddedOnly: true }));
  });

  test("arguments are checked before any work", async (t) => {
    const { directory, tree, archive } = await packed(t);
    const wrong = { onProgress: 42 } as unknown as app.TaskOptions;
    const target = join(directory, "new");
    await assert.rejects(app.pack(tree, target, wrong), /onProgress/);
    await assert.rejects(app.extract(archive, target, wrong), /onProgress/);
    await assert.rejects(app.verify(archive, wrong), /onProgress/);
    const gzip = { compression: "gzip" } as unknown as app.PackOptions;
    await assert.rejects(app.pack(tree, target, gzip), /compression must be one of/);
    const signal = {} as AbortSignal;
    await assert.rejects(app.pack(tree, target, { signal }), TypeError);
    const selection = ["2024"] as unknown as app.Selection;
    await assert.rejects(app.extract(archive, target, { selection }), /expected a Selection/);
    assert.throws(() => app.listEntries(archive, undefined, { batchSize: 0 }), RangeError);
    assert.ok(!existsSync(target));
  });

  test("progress is batched and the event loop stays responsive", async (t) => {
    const directory = temporary(t);
    const big = makeBig(directory, BIG);
    const seen: app.Progress[] = [];
    const started = performance.now();
    const stop = watchEventLoop();
    const onProgress = (value: app.Progress) => void seen.push(value);
    await app.pack(big, join(directory, "big.gga"), { onProgress });
    await stop();
    const ticks = (performance.now() - started) / 50;
    assert.equal(seen.at(-1)!.completedEntries, BigInt(BIG));
    assert.ok(seen.at(-1)!.inputBytes >= BigInt(BIG << 20));
    for (const [i, value] of seen.slice(1).entries()) {
      assert.ok(value.inputBytes >= seen[i]!.inputBytes);
    }
    // One call per interval and a last one, however many files there are.
    assert.ok(seen.length <= ticks + 2, `${seen.length} calls in ${ticks} intervals`);
  });

  test("a signal stops an operation and cleans up", async (t) => {
    const directory = temporary(t);
    const big = makeBig(directory, BIG);
    const target = join(directory, "big.gga");
    const controller = new AbortController();
    const { signal } = controller;
    const onProgress = () => controller.abort("stop");
    await assert.rejects(app.pack(big, target, { signal, onProgress }), (error: ga.GagaError) => {
      return error instanceof ga.CancelledError && error.cause === "stop";
    });
    await assert.rejects(app.pack(big, target, { signal }), ga.CancelledError);
    await assert.rejects(app.pack(big, target, { signal: AbortSignal.timeout(20) }), {
      kind: "cancelled",
    });
    assert.deepEqual(readdirSync(directory), ["big"]);
  });

  test("an exception of the progress callback is thrown after the end", async (t) => {
    const directory = temporary(t);
    const big = makeBig(directory, BIG);
    const failure = new Error("from the callback");
    for (const onProgress of [
      () => {
        throw failure;
      },
      () => Promise.reject(failure),
    ]) {
      const work = app.pack(big, join(directory, "big.gga"), { onProgress });
      await assert.rejects(work, (error) => error === failure);
      assert.deepEqual(readdirSync(directory), ["big"]);
    }
  });

  test("a promise of the last progress callback is not lost", async (t) => {
    // This is too fast for any other call than the one at the end.
    const { archive } = await packed(t);
    const failure = new Error("from the callback");
    let calls = 0;
    const onProgress = async () => {
      calls += 1;
      await setTimeout(30);
      throw failure;
    };
    await assert.rejects(app.verify(archive, { onProgress }), (error) => error === failure);
    assert.equal(calls, 1);
    let finished = false;
    await app.verify(archive, {
      onProgress: async () => {
        await setTimeout(30);
        finished = true;
      },
    });
    assert.ok(finished);
  });

  test("a listing leaves the signal of its caller alone", async (t) => {
    const { archive } = await packed(t);
    const controller = new AbortController();
    const { signal } = controller;
    const listing = app.listEntries(archive, undefined, { batchSize: 1, signal });
    assert.equal((await listing.next()).value!.path, "2024");
    await listing.return();
    assert.deepEqual(await listing.next(), { done: true, value: undefined });
    assert.ok(!signal.aborted);
    const second = app.listEntries(archive, undefined, { batchSize: 1, signal });
    await second.next();
    // Everything is in one batch, and all of it has arrived.
    const fourth = app.listEntries(archive, undefined, { signal });
    await fourth.next();
    const fifth = (await ga.openArchive(archive)).entryBatches("", { batchSize: 1, signal });
    await fifth.next();
    await setTimeout(50);
    controller.abort("enough");
    for (const listing of [second, fourth, fifth]) {
      await assert.rejects(listing.next(), (error: ga.GagaError) => {
        return error instanceof ga.CancelledError && error.cause === "enough";
      });
      assert.deepEqual(await listing.next(), { done: true, value: undefined });
    }
    const third = app.listEntries(archive, undefined, { signal });
    await assert.rejects(Array.fromAsync(third), ga.CancelledError);
  });

  test("archives over HTTP", async (t) => {
    const { directory, tree, archive } = await packed(t);
    const server = await Server.start(t, "serve-http", archive);
    const source = await app.Source.http(server.url, { retries: 0, timeoutMs: 5000 });
    assert.deepEqual(await listed(source), treePaths);
    await app.extract(source, join(directory, "out"));
    assert.deepEqual(snapshot(join(directory, "out")), snapshot(tree));
    await server.stop();
    await assert.rejects(app.verify(source), (error: ga.GagaError) => {
      assert.doesNotMatch(`${error.message}${error.stack}`, /private123|127\.0\.0\.1/);
      return error instanceof ga.UnavailableError;
    });
    const url = "http://127.0.0.1:1/";
    await assert.rejects(app.Source.http(url, { signal: AbortSignal.abort() }), ga.CancelledError);
    await assert.rejects(app.Source.http("file:///etc/passwd"), ga.GagaError);
    await assert.rejects(app.Source.http(url, { retries: 9 }), RangeError);
  });

  test("local use needs no home directory, PATH or AWS settings", async (t) => {
    const { directory, archive } = await packed(t);
    const code = `
      import { verify } from "gagarchive/app";
      console.log((await verify(process.argv[1])).info.entryCount);
    `;
    const env = { PATH: "/nonexistent", HOME: join(directory, "nowhere") };
    assert.equal(await script(code, [archive], env).next(), "6n");
  });
});

describe("jobs", () => {
  test("pause and resume", async (t) => {
    const directory = temporary(t);
    const big = makeBig(directory, BIG);
    const jobs = await app.PackJobs.open(join(directory, "jobs"));
    const target = join(directory, "big.gga");
    const job = await jobs.create(big, target, { index: true });
    const other = await (await app.PackJobs.open(join(directory, "jobs"))).get(job.id);
    assert.equal((await other.status()).totalEntries, BigInt(BIG));

    let pausing: Promise<void> | undefined;
    const onProgress = () => void (pausing ??= other.pause());
    await assert.rejects(job.resume({ onProgress }), ga.CancelledError);
    await pausing;
    const status = await other.status();
    assert.equal(status.running, false);
    assert.ok(status.completedEntries > 0n && status.completedEntries < BigInt(BIG));
    assert.equal(status.destination, target);
    assert.ok(!existsSync(target));
    assert.deepEqual((await jobs.list()).map(({ id }) => id), [job.id]);

    const report = await other.resume();
    assert.equal(report.entries, BigInt(BIG));
    assert.equal((await job.status()).phase, "completed");
    await app.extract(target, join(directory, "out"));
    assert.deepEqual(snapshot(join(directory, "out")), snapshot(big));
  });

  test("a listener that goes away leaves the job resumable", async (t) => {
    const directory = temporary(t);
    const big = makeBig(directory, BIG);
    const target = join(directory, "big.gga");
    const job = await (await app.PackJobs.open(join(directory, "jobs"))).create(big, target);
    const controller = new AbortController();
    const onProgress = () => controller.abort();
    const { signal } = controller;
    await assert.rejects(job.resume({ signal, onProgress }), ga.CancelledError);
    assert.notEqual((await job.status()).phase, "cancelled");
    assert.equal((await job.resume()).entries, BigInt(BIG));
  });

  test("cancel discards the job", async (t) => {
    const { directory, tree } = await packed(t);
    const jobs = await app.PackJobs.open(join(directory, "jobs"));
    const job = await jobs.create(tree, join(directory, "a.gga"));
    await job.cancel();
    const [status] = await jobs.list();
    assert.deepEqual([status!.id, status!.phase], [job.id, "cancelled"]);
    await assert.rejects(job.resume(), { reason: "cancelled" });
    assert.ok(!existsSync(join(directory, "a.gga")));
    await assert.rejects(jobs.get("missing"), ga.GagaError);
  });

  test("a busy job has a reason", async (t) => {
    const directory = temporary(t);
    const big = makeBig(directory, BIG);
    const jobs = await app.PackJobs.open(join(directory, "jobs"));
    const job = await jobs.create(big, join(directory, "big.gga"));
    let second: Promise<unknown> | undefined;
    await job.resume({
      onProgress: () => void (second ??= job.resume().catch((error: unknown) => error)),
    });
    const error = (await second) as ga.GagaError;
    assert.ok(error instanceof ga.GagaError);
    assert.equal(error.reason, "busy");
  });

  test("a changed source is reported", async (t) => {
    const { directory, tree } = await packed(t);
    const jobs = await app.PackJobs.open(join(directory, "jobs"));
    const job = await jobs.create(tree, join(directory, "a.gga"));
    writeFileSync(join(tree, "2024-"), "changed");
    await assert.rejects(job.resume(), ga.SourceChangedError);
    assert.ok(!existsSync(join(directory, "a.gga")));
  });

  test("a killed process can be continued by another one", async (t) => {
    const directory = temporary(t);
    const big = makeBig(directory, BIG);
    const [target, root] = [join(directory, "big.gga"), join(directory, "jobs")];
    const first = script(
      `import { PackJobs } from "gagarchive/app";
       const [source, destination, root] = process.argv.slice(1);
       const job = await (await PackJobs.open(root)).create(source, destination);
       console.log(job.id);
       await job.resume({ onProgress: (p) => console.log(String(p.completedEntries)) });`,
      [big, target, root],
    );
    const id = await first.next();
    while ((await first.next()) === "0");
    await first.kill();
    assert.ok(!existsSync(target));
    const [status] = await (await app.PackJobs.open(root)).list();
    assert.deepEqual([status!.id, status!.running], [id, false]);

    const second = script(
      `import { PackJobs } from "gagarchive/app";
       const [root, id] = process.argv.slice(1);
       const job = await (await PackJobs.open(root)).get(id);
       console.log(String((await job.status()).completedEntries));
       console.log(String((await job.resume()).entries));`,
      [root, id],
    );
    const reused = Number(await second.next());
    assert.ok(reused > 0 && reused < BIG, `${reused} entries were reused`);
    assert.equal(await second.next(), String(BIG));
    await setTimeout(0);
    await app.extract(target, join(directory, "out"));
    assert.deepEqual(snapshot(join(directory, "out")), snapshot(big));
  });
});
