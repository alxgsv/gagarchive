/** Cloud operations against loopback fixtures. Nothing here contacts AWS. */
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { type TestContext, test } from "node:test";
import * as ga from "gagarchive";
import * as app from "gagarchive/app";
import * as s3 from "gagarchive/s3";
import { listen } from "./server.ts";
import {
  Server,
  makeTree,
  script,
  setEnvironment,
  snapshot,
  temporary,
  vectors,
  watchEventLoop,
} from "./support.ts";

const PART = 5 << 20;
const TARGET = "s3://photos/archives/photos.gga";
const region = "eu-west-1";
const client = () => s3.S3Client.create({ region });

async function start(t: TestContext, kind: "upload" | "restore"): Promise<Server> {
  const server = await Server.start(t, `serve-${kind}`);
  setEnvironment(t, server.environment());
  return server;
}

/** Three parts of incompressible data next to the usual small files. */
function makeLarge(directory: string): string {
  const tree = makeTree(directory);
  mkdirSync(join(tree, "2025"));
  for (let i = 0; i < 3; i++) writeFileSync(join(tree, `2025/${i}.raw`), randomBytes(4 << 20));
  return tree;
}

interface State {
  accepted: [string, number][];
  objects: string[];
  deleted: string[];
  signers: string[];
  requests: number;
}

const inspect = async (server: Server) => JSON.parse(await server.send("state")) as State;

/** Both published objects must restore exactly the original tree. */
async function checkUpload(server: Server, tree: string, directory: string): Promise<void> {
  const [archive, index] = [join(directory, "saved.gga"), join(directory, "saved.ggi")];
  await server.send("save", "archives/photos.gga", archive);
  await server.send("save", "archives/photos.ggi", index);
  await (await ga.openArchive(archive, { index })).verify();
  await app.extract(archive, join(directory, "restored"));
  assert.deepEqual(snapshot(join(directory, "restored")), snapshot(tree));
}

test("pack into S3, list and extract from there", async (t) => {
  const server = await start(t, "upload");
  const directory = temporary(t);
  const tree = makeLarge(directory);
  const aws = await client();
  const options = { partBytes: PART, workDir: directory };
  const transfer = await aws.pack(tree, TARGET, options);
  const { plan } = transfer;
  assert.equal((await inspect(server)).requests, 0);
  const seen: app.Progress[] = [];
  const report = await transfer.execute({ onProgress: (value) => void seen.push(value) });
  assert.deepEqual([plan.archive, plan.index], [TARGET, TARGET.replace(/a$/, "i")]);
  assert.equal(plan.archiveId, report.archive.archiveId);
  assert.deepEqual([plan.storageClass, plan.partBytes], ["DEEP_ARCHIVE", BigInt(PART)]);
  assert.equal(report.parts, 3);
  assert.equal(seen.at(-1)!.completedEntries, report.archive.entries);
  assert.ok(!existsSync(plan.jobDir));
  await assert.rejects(transfer.execute(), /already executed/);

  const head = await aws.head(TARGET);
  assert.deepEqual([head.size, head.archiveId], [report.archive.archiveSize, plan.archiveId]);
  assert.equal((await aws.head(plan.index)).indexSha256, report.indexSha256);
  const objects = await Array.fromAsync(aws.listObjects("s3://photos/archives/"));
  assert.deepEqual(objects.map(({ uri }) => uri).sort(), [plan.archive, plan.index]);

  await checkUpload(server, tree, directory);
  const source = await aws.open(TARGET);
  const selection = new app.Selection(["2024"]);
  const listed = await Array.fromAsync(app.listEntries(source, selection));
  assert.ok(listed.some(({ path }) => path === "2024/empty"));
  await app.extract(source, join(directory, "remote"));
  assert.deepEqual(snapshot(join(directory, "remote")), snapshot(tree));

  // Publication never replaces an object.
  const again = await aws.pack(tree, TARGET, options);
  await assert.rejects(again.execute(), ga.AlreadyExistsError);
  await again[Symbol.asyncDispose]();
  assert.ok(!existsSync(again.plan.jobDir));
});

test("closing an unused transfer removes its files", async (t) => {
  const server = await start(t, "upload");
  const directory = temporary(t);
  const tree = makeTree(directory);
  const aws = await client();
  const transfer = await aws.pack(tree, TARGET, { workDir: directory });
  assert.ok(existsSync(transfer.plan.jobDir));
  await transfer.close();
  assert.ok(!existsSync(transfer.plan.jobDir));

  const archive = join(directory, "local.gga");
  await app.pack(tree, archive);
  const upload = await aws.upload(archive, "s3://photos/archives/", { workDir: directory });
  assert.equal(upload.plan.archive, "s3://photos/archives/local.gga");
  await upload.execute();
  await server.send("save", "archives/local.gga", join(directory, "saved.gga"));
  assert.ok(readFileSync(join(directory, "saved.gga")).equals(readFileSync(archive)));
});

const RESUME = `
  import { S3Client, UploadJobs } from "gagarchive/s3";
  const [root, id] = process.argv.slice(1);
  const job = await (await UploadJobs.open(root)).get(id);
  const { region } = await job.status();
  const report = await job.resume(await S3Client.create({ region }));
  const numbers = [report.sentBytes, report.reusedBytes].map(Number);
  console.log(JSON.stringify([...numbers, (await job.status()).phase]));
`;

test("a killed upload resumes in a new process with new credentials", async (t) => {
  const server = await start(t, "upload");
  const directory = temporary(t);
  const tree = makeLarge(directory);
  const root = join(directory, "jobs");
  await server.send("expire", 2);
  const first = script(
    `import { once } from "node:events";
     import { ExpiredSessionError, S3Client, UploadJobs } from "gagarchive/s3";
     const [root, source, target, part] = process.argv.slice(1);
     const region = "eu-west-1";
     const client = await S3Client.create({ region });
     const jobs = await UploadJobs.open(root);
     const job = await jobs.createPack(client, source, target, { partBytes: Number(part) });
     await job.resume(client).catch((error) => {
       if (!(error instanceof ExpiredSessionError)) throw error;
       console.log(job.id);
     });
     await once(process.stdin, "data");
     await job.resume(await S3Client.create({ region }));`,
    [root, tree, TARGET, String(PART)],
  );
  const id = await first.next();
  // S3 stores part 2, but the process dies before it learns that.
  await server.send("block");
  first.child.stdin!.write("\n");
  await server.send("wait");
  await first.kill();
  await server.send("release");

  const [status] = await (await s3.UploadJobs.open(root)).list();
  assert.deepEqual(
    [status!.id, status!.running, status!.directPack, status!.region, status!.confirmedBytes],
    [id, false, true, region, BigInt(PART)],
  );
  const state = await inspect(server);
  const name = "archives/photos.gga";
  assert.deepEqual([state.accepted, state.objects], [[[name, 1], [name, 2]], []]);

  const second = script(RESUME, [root, id], server.environment("ROTATED"));
  const [sent, reused, phase] = JSON.parse(await second.next());
  assert.ok(reused === PART && sent > 0 && phase === "completed");
  const { accepted, signers } = await inspect(server);
  // Only the part without a recorded confirmation was sent again.
  const times = (part: number) =>
    accepted.filter(([key, number]) => key === name && number === part).length;
  assert.deepEqual([times(1), times(2)], [1, 2]);
  assert.deepEqual([signers[0], signers.at(-1)], ["TEST", "ROTATED"]);
  await checkUpload(server, tree, directory);
});

test("an interrupted upload resumes while the event loop stays responsive", async (t) => {
  const server = await start(t, "upload");
  const directory = temporary(t);
  const tree = makeLarge(directory);
  const aws = await client();
  const jobs = await s3.UploadJobs.open(join(directory, "jobs"));
  const job = await jobs.createPack(aws, tree, TARGET, { partBytes: PART });

  const stop = watchEventLoop();
  const controller = new AbortController();
  let polling = false;
  const onProgress = async () => {
    if (polling) return;
    polling = true;
    if ((await job.status()).confirmedBytes > 0n) {
      await server.send("wait");
      return controller.abort("interrupted");
    }
    polling = false;
  };
  // Interrupt it while S3 holds part 2, not at a moment that depends on speed.
  await server.send("hold", 2);
  const resumed = job.resume(aws, { signal: controller.signal, onProgress });
  await assert.rejects(resumed, (error: ga.GagaError) => {
    return error instanceof ga.CancelledError && error.cause === "interrupted";
  });
  await server.send("release");
  const status = await job.status();
  assert.ok(!status.running && status.phase !== "completed");
  assert.deepEqual((await inspect(server)).objects, []);

  const report = await job.resume(aws);
  await stop();
  assert.equal(report.reusedBytes, status.confirmedBytes);
  assert.equal((await job.status()).phase, "completed");
  await checkUpload(server, tree, directory);
});

test("pause an upload of a local archive", async (t) => {
  const server = await start(t, "upload");
  const directory = temporary(t);
  const tree = makeLarge(directory);
  const aws = await client();
  const archive = join(directory, "photos.gga");
  await app.pack(tree, archive);
  const jobs = await s3.UploadJobs.open(join(directory, "jobs"));
  const job = await jobs.createUpload(aws, archive, TARGET, { partBytes: PART });
  // A pause takes effect after the part in flight.
  await server.send("hold", 2);
  let pausing: Promise<string> | undefined;
  const pause = () => (pausing ??= job.pause().then(() => server.send("release")));
  const resumed = job.resume(aws, { onProgress: () => void pause() });
  await assert.rejects(resumed, ga.CancelledError);
  await pausing;
  const { running, phase } = await job.status();
  assert.ok(!running && phase !== "completed");
  assert.deepEqual((await inspect(server)).objects, []);
  await job.resume(aws);
  assert.equal((await job.status()).phase, "completed");
  await checkUpload(server, tree, directory);
});

test("cancelling a job aborts its upload", async (t) => {
  const server = await start(t, "upload");
  const directory = temporary(t);
  const aws = await client();
  const jobs = await s3.UploadJobs.open(join(directory, "jobs"));
  const job = await jobs.createPack(aws, makeLarge(directory), TARGET, { partBytes: PART });
  await server.send("expire", 2);
  await assert.rejects(job.resume(aws), s3.ExpiredSessionError);
  let state = await inspect(server);
  assert.ok(state.accepted.length > 0 && state.deleted.length === 0);
  await job.cancel(aws);
  await assert.rejects(job.resume(aws), { reason: "cancelled" });
  state = await inspect(server);
  assert.ok(state.deleted.includes("archives/photos.gga") && state.objects.length === 0);
});

test("an expired session says what to do", async (t) => {
  const server = await start(t, "upload");
  const directory = temporary(t);
  const tree = makeLarge(directory);
  const aws = await client();
  const jobs = await s3.UploadJobs.open(join(directory, "jobs"));
  const job = await jobs.createPack(aws, tree, TARGET, { partBytes: PART });
  await server.send("expire", 2);
  await assert.rejects(job.resume(aws), (error: Error) => {
    assert.match(error.message, /create a new S3Client/);
    assert.doesNotMatch(error.message, /--|gaga /);
    return error instanceof s3.ExpiredSessionError && error instanceof ga.UnavailableError;
  });
  assert.equal((await job.status()).confirmedBytes, BigInt(PART));
  setEnvironment(t, server.environment("RENEWED"));
  assert.equal((await job.resume(await client())).reusedBytes, BigInt(PART));
  assert.equal((await inspect(server)).signers.at(-1), "RENEWED");
  await checkUpload(server, tree, directory);
});

test("recover the index of a published archive", async (t) => {
  const server = await start(t, "upload");
  const directory = temporary(t);
  const tree = makeTree(directory);
  const aws = await client();
  await server.send("conflict", "archives/photos.ggi");
  const transfer = await aws.pack(tree, TARGET, { workDir: directory });
  await assert.rejects(transfer.execute(), ga.AlreadyExistsError);
  await server.send("conflict");
  const { plan } = transfer;
  const report = await aws.recoverIndex(plan.stage, { workDir: directory });
  assert.deepEqual([report.archive, report.index], [plan.archive, plan.index]);
  assert.deepEqual([report.archiveId, report.alreadyPublished], [plan.archiveId, false]);
  await checkUpload(server, tree, directory);
});

test("restore by archive and version", async (t) => {
  const server = await start(t, "restore");
  const trace = async () => JSON.parse(await server.send("trace")) as string[][];
  const aws = await client();
  const uri = "s3://photos/lifecycle.gga";
  // Planning is read-only and needs neither a selection nor a local job.
  const plan = await aws.planRestore(uri, { tier: "standard", days: 7 });
  assert.deepEqual([plan.action, plan.tier, plan.days], ["would_request", "standard", 7]);
  assert.equal(plan.restoreBytes, 301n);
  assert.deepEqual([plan.before.state, plan.before.available], ["cold", false]);
  const versionId = plan.before.object.versionId!;
  assert.equal(versionId, "original");
  assert.deepEqual((await trace()).map(([method]) => method), ["HEAD"]);

  const signal = AbortSignal.abort();
  await assert.rejects(aws.restore(uri, { versionId, signal }), ga.CancelledError);
  assert.equal((await trace()).length, 1);
  await assert.rejects(aws.open(uri), s3.RestoreRequiredError);

  const accepted = await aws.restore(uri, { versionId, tier: "standard", days: 7 });
  assert.equal(accepted.action, "accepted");
  // Another client, such as one in a later process, sees the same state.
  const later = await client();
  assert.equal((await later.restoreStatus(uri, { versionId })).state, "restoring");
  const again = await later.restore(uri, { versionId });
  assert.deepEqual([again.action, again.restoreBytes], ["already_in_progress", 0n]);
  await server.send("restored");
  const status = await later.restoreStatus(uri, { versionId });
  assert.deepEqual([status.available, status.state], [true, "restored"]);
  assert.deepEqual(status.expiresAt, new Date("2099-01-01T00:00:00Z"));
  assert.equal((await later.restore(uri, { versionId })).action, "already_available");
  const wrong = aws.restoreStatus(uri, { versionId: "other" });
  await assert.rejects(wrong, ga.SourceChangedError);

  const posts = (await trace()).filter(([method]) => method === "POST");
  assert.equal(posts.length, 1);
  assert.match(posts[0]![1]!, /versionId=original/);
  assert.match(posts[0]![4]!, /<Days>7<\/Days>/);
  assert.match(posts[0]![4]!, /<Tier>Standard<\/Tier>/);
  await assert.rejects(aws.restore("s3://photos/denied.gga"), s3.AccessDeniedError);
});

test("remote reads are pinned to one version", async (t) => {
  await start(t, "restore");
  const aws = await client();
  const source = await aws.open("s3://photos/album.gga", {
    versionId: "original",
    indexUri: "s3://photos/album.ggi",
  });
  const reader = await ga.openArchive(join(vectors, "single.gga"));
  assert.deepEqual((await app.verify(source)).info, reader.info);
  assert.deepEqual(
    await Array.fromAsync(app.listEntries(source)),
    await Array.fromAsync(reader.entries()),
  );
  const other = aws.open("s3://photos/album.gga", { versionId: "other" });
  await assert.rejects(other, ga.SourceChangedError);
});

test("objects are listed in pages and the listing can be closed", async (t) => {
  await start(t, "restore");
  const aws = await client();
  const prefix = "s3://photos/photos/";
  const controller = new AbortController();
  const { signal } = controller;
  const objects = await Array.fromAsync(aws.listObjects(prefix, { signal }));
  assert.deepEqual(
    objects.map(({ uri }) => uri),
    ["s3://photos/photos/one.gga", "s3://photos/photos/nested/two.ggi"],
  );
  assert.deepEqual([objects[0]!.size, objects[0]!.storageClass], [301n, "STANDARD"]);
  const listing = aws.listObjects(prefix, { batchSize: 1, signal });
  await listing.next();
  await listing.return();
  assert.deepEqual(await listing.next(), { done: true, value: undefined });
  assert.ok(!signal.aborted);
});

test("an aborted signal prevents every request", async (t) => {
  const server = await start(t, "restore");
  const aws = await client();
  const signal = AbortSignal.abort();
  const uri = "s3://photos/denied.gga";
  const uses = [
    () => aws.open(uri, { signal }),
    () => aws.head(uri, { signal }),
    () => aws.identity({ signal }),
    () => aws.restoreStatus(uri, { signal }),
    () => Array.fromAsync(aws.listObjects("s3://photos/", { signal })),
  ];
  for (const use of uses) await assert.rejects(use, ga.CancelledError);
  assert.equal(await server.send("trace"), "[]");
});

test("hints name this API", async (t) => {
  const server = await listen((_, response) => {
    const headers = { "Content-Length": 1, ETag: '"x"', "x-amz-storage-class": "FUTURE" };
    response.writeHead(200, headers).end();
  });
  t.after(server.stop);
  setEnvironment(t, {
    AWS_ENDPOINT_URL: server.origin,
    AWS_ACCESS_KEY_ID: "TEST",
    AWS_SECRET_ACCESS_KEY: "fixture-only",
  });
  const status = (await client()).restoreStatus("s3://photos/a.gga");
  await assert.rejects(status, (error: Error) => {
    assert.doesNotMatch(error.message, /gaga |127\.0\.0\.1/);
    return /S3Client\.head\(\)/.test(error.message);
  });
});

test("each client has its own credentials", async (t) => {
  const server = await start(t, "restore");
  const config = join(temporary(t), "config");
  const profiles = { one: "eu-west-1", two: "us-east-2" };
  const lines = Object.entries(profiles).flatMap(([name, region]) => [
    `[profile ${name}]`,
    `region = ${region}`,
    `aws_access_key_id = ${name.toUpperCase()}`,
    "aws_secret_access_key = fixture-only",
  ]);
  writeFileSync(config, lines.join("\n"));
  setEnvironment(t, {
    AWS_CONFIG_FILE: config,
    AWS_ACCESS_KEY_ID: undefined,
    AWS_SECRET_ACCESS_KEY: undefined,
  });
  const clients = await Promise.all(
    Object.keys(profiles).map((profile) => s3.S3Client.create({ profile })),
  );
  for (const aws of [...clients, ...clients]) await aws.head("s3://photos/online.gga");
  const trace = JSON.parse(await server.send("trace")) as string[][];
  const expected = [["ONE", "eu-west-1"], ["TWO", "us-east-2"]];
  assert.deepEqual(trace.map((row) => row.slice(2, 4)), [...expected, ...expected]);
  assert.equal((await clients[0]!.identity()).account, "123456789012");
});

test("missing configuration and invalid arguments", async (t) => {
  const server = await start(t, "restore");
  await assert.rejects(s3.S3Client.create(), (error: Error) => {
    return error instanceof s3.MissingRegionError && /region to S3Client/.test(error.message);
  });
  setEnvironment(t, { AWS_ACCESS_KEY_ID: undefined, AWS_SECRET_ACCESS_KEY: undefined });
  const aws = await client();
  await assert.rejects(aws.identity(), s3.CredentialsError);
  for (const uri of ["photos/a.gga", "https://photos/a.gga", "s3://photos/"]) {
    await assert.rejects(aws.head(uri), ga.GagaError);
  }
  const tree = makeTree(temporary(t));
  const storageClass = "GLACIER" as "STANDARD";
  await assert.rejects(aws.pack(tree, TARGET, { storageClass }), /storageClass must be one of/);
  const tier = "expedited" as "bulk";
  await assert.rejects(aws.planRestore(TARGET, { tier }), /tier must be one of/);
  assert.equal(await server.send("trace"), "[]");
});
