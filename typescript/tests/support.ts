/** Fixtures for Node.js. Tests use the installed packages and Rust helpers. */
import assert from "node:assert/strict";
import { type ChildProcess, execFileSync, spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { readFile } from "node:fs/promises";
import { delimiter, join, relative, sep } from "node:path";
import { monitorEventLoopDelay } from "node:perf_hooks";
import { createInterface } from "node:readline";
import type { TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { createWriter } from "gagarchive";
import type { Context } from "./suite/format.ts";

export const root = fileURLToPath(new URL("../..", import.meta.url));
export const vectors = join(root, "tests/vectors");
export const hasS3 = existsSync(join(root, "typescript/tests/node_modules/gagarchive-s3"));
export const manifest = JSON.parse(
  readFileSync(join(vectors, "manifest.json"), "utf8"),
) as Context["manifest"];

// Neither the command line nor real AWS settings may influence a test.
for (const directory of (process.env["PATH"] ?? "").split(delimiter)) {
  if (existsSync(join(directory, "gaga"))) throw new Error("remove gaga from PATH");
}
for (const name of Object.keys(process.env)) if (name.startsWith("AWS_")) delete process.env[name];
process.env["AWS_CONFIG_FILE"] = join(root, "typescript/missing");
process.env["AWS_SHARED_CREDENTIALS_FILE"] = join(root, "typescript/missing");
process.env["AWS_EC2_METADATA_DISABLED"] = "true";

/** A file that does not compress, so that it has many blocks. */
export function noise(length: number, seed = "noise"): Uint8Array {
  const parts = [];
  for (let i = 0; i * 32 < length; i++) {
    parts.push(createHash("sha256").update(`${seed}${i}`).digest());
  }
  return new Uint8Array(Buffer.concat(parts).subarray(0, length));
}

let large: Promise<Uint8Array> | undefined;

async function writeLarge(): Promise<Uint8Array> {
  const parts: Uint8Array[] = [];
  const writer = await createWriter((bytes) => void parts.push(bytes));
  const mtimeNs = 1_700_000_000_123_456_789n;
  await writer.addFile("large", noise(3_000_001), { codec: "store", mtimeNs });
  await writer.finish();
  return new Uint8Array(Buffer.concat(parts));
}

let zeros: Promise<Uint8Array> | undefined;

async function writeZeros(): Promise<Uint8Array> {
  const parts: Uint8Array[] = [];
  const writer = await createWriter((bytes) => void parts.push(bytes));
  const block = new Uint8Array(1 << 20);
  await writer.addFile("zeros", Array<Uint8Array>(256).fill(block));
  await writer.finish();
  return new Uint8Array(Buffer.concat(parts));
}

export async function load(name: string): Promise<Uint8Array> {
  if (name === "large.gga") return (large ??= writeLarge());
  if (name === "zeros.gga") return (zeros ??= writeZeros());
  return new Uint8Array(readFileSync(join(vectors, name)));
}

/** A directory of its own for one test. */
export function temporary(t: TestContext): string {
  const base = join(root, "typescript/target/tmp");
  mkdirSync(base, { recursive: true });
  const directory = realpathSync(mkdtempSync(join(base, "test-")));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
}

/** The same files as in python/tests, with unusual names and an exact time. */
export function makeTree(directory: string): string {
  const tree = join(directory, "photos");
  mkdirSync(join(tree, "2024/empty"), { recursive: true });
  writeFileSync(join(tree, "2024/birthday.jpg"), "*".repeat(150_000));
  writeFileSync(join(tree, "2024/[a]*"), "literal");
  writeFileSync(join(tree, "2024-"), "abc");
  writeFileSync(join(tree, "🐣"), "");
  chmodSync(join(tree, "2024-"), 0o640);
  return tree;
}

export const treePaths = ["2024", "2024-", "2024/[a]*", "2024/birthday.jpg", "2024/empty", "🐣"];

/** Incompressible files of 1 MiB, enough to interrupt. */
export function makeBig(directory: string, files: number): string {
  const big = join(directory, "big");
  mkdirSync(big);
  const block = randomBytes(1 << 20);
  for (let i = 0; i < files; i++) writeFileSync(join(big, String(i).padStart(3, "0")), block);
  return big;
}

/** Contents, permission bits and exact modification times. */
export function snapshot(directory: string): Record<string, unknown[]> {
  const result: Record<string, unknown[]> = {};
  const files = readdirSync(directory, { recursive: true, withFileTypes: true });
  for (const file of files) {
    const path = join(file.parentPath, file.name);
    const stat = statSync(path, { bigint: true });
    const data = file.isFile()
      ? createHash("sha256").update(readFileSync(path)).digest("hex")
      : null;
    const name = relative(directory, path).replaceAll(sep, "/");
    result[name] = [data, stat.mode & 0o777n, stat.mtimeNs];
  }
  return result;
}

const helper = process.env["GAGA_INTEROP"] ?? join(root, "typescript/target/debug/gaga-js-interop");

/** Run the Rust helper, which uses only the public Rust API. */
export function interop(...args: string[]): string {
  return execFileSync(helper, args, { encoding: "utf8", maxBuffer: 1 << 26 });
}

export interface Row {
  path_hex: string;
  kind: string;
  codec: string;
  mode: number | null;
  mtime_ns: number | null;
  sha256: string | null;
}

/** Verify an archive with the Rust library and list what it contains. */
export function checkInRust(archive: string, ...index: string[]): Row[] {
  const lines = interop("check", archive, ...index).trim();
  return lines === "" ? [] : lines.split("\n").map((line) => JSON.parse(line) as Row);
}

/** Lines of a child process, read on demand. */
export class Lines {
  readonly child: ChildProcess;
  readonly #lines: AsyncIterator<string>;

  constructor(child: ChildProcess) {
    this.child = child;
    this.#lines = createInterface({ input: child.stdout! })[Symbol.asyncIterator]();
  }

  async next(): Promise<string> {
    const { done, value } = await this.#lines.next();
    if (done) throw new Error("the child process has stopped");
    return value;
  }

  async kill(): Promise<void> {
    const closed = new Promise((resolve) => this.child.once("close", resolve));
    this.child.kill("SIGKILL");
    await closed;
  }
}

/** A loopback fixture that is controlled through its standard input. */
export class Server {
  readonly url: string;
  readonly #lines: Lines;

  private constructor(lines: Lines, url: string) {
    this.#lines = lines;
    this.url = url;
  }

  static async start(t: TestContext, ...args: string[]): Promise<Server> {
    const lines = new Lines(spawn(helper, args, { stdio: ["pipe", "pipe", "inherit"] }));
    const server = new Server(lines, await lines.next());
    t.after(() => server.stop());
    return server;
  }

  async send(...words: (string | number)[]): Promise<string> {
    this.#lines.child.stdin!.write(`${words.join(" ")}\n`);
    return this.#lines.next();
  }

  environment(key = "TEST"): Record<string, string> {
    return {
      AWS_ENDPOINT_URL: this.url,
      AWS_ACCESS_KEY_ID: key,
      AWS_SECRET_ACCESS_KEY: "fixture-only",
      AWS_MAX_ATTEMPTS: "1",
    };
  }

  async stop(): Promise<void> {
    if (this.#lines.child.exitCode === null && this.#lines.child.signalCode === null) {
      await this.#lines.kill();
    }
  }
}

/** Set variables of this process until the end of a test. */
export function setEnvironment(t: TestContext, values: Record<string, string | undefined>): void {
  for (const [name, value] of Object.entries(values)) {
    const before = process.env[name];
    const set = (text: string | undefined) => {
      if (text === undefined) delete process.env[name];
      else process.env[name] = text;
    };
    set(value);
    t.after(() => set(before));
  }
}

/** Run a module in a new process that uses the same installed packages. */
export function script(code: string, args: string[], env: Record<string, string> = {}): Lines {
  const command = ["--input-type=module", "--eval", code, "--", ...args];
  const child = spawn(process.execPath, command, {
    cwd: join(root, "typescript/tests"),
    env: { ...process.env, ...env },
    stdio: ["pipe", "pipe", "inherit"],
  });
  return new Lines(child);
}

/**
 * Keep using the event loop and the thread pool while something else runs.
 * Call the result to stop and to check that nothing was in the way.
 */
export function watchEventLoop(): () => Promise<void> {
  const delay = monitorEventLoopDelay({ resolution: 1 });
  const started = performance.now();
  let files = 0;
  let done = false;
  delay.enable();
  const work = (async () => {
    while (!done) {
      await readFile(join(vectors, "single.gga"));
      files += 1;
      await setImmediate();
    }
  })();
  return async () => {
    delay.disable();
    done = true;
    await work;
    const elapsed = performance.now() - started;
    const longest = delay.max / 1e6;
    assert.ok(files > 20, `only ${files} files were read in ${elapsed} ms`);
    // A busy machine can delay a timer. Work on the event loop takes longer.
    assert.ok(longest < 250, `the event loop stopped for ${longest} of ${elapsed} ms`);
  };
}
