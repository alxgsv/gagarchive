/** Run the examples of the README as they are written. */
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { build, transform } from "esbuild";
import { chromium } from "playwright-core";
import { pack } from "gagarchive/app";
import { ArchiveServer, type Cors, listen } from "./server.ts";
import { Server, hasS3, noise, root, script, snapshot, temporary } from "./support.ts";

const text = readFileSync(join(root, "typescript/README.md"), "utf8");

/** Code blocks of one language, with the heading of the section they are in. */
function blocks(language: string): { section: string; code: string }[] {
  let section = "";
  const found = [];
  for (const [, heading, name, code] of text.matchAll(
    /^## (.+)$|^```(\w+)\n([\s\S]*?)^```$/gm,
  )) {
    if (heading) section = heading;
    else if (name === language) found.push({ section, code: code! });
  }
  return found;
}

const examples = blocks("ts");
const browserSection = "Read a remote archive in a browser";
const select = (check: (section: string) => boolean) =>
  examples.filter(({ section }) => check(section)).map(({ code }) => code);
const inBrowser = select((section) => section === browserSection);
const cloud = select((section) => section === "Amazon S3");
const local = select((section) => section !== browserSection && section !== "Amazon S3");

function photos(directory: string): void {
  mkdirSync(join(directory, "photos/2024/summer"), { recursive: true });
  writeFileSync(join(directory, "photos/2024/summer/sea.jpg"), "sea");
  writeFileSync(join(directory, "photos/cover.jpg"), "cover");
  writeFileSync(join(directory, "photos/notes.txt"), "skip me");
}

test("every example is covered", () => {
  assert.deepEqual([local.length, inBrowser.length, cloud.length], [5, 5, 3]);
});

test("the examples pass the strict type check", () => {
  const directory = join(root, "typescript/tests/examples.tmp");
  mkdirSync(directory);
  try {
    writeFileSync(join(directory, "node.ts"), [...local, ...cloud].join("\n"));
    writeFileSync(join(directory, "browser.ts"), `${inBrowser.join("\n")}\nvoid signed;`);
    const config = {
      extends: "../tsconfig.json",
      // An example can leave its results unused.
      compilerOptions: { rootDir: "..", noUnusedLocals: false },
      include: ["*.ts"],
    };
    writeFileSync(join(directory, "tsconfig.json"), JSON.stringify(config));
    const compiler = join(root, "typescript/node_modules/typescript/bin/tsc");
    execFileSync(process.execPath, [compiler, "-p", directory], { stdio: "inherit" });
  } finally {
    rmSync(directory, { recursive: true });
  }
});

/** Run examples one after another in a directory that contains photos. */
async function run(directory: string, code: string): Promise<string[]> {
  const example = `process.chdir(process.argv[1]!);\n${code}\nconsole.log("the end");`;
  const lines = script((await transform(example, { loader: "ts" })).code, [directory]);
  const output = [];
  for (let line; (line = await lines.next()) !== "the end"; ) output.push(line);
  return output;
}

test("local examples", async (t) => {
  const directory = temporary(t);
  photos(directory);
  const check = `
    if (new TextDecoder().decode(data) !== "abc" || size !== 5) throw new Error("wrong data");`;
  const output = await run(directory, local.join("\n") + check);
  assert.ok(output.includes("5n entries") && output.includes("notes/cover.jpg file"));
  assert.ok(output.includes("3n null 1700000000123456789n"));
  const restored = Object.keys(snapshot(join(directory, "restored"))).sort();
  assert.deepEqual(restored, ["2024", "2024/summer", "2024/summer/sea.jpg", "cover.jpg"]);
  assert.ok(readFileSync(join(directory, "large.gga")).length > 0);
});

test("cloud examples", { skip: !hasS3 && "gagarchive-s3 is not installed" }, async (t) => {
  const server = await Server.start(t, "serve-upload");
  const directory = temporary(t);
  photos(directory);
  const config = join(directory, "config");
  const keys = ["aws_access_key_id = BACKUP", "aws_secret_access_key = fixture-only"];
  writeFileSync(config, ["[profile backup]", ...keys].join("\n"));
  Object.assign(process.env, { AWS_ENDPOINT_URL: server.url, AWS_CONFIG_FILE: config });
  const before = `
    import { Selection, extract } from "gagarchive/app";
    const selection = new Selection(["2024", "cover.jpg"]);`;
  const code = cloud.join("\n").replace("s3://my-archive/", "s3://photos/");
  const output = await run(directory, `${before}\n${code}`);
  assert.ok(output.some((line) => line.startsWith("would_request")));
  const original = snapshot(join(directory, "photos"));
  delete original["notes.txt"];
  assert.deepEqual(snapshot(join(directory, "restored-from-s3")), original);
  assert.match(await server.send("state"), /"BACKUP"/);
});

test("browser examples with the documented CORS rules", async (t) => {
  const directory = temporary(t);
  photos(directory);
  // Longer than the end of the archive that the first request fetches.
  writeFileSync(join(directory, "photos/2024/video.mp4"), noise(300_000));
  const archive = join(directory, "photos.gga");
  await pack(join(directory, "photos"), archive);

  const [rule] = JSON.parse(blocks("json")[0]!.code) as [Cors];
  let page = "";
  const site = await listen(async (request, response) => {
    if (request.url === "/api/archive-url") {
      signatures += 1;
      const { origin } = archives;
      response.end(`${origin}/signed/photos.gga?token=${signatures}`);
      return;
    }
    const isScript = request.url === "/page.js";
    const wasm = request.url?.endsWith(".wasm");
    const type = isScript ? "text/javascript" : wasm ? "application/wasm" : "text/html";
    response.writeHead(200, {
      "Content-Type": type,
      "Content-Security-Policy":
        "default-src 'self' blob:; connect-src *; script-src 'self' 'wasm-unsafe-eval'",
    });
    const module = "typescript/tests/node_modules/gagarchive-browser/dist/wasm/gaga_wasm_bg.wasm";
    if (wasm) response.end(readFileSync(join(root, module)));
    else if (isScript) response.end(page);
    else {
      response.end(
        `<!doctype html><img><button>Stop</button><input type="file">
         <script type="module" src="/page.js"></script>`,
      );
    }
  });
  t.after(site.stop);
  let signatures = 0;
  const archives = await ArchiveServer.start({
    files: { "photos.gga": new Uint8Array(readFileSync(archive)) },
    cors: { ...rule, AllowedOrigins: [site.origin] },
  });
  t.after(() => archives.stop());

  const [known, chosen, cancelled, immutable, signed] = inBrowser as [
    string,
    string,
    string,
    string,
    string,
  ];
  const replaced = immutable
    .replace("fetchSource(url)", `note(await fetchSource("${archives.origin}/replaced/photos.gga"))`)
    .replace("await note", "note");
  // The first address has expired by the time the second request is made.
  const code = `
    import { type FetchSource, initialize } from "gagarchive-browser";
    const etags: string[] = [];
    const note = (source: FetchSource) => (etags.push(source.etag), source);
    await initialize("/gaga_wasm_bg.wasm");
    ${known}
    await new Promise((resolve) => {
      document.querySelector("input")!.addEventListener("change", resolve, { once: true });
      document.title = "choose";
    });
    ${chosen}
    document.body.dataset["count"] = String(local.info.entryCount);
    ${cancelled}
    // The server replaces this object once it has been opened.
    ${replaced}
    document.body.dataset["etag"] = etags.join();
    ${signed}
    await fetch("${archives.origin}/_expire?before=2");
    await signed.verify();
    document.title = "done";`;
  const source = code.replace(
    "https://archives.example.com/photos.gga",
    `${archives.origin}/slow/photos.gga`,
  );
  const result = await build({
    stdin: { contents: source, loader: "ts", resolveDir: join(root, "typescript/tests") },
    bundle: true,
    format: "esm",
    platform: "browser",
    write: false,
    logLevel: "error",
  });
  page = result.outputFiles[0]!.text;
  // Nothing in the bundle may need Node.js.
  assert.doesNotMatch(page, /\brequire\(|"node:|\.node"|from ?"/);

  const browser = await chromium.launch({ channel: "chrome" });
  t.after(() => browser.close());
  const tab = await browser.newPage();
  const output: string[] = [];
  tab.on("console", (message) => void output.push(message.text()));
  tab.on("pageerror", (error) => void output.push(`uncaught ${error}`));
  await tab.goto(site.origin);
  const reached = async (title: string) => {
    await tab
      .waitForFunction((title) => document.title === title, title, { timeout: 20_000 })
      .catch(() => assert.fail(output.join("\n")));
  };
  await reached("choose");
  const loaded = tab.waitForFunction(() => document.querySelector("img")!.src);
  assert.match(String(await (await loaded).jsonValue()), /^blob:/);
  const requested = tab.waitForRequest((request) => request.url().includes("/slow/"));
  await tab.setInputFiles("input", archive);
  await requested;
  await tab.click("button");
  await reached("done");
  // Playwright cannot show the bigint that follows the path.
  assert.ok(output.some((line) => line.startsWith("2024/summer/sea.jpg ")), output.join("\n"));
  assert.equal(await tab.evaluate(() => document.body.dataset["count"]), "6");
  assert.equal(await tab.evaluate(() => document.body.dataset["etag"]), '"one","two"');
  assert.ok(output.includes("CancelledError no longer needed"), output.join("\n"));
  assert.ok(!output.some((line) => line.startsWith("uncaught")), output.join("\n"));
  assert.equal(signatures, 2);
});
