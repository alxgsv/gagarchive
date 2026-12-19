/** What Cargo needs to compile for browsers. */
import { readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import { capture, program } from "./tools.ts";

export const WASM = "wasm32-unknown-unknown";

/**
 * Zstandard is C code. The compiler and archiver of Xcode cannot produce
 * WebAssembly objects. The archiver even succeeds with an empty library, and
 * the missing functions then turn into imports that no browser can satisfy.
 */
function compiler(): NodeJS.ProcessEnv {
  const llvm = (name: string) => [
    name,
    `/opt/homebrew/opt/llvm/bin/${name}`,
    `/usr/local/opt/llvm/bin/${name}`,
    ...[22, 21, 20, 19, 18, 17, 16, 15].map((version) => `${name}-${version}`),
  ];
  const ar = process.env[`AR_${WASM.replaceAll("-", "_")}`] ?? program(llvm("llvm-ar"));
  if (!ar) throw new Error("llvm-ar is required to build Zstandard for WebAssembly");
  const environment: NodeJS.ProcessEnv = { AR_wasm32_unknown_unknown: ar };
  if (process.env["CC_wasm32_unknown_unknown"] === undefined) {
    const targets = capture("clang", ["--print-targets"]);
    const clang = targets?.includes("wasm32") ? "clang" : program(llvm("clang").slice(1));
    if (!clang) throw new Error("clang with the wasm32 target is required");
    environment["CC_wasm32_unknown_unknown"] = clang;
  }
  return environment;
}

/** Without rustup there can be no precompiled standard library. Build it. */
function standardLibrary(): NodeJS.ProcessEnv {
  const sysroot = capture("rustc", ["--print", "sysroot"])!;
  const installed = capture("rustc", ["--print", "target-libdir", "--target", WASM]);
  try {
    if (installed && readdirSync(installed).some((name) => name.startsWith("libstd"))) return {};
  } catch {
    // The directory does not exist.
  }
  const linker = program([
    "wasm-ld",
    "/opt/homebrew/opt/lld/bin/wasm-ld",
    "/opt/homebrew/opt/lld@20/bin/wasm-ld",
    "/usr/local/opt/lld/bin/wasm-ld",
  ]);
  const source = join(sysroot, "lib/rustlib/src/rust/library/std");
  if (!linker || !statSync(source, { throwIfNoEntry: false })) {
    throw new Error(`install the target first: rustup target add ${WASM}`);
  }
  console.log(`building the standard library for ${WASM}`);
  return {
    RUSTC_BOOTSTRAP: "1",
    CARGO_UNSTABLE_BUILD_STD: "std,panic_abort",
    CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_LINKER: linker,
  };
}

export function wasmEnvironment(): NodeJS.ProcessEnv {
  return { ...compiler(), ...standardLibrary() };
}
