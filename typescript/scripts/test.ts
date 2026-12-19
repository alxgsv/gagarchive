/**
 * Install the built packages and test them.
 *
 * Usage: node scripts/test.ts base|s3 [arguments of node --test]
 */
import { readdirSync } from "node:fs";
import { join } from "node:path";
import { install } from "./install.ts";
import { root, run } from "./tools.ts";

const [variant = "", ...flags] = process.argv.slice(2);
install(variant);
run("cargo", ["build", "--locked", "-p", "gaga-js-interop"]);
for (const project of [".", "tests", "tests/types/node", "tests/types/browser"]) {
  run("node", ["node_modules/typescript/bin/tsc", "-p", `${project}/tsconfig.json`]);
}
const files = readdirSync(join(root, "tests"))
  .filter((name) => name.endsWith(".test.ts"))
  // Importing gagarchive/s3 fails by design without the second package.
  .filter((name) => variant === "s3" || name !== "s3.test.ts")
  .map((name) => `tests/${name}`);
run("node", ["--test", "--test-timeout=120000", ...flags, ...files]);
