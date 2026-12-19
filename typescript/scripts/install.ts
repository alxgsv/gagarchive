/**
 * Pack the built packages and install them for the tests, as a user would.
 *
 * Usage: node scripts/install.ts base|s3
 */
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { readJson, root, run } from "./tools.ts";

const variants: Record<string, string[]> = {
  base: ["gagarchive", "gagarchive-browser"],
  s3: ["gagarchive", "gagarchive-browser", "gagarchive-s3"],
};

function contents(directory: string): Map<string, string> {
  const files = readdirSync(directory, { recursive: true, withFileTypes: true });
  return new Map(
    files
      .filter((file) => file.isFile())
      .map((file) => {
        const path = join(file.parentPath, file.name);
        const digest = createHash("sha256").update(readFileSync(path)).digest("hex");
        return [path.slice(directory.length + 1), digest];
      }),
  );
}

export function install(variant: string): void {
  const names = variants[variant];
  if (!names) throw new Error(`expected ${Object.keys(variants).join(", ")}`);
  const tarballs = join(root, "target/npm");
  rmSync(tarballs, { recursive: true, force: true });
  mkdirSync(tarballs, { recursive: true });
  // npm would keep an older build with the same version number.
  rmSync(join(root, "tests/node_modules"), { recursive: true, force: true });

  const files = names.map((name) => {
    run("npm", ["pack", `./packages/${name}`, "--silent", `--pack-destination=${tarballs}`]);
    return join(tarballs, `${name}-${readJson(`packages/${name}/package.json`).version}.tgz`);
  });
  const flags = ["--offline", "--no-save", "--no-package-lock", "--no-audit", "--no-fund"];
  run("npm", ["install", "--prefix", "tests", ...flags, ...files]);

  for (const name of names) {
    const built = contents(join(root, "packages", name));
    const installed = contents(join(root, "tests/node_modules", name));
    for (const [path, digest] of installed) {
      if (built.get(path) !== digest) throw new Error(`${name}/${path} is not the fresh build`);
    }
    console.log(`installed ${name}: ${installed.size} files`);
  }
}

if (process.argv[1] === import.meta.filename) install(process.argv[2] ?? "");
