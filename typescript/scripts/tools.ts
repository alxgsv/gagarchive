/** Helpers shared by the build and test scripts. */
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

export const root = join(import.meta.dirname, "..");

export function run(command: string, args: string[], env: NodeJS.ProcessEnv = {}): void {
  console.log(`> ${command} ${args.join(" ")}`);
  const { status, error } = spawnSync(command, args, {
    cwd: root,
    env: { ...process.env, ...env },
    stdio: "inherit",
  });
  if (error) throw error;
  if (status !== 0) throw new Error(`${command} failed`);
}

export function capture(command: string, args: string[]): string | undefined {
  const { status, stdout } = spawnSync(command, args, { cwd: root, encoding: "utf8" });
  return status === 0 ? stdout.trim() : undefined;
}

export function readJson(path: string) {
  return JSON.parse(readFileSync(join(root, path), "utf8"));
}

/** The first of these programs that exists, as a name or a path. */
export function program(candidates: string[]): string | undefined {
  return candidates.find((name) =>
    name.includes("/") ? existsSync(name) : capture(name, ["--version"]) !== undefined,
  );
}

/** Name of the native file, as in src/node/native.ts. */
export function platform(): string {
  const report = process.report.getReport() as { header: { glibcVersionRuntime?: string } };
  const musl = process.platform === "linux" && !report.header.glibcVersionRuntime;
  return `${process.platform}-${process.arch}${musl ? "-musl" : ""}`;
}
