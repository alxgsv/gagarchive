/** The portable suite against the native module and against WebAssembly. */
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { after, describe, test } from "node:test";
import { fileURLToPath } from "node:url";
import * as native from "gagarchive";
import * as browser from "gagarchive-browser";
import { ArchiveServer } from "./server.ts";
import { remoteCases } from "./suite/fetch.ts";
import { type Api, cases } from "./suite/format.ts";
import { load, manifest, noise } from "./support.ts";

const wasm = fileURLToPath(import.meta.resolve("gagarchive-browser/gaga_wasm_bg.wasm"));
const { instantiate } = WebAssembly;
let memory: WebAssembly.Memory;
WebAssembly.instantiate = async (module: BufferSource | WebAssembly.Module, imports) => {
  const result = await instantiate(module as BufferSource, imports);
  // Node.js can load its own HTTP parser meanwhile, from a compiled module.
  if (!(module instanceof WebAssembly.Module)) {
    memory = result.instance.exports["memory"] as WebAssembly.Memory;
  }
  return result as never;
};
await browser.initialize(new Uint8Array(readFileSync(wasm)));
WebAssembly.instantiate = instantiate;

const server = await ArchiveServer.start();
after(() => server.stop());
const { origin } = server;

// Classes with private fields are nominal, although both packages agree.
const implementations: Record<string, Api> = {
  native: native as unknown as Api,
  wasm: browser,
};
for (const [name, api] of Object.entries(implementations)) {
  describe(name, () => {
    for (const [title, run] of Object.entries({ ...cases, ...remoteCases })) {
      test(title, { timeout: 60_000 }, () => run({ api, load, manifest, origin }));
    }
  });
}

describe("WebAssembly on the thread of the page", () => {
  test("a stream does not collect a compressed block in memory", async () => {
    const reader = await browser.openArchive(await load("zeros.gga"));
    let length = 0;
    for await (const part of await reader.stream("zeros")) length += part.length;
    assert.equal(length, 1 << 28);
    // This memory never shrinks, so the limit covers all earlier tests as well.
    const { byteLength } = memory.buffer;
    console.log(`# ${byteLength >> 10} KiB of WebAssembly memory`);
    assert.ok(byteLength < 1 << 25, `${byteLength} bytes of WebAssembly memory`);
  });

  test("work on bytes in memory leaves time for the page", async () => {
    const parts: Uint8Array[] = [];
    const writer = await native.createWriter((bytes) => void parts.push(bytes));
    const block = noise(1 << 20);
    await writer.addFile("a", Array<Uint8Array>(64).fill(block), { codec: "store" });
    await writer.finish();
    const reader = await browser.openArchive(new Uint8Array(Buffer.concat(parts)));
    const controller = new AbortController();
    setTimeout(() => controller.abort());
    await assert.rejects(reader.verify({ signal: controller.signal }), browser.CancelledError);
  });
});
