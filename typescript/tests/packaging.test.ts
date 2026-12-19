/** How the packages fit together, and what must stay out of them. */
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { type TestContext, test } from "node:test";
import { hasS3, root, temporary, vectors } from "./support.ts";

const workspace = join(root, "typescript");
const installed = join(workspace, "tests/node_modules");
const json = (path: string) => JSON.parse(readFileSync(path, "utf8"));
const cargo = (...args: string[]) =>
  execFileSync("cargo", args, { cwd: workspace, encoding: "utf8", maxBuffer: 1 << 26 });

/** Use the local API, then report what importing gagarchive/s3 says. */
function probe(directory: string): string {
  const code = `
    import { verify } from "gagarchive/app";
    await verify(process.argv[1]);
    await import("gagarchive/s3").then(
      () => console.log("loaded"),
      (error) => console.log(error.name + ": " + error.message),
    );`;
  const args = ["--input-type=module", "--eval", code, "--", join(vectors, "single.gga")];
  return execFileSync(process.execPath, args, { cwd: directory, encoding: "utf8" }).trim();
}

/** A project with gagarchive and possibly a second package. */
function project(t: TestContext, change?: (s3: string) => void): string {
  const directory = temporary(t);
  const modules = join(directory, "node_modules");
  cpSync(join(installed, "gagarchive"), join(modules, "gagarchive"), { recursive: true });
  if (change) {
    const s3 = join(modules, "gagarchive-s3");
    mkdirSync(join(s3, "native"), { recursive: true });
    cpSync(join(workspace, "packages/gagarchive-s3/package.json"), join(s3, "package.json"));
    change(s3);
  }
  return directory;
}

const { version } = json(join(workspace, "packages/gagarchive/package.json"));

test("all versions are the same and pinned to each other", () => {
  const packages = ["gagarchive", "gagarchive-s3", "gagarchive-browser"].map((name) =>
    json(join(workspace, "packages", name, "package.json")),
  );
  for (const item of packages) assert.equal(item.version, version, item.name);
  assert.deepEqual(packages[0].peerDependencies, { "gagarchive-s3": version });
  assert.deepEqual(packages[1].peerDependencies, { gagarchive: version });
  assert.ok(packages[0].peerDependenciesMeta["gagarchive-s3"].optional);
  for (const item of packages) assert.equal(item.dependencies, undefined);
  const manifest = readFileSync(join(workspace, "Cargo.toml"), "utf8");
  assert.equal(/^version = "(.+)"$/m.exec(manifest)![1], version);
});

test("local use works without S3, which says what to install", (t) => {
  assert.equal(
    probe(project(t)),
    `UnsupportedError: S3 support is not installed. Run npm install gagarchive-s3@${version}`,
  );
});

test("another version of the S3 package is not used", (t) => {
  const directory = project(t, (s3) => {
    writeFileSync(
      join(s3, "package.json"),
      JSON.stringify({ ...json(join(s3, "package.json")), version: "9.9.9" }),
    );
  });
  assert.equal(
    probe(directory),
    `UnsupportedError: gagarchive-s3 9.9.9 does not match gagarchive ${version}. ` +
      `Run npm install gagarchive-s3@${version}`,
  );
});

test("a broken S3 package leaves local use working", (t) => {
  const missing = /^UnsupportedError: gagarchive-s3 could not be loaded on \S+\. Reinstall it/;
  assert.match(probe(project(t, () => {})), missing);
  const [native] = readdirSync(join(installed, "gagarchive/native"));
  const broken = project(t, (s3) => writeFileSync(join(s3, "native", native!), "not a library"));
  assert.match(probe(broken), missing);
});

test("a module without S3 in the S3 package is not used for S3", (t) => {
  const native = join(workspace, "packages/gagarchive/native");
  const directory = project(t, (s3) => cpSync(native, join(s3, "native"), { recursive: true }));
  const expected = "UnsupportedError: gagarchive-s3 was built without S3 support. Reinstall it";
  assert.equal(probe(directory), expected);
});

test("exactly one native module is loaded", () => {
  const code = `
    await import("gagarchive/app");
    const { sharedObjects } = process.report.getReport();
    console.log(JSON.stringify(sharedObjects.filter((path) => path.endsWith(".node"))));`;
  const output = execFileSync(process.execPath, ["--input-type=module", "--eval", code], {
    cwd: join(workspace, "tests"),
    encoding: "utf8",
  });
  const loaded = JSON.parse(output) as string[];
  assert.equal(loaded.length, 1);
  assert.ok(loaded[0]!.includes(`node_modules/${hasS3 ? "gagarchive-s3" : "gagarchive"}/native/`));
});

test("CommonJS can require the package", () => {
  const code = `console.log(typeof require("gagarchive").openArchive)`;
  const args = ["--input-type=commonjs", "--eval", code];
  const options = { cwd: join(workspace, "tests"), encoding: "utf8" } as const;
  assert.equal(execFileSync(process.execPath, args, options).trim(), "function");
});

test("the browser package contains only the reader", () => {
  const files = readdirSync(join(installed, "gagarchive-browser"), { recursive: true }).map(String);
  assert.ok(!files.some((name) => name.endsWith(".node") || name.includes("dist/node")));
  for (const name of files.filter((name) => name.endsWith(".js"))) {
    const code = readFileSync(join(installed, "gagarchive-browser", name), "utf8");
    assert.doesNotMatch(code, /from "(?!\.)|\brequire\(|"node:/, name);
  }
  // The local job database, HTTP and AWS libraries belong to gaga-app.
  const tree = (...args: string[]) =>
    new Set(cargo("tree", "--locked", "--edges", "normal", "--prefix", "none", ...args)
      .split("\n")
      .map((line) => line.split(" ")[0]!));
  const wasm = tree("-p", "gaga-wasm", "--target", "wasm32-unknown-unknown");
  assert.ok(wasm.has("gaga-core") && wasm.has("zstd-sys"));
  const unwanted = /^(gaga-app|rusqlite|libsqlite3-sys|rustix|reqwest|hyper|napi|aws-.*)$/;
  assert.deepEqual([...wasm].filter((name) => unwanted.test(name)), []);
  const base = tree("-p", "gaga-node");
  assert.ok(base.has("rusqlite") && ![...base].some((name) => name.startsWith("aws-sdk")));
});

test("the codec is the same as in the other workspaces", () => {
  // A packing job resumes only with the version that started it.
  const versions = ["Cargo.lock", "python/Cargo.lock", "typescript/Cargo.lock"].map((path) =>
    readFileSync(join(root, path), "utf8").match(/name = "zstd-(?:sys|safe)"\nversion = ".+"/g),
  );
  assert.equal(versions[0]!.length, 2);
  assert.deepEqual(versions[1], versions[0]);
  assert.deepEqual(versions[2], versions[0]);
});
