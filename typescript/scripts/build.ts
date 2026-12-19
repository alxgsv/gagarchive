/**
 * Build the packages into packages/.
 *
 * Usage: node scripts/build.ts [browser] [node] [s3] [types] [--debug]
 *
 * Without a name everything is built. "types" only compiles TypeScript, for
 * the browser too once its WebAssembly module has been built.
 */
import {
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { platform, root, run } from "./tools.ts";
import { WASM, wasmEnvironment } from "./wasm.ts";

const args = process.argv.slice(2);
const debug = args.includes("--debug");
const chosen = args.filter((arg) => !arg.startsWith("--"));
const wanted = (name: string) => chosen.length === 0 || chosen.includes(name);
const path = (...parts: string[]) => join(root, ...parts);

function fresh(directory: string): string {
  rmSync(path(directory), { recursive: true, force: true });
  mkdirSync(path(directory), { recursive: true });
  return path(directory);
}

function buildWasm(): void {
  const build = ["build", "--locked", "-p", "gaga-wasm", "--profile", "wasm", "--target", WASM];
  run("cargo", build, wasmEnvironment());
  const generated = fresh("src/wasm");
  const compiled = path("target", WASM, "wasm/gaga_wasm.wasm");
  // The generator comes from the same lockfile and always matches.
  run("cargo", ["run", "--locked", "-q", "-p", "gaga-bindgen", "--", compiled, generated]);

  const bytes = readFileSync(join(generated, "gaga_wasm_bg.wasm"));
  const foreign = WebAssembly.Module.imports(new WebAssembly.Module(bytes)).filter(
    ({ module }) => module !== "./gaga_wasm_bg.js",
  );
  if (foreign.length > 0) {
    throw new Error(`unresolved imports: ${foreign.map(({ name }) => name).join(", ")}`);
  }

  console.log(`gaga_wasm_bg.wasm: ${bytes.length} bytes`);
}

function buildBrowser(): void {
  const generated = path("src/wasm");
  const dist = fresh("packages/gagarchive-browser/dist");
  run("node", ["node_modules/typescript/bin/tsc", "-p", "tsconfig.browser.json"]);
  // The declarations describe internals that the public ones do not mention.
  const filter = (name: string) => !name.endsWith(".d.ts");
  cpSync(generated, join(dist, "wasm"), { recursive: true, filter });
}

/**
 * Describe the native module from what its macros recorded, so that the
 * compiler checks src/node against the functions that really exist.
 */
function declarations(folder: string): string {
  const text = readFileSync(join(folder, "gaga-node"), "utf8");
  const items: { kind: string; name: string; js_doc: string; def: string }[] = text
    .trimEnd()
    .split("\n")
    .map((line) => JSON.parse(line));
  const indent = (body: string) =>
    body.replace(/^ *(?=(\S))/gm, (_, first) => (first === "*" ? "   " : "  "));
  const blocks = items.flatMap(({ kind, name, js_doc: doc, def }) => {
    switch (kind) {
      case "fn":
        return `${doc}export declare ${def}`;
      case "interface": {
        // Rust does not distinguish a missing property from an undefined one.
        const body = indent(def).replace(/(\w+\?: .*)$/gm, "$1 | undefined");
        return `${doc}export interface ${name} {\n${body}\n}`;
      }
      case "struct": {
        const methods = items.find((item) => item.kind === "impl" && item.name === name)?.def ?? "";
        const factory = methods.includes(" constructor(") ? "" : "  private constructor()\n";
        return `${doc}export declare class ${name} {\n${factory}${indent(methods)}\n}`;
      }
      default:
        return [];
    }
  });
  const head = "// Generated from crates/native by scripts/build.ts. Do not edit.\n";
  return [head, ...blocks.sort(order)].join("\n") + "\n";
}

// Macros can run in any order. Keep the file stable.
const order = (a: string, b: string) => {
  const name = (block: string) => /(?:class|interface|function) (\w+)/.exec(block)![1]!;
  return name(a) < name(b) ? -1 : 1;
};

function buildNative(variant: "node" | "s3"): void {
  const types = path("target/types", variant);
  mkdirSync(types, { recursive: true });
  const build = ["build", "--locked", "-p", "gaga-node"];
  if (variant === "s3") build.push("--features", "s3");
  if (!debug) build.push("--release");
  run("cargo", build, { NAPI_TYPE_DEF_TMP_FOLDER: types });

  const prefix = process.platform === "win32" ? "" : "lib";
  const suffix = process.platform === "darwin" ? "dylib" : "so";
  const name = variant === "s3" ? "gagarchive-s3" : "gagarchive";
  const output = join(fresh(`packages/${name}/native`), `${platform()}.node`);
  copyFileSync(path("target", debug ? "debug" : "release", `${prefix}gaga_node.${suffix}`), output);
  console.log(`${name}: ${statSync(output).size} bytes`);

  // The variant with S3 has everything. Review its changes like any source.
  if (variant === "s3") writeFileSync(path("src/node/binding.d.ts"), declarations(types));
}

function buildNode(): void {
  const dist = fresh("packages/gagarchive/dist");
  run("node", ["node_modules/typescript/bin/tsc", "-p", "tsconfig.node.json"]);
  copyFileSync(path("src/node/binding.d.ts"), join(dist, "node/binding.d.ts"));
}

// npm shows the file that is inside each package.
for (const name of ["gagarchive", "gagarchive-s3", "gagarchive-browser"]) {
  copyFileSync(path("README.md"), path("packages", name, "README.md"));
}
if (wanted("s3")) buildNative("s3");
if (wanted("node")) buildNative("node");
if (wanted("s3") || wanted("node") || wanted("types")) buildNode();
if (wanted("browser")) buildWasm();
if (wanted("browser") || (wanted("types") && existsSync(path("src/wasm")))) buildBrowser();
