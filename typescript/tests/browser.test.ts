/** The portable suite in a real browser, against the installed package. */
import assert from "node:assert/strict";
import { createReadStream, existsSync, mkdirSync, readFileSync } from "node:fs";
import { extname, join } from "node:path";
import { after, before, describe, test } from "node:test";
import { setTimeout } from "node:timers/promises";
import { type Plugin, build } from "esbuild";
import type * as Package from "gagarchive-browser";
import { type Browser, type Page, type Request, chromium } from "playwright-core";
import { ArchiveServer, listen } from "./server.ts";
import { browserCases, remoteCases } from "./suite/fetch.ts";
import { cases } from "./suite/format.ts";
import { load, root, vectors } from "./support.ts";

const installed = join(root, "typescript/tests/node_modules/gagarchive-browser");
const output = join(root, "typescript/target/browser");

const types: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript",
  ".json": "application/json",
  ".wasm": "application/wasm",
};

/** Serve the page. Archives for the remote cases come from another origin. */
function servePage(archives: string) {
  const policy = [
    "default-src 'none'",
    "script-src 'self' 'wasm-unsafe-eval'",
    `connect-src 'self' ${archives}`,
  ].join("; ");
  return listen(async (request, response) => {
    const { pathname } = new URL(request.url!, "http://localhost");
    const headers = {
      "Content-Type": types[extname(pathname)] ?? "application/octet-stream",
      "Content-Security-Policy": policy,
    };
    if (pathname === "/page.html") {
      response.writeHead(200, headers);
      response.end('<!doctype html><script type="module" src="/output/main.js"></script>');
      return;
    }
    if (["/vectors/large.gga", "/vectors/zeros.gga"].includes(pathname)) {
      response.writeHead(200, headers).end(await load(pathname.slice("/vectors/".length)));
      return;
    }
    const [, directory, ...rest] = pathname.split("/");
    const base = { package: installed, output, vectors }[directory!];
    const path = base && join(base, ...rest);
    if (!path?.startsWith(base!) || !existsSync(path)) {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200, headers);
    createReadStream(path).pipe(response);
  });
}

/** Load the installed files as they are, without bundling them. */
const external: Plugin = {
  name: "installed",
  setup(build) {
    const { exports } = JSON.parse(readFileSync(join(installed, "package.json"), "utf8"));
    build.onResolve({ filter: /^gagarchive-browser$/ }, () => ({
      path: exports["."].replace(".", "/package"),
      external: true,
    }));
  },
};

describe("chrome", () => {
  let browser: Browser;
  let page: Page;
  let archives: ArchiveServer;
  let site: Awaited<ReturnType<typeof servePage>>;
  const problems: string[] = [];

  before(async () => {
    mkdirSync(output, { recursive: true });
    const common = { bundle: true, format: "esm", target: "es2022" } as const;
    const entry = join(root, "typescript/tests/browser/main.ts");
    const outfile = join(output, "main.js");
    await build({ ...common, entryPoints: [entry], outfile, plugins: [external] });
    archives = await ArchiveServer.start();
    site = await servePage(archives.origin);
    browser = await chromium.launch({ channel: "chrome" });
    console.log(`# chrome ${browser.version()}`);
    page = await browser.newPage();
    page.on("pageerror", (error) => problems.push(String(error)));
    await page.goto(`${site.origin}/page.html`);
    await page.waitForFunction("globalThis.run");
  });

  after(async () => {
    await browser?.close();
    await archives?.stop();
    await site?.stop();
  });

  for (const title of Object.keys({ ...cases, ...remoteCases, ...browserCases })) {
    test(title, { timeout: 60_000 }, async () => {
      await page.evaluate(
        ([title, origin]) =>
          (globalThis as unknown as { run: (...args: string[]) => Promise<void> }).run(
            title!,
            origin!,
          ),
        [title, archives.origin],
      );
    });
  }

  test("the network trace of the browser has only bounded transfers", async () => {
    const trace: unknown[][] = [];
    const record = async (request: Request) => {
      const url = new URL(request.url());
      if (url.origin !== archives.origin || request.method() !== "GET") return;
      const response = await request.response();
      const { range } = await request.allHeaders();
      // The browser gives up on a body in the same way as on a lost one.
      const size = request.failure() ? "aborted" : (await request.sizes()).responseBodySize;
      trace.push([url.pathname, range, response?.status(), size]);
    };
    const pending: Promise<void>[] = [];
    const listen = (request: Request) => void pending.push(record(request));
    page.on("requestfinished", listen);
    page.on("requestfailed", listen);
    const status = await page.evaluate(async (origin) => {
      const { api } = globalThis as unknown as { api: typeof Package };
      const reader = await api.openArchive(await api.fetchSource(`${origin}/ok/large.gga`));
      await reader.read("large");
      return api.fetchSource(`${origin}/full/large.gga`).catch((error) => error.status);
    }, archives.origin);
    assert.equal(status, 200);
    await setTimeout(300);
    await Promise.all(pending);
    page.off("requestfinished", listen);
    page.off("requestfailed", listen);
    const [known, full] = ["/ok/large.gga", "/full/large.gga"].map((path) =>
      trace.filter((row) => row[0] === path).map((row) => row.slice(1)),
    );
    // The contents end inside the part that the first response delivered.
    const missing = (await load("large.gga")).length - 65536 - 32;
    assert.deepEqual(known, [
      ["bytes=-65536", 206, 65536],
      ["bytes=0-31", 206, 32],
      [`bytes=32-${missing + 31}`, 206, missing],
    ]);
    assert.deepEqual(full, [["bytes=-65536", 200, "aborted"]]);
  });

  test("the page has no unhandled errors", () => {
    if (problems.length > 0) throw new Error(problems.join("\n"));
  });
});
