/** Check the formatting of the Rust crates and run Clippy for every target. */
import { run } from "./tools.ts";
import { WASM, wasmEnvironment } from "./wasm.ts";

const clippy = (args: string[], env?: NodeJS.ProcessEnv) =>
  run("cargo", ["clippy", "--locked", ...args, "--", "-D", "warnings"], env);

run("cargo", ["fmt", "--all", "--", "--check"]);
clippy(["--workspace", "--exclude", "gaga-wasm"]);
clippy(["-p", "gaga-node", "--features", "s3"]);
clippy(["-p", "gaga-wasm", "--target", WASM], wasmEnvironment());
