/** A file or a directory. Sizes, offsets and times are exact. */
export interface Entry {
  readonly path: string;
  readonly kind: "file" | "directory";
  readonly codec: "store" | "zstd";
  /** Unix permission bits, or null when unknown. */
  readonly mode: number | null;
  /** Nanoseconds since the Unix epoch, or null when unknown. */
  readonly mtimeNs: bigint | null;
  readonly dataOffset: bigint;
  readonly storedSize: bigint;
  readonly originalSize: bigint;
  /** SHA-256 of the file. Zeros for directories. */
  readonly contentDigest: Uint8Array;
}

export interface ArchiveInfo {
  /** UUID of the archive, shared with its detached index. */
  readonly archiveId: string;
  readonly archiveSize: bigint;
  readonly indexSize: bigint;
  readonly entryCount: bigint;
  readonly pageCount: bigint;
}

/** Entries in columns. See Batch in crates/common/src/reader.rs. */
export interface Columns {
  paths: string[];
  numbers: BigUint64Array;
  flags: Uint32Array;
  digests: Uint8Array;
}

const UNKNOWN_MODE = 0xffff;
const UNKNOWN_TIME = -(2n ** 63n);

export function decodeEntries({ paths, numbers, flags, digests }: Columns): Entry[] {
  return paths.map((path, i) => {
    const flag = flags[i]!;
    const mode = flag & 0xffff;
    const mtimeNs = BigInt.asIntN(64, numbers[i * 4 + 3]!);
    return {
      path,
      kind: flag & 0x10000 ? "directory" : "file",
      codec: flag & 0x20000 ? "zstd" : "store",
      mode: mode === UNKNOWN_MODE ? null : mode,
      mtimeNs: mtimeNs === UNKNOWN_TIME ? null : mtimeNs,
      dataOffset: numbers[i * 4]!,
      storedSize: numbers[i * 4 + 1]!,
      originalSize: numbers[i * 4 + 2]!,
      contentDigest: digests.slice(i * 32, i * 32 + 32),
    };
  });
}

/** Decode a batch that is known to hold one entry. */
export function decodeEntry(columns: Columns): Entry {
  return decodeEntries(columns)[0]!;
}

export function decodeInfo(id: Uint8Array, sizes: BigUint64Array): ArchiveInfo {
  const hex = Array.from(id, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return {
    archiveId: hex.replace(/^(.{8})(.{4})(.{4})(.{4})/, "$1-$2-$3-$4-"),
    archiveSize: sizes[0]!,
    indexSize: sizes[1]!,
    entryCount: sizes[2]!,
    pageCount: sizes[3]!,
  };
}

/** An exact integer. Numbers above 2^53 have already lost precision. */
export function integer(name: string, value: number | bigint, min: bigint, max: bigint): bigint {
  if (typeof value !== "bigint" && !Number.isSafeInteger(value)) {
    throw new TypeError(`${name} must be a bigint or a safe integer`);
  }
  const exact = BigInt(value);
  if (exact < min || exact > max) {
    throw new RangeError(`${name} must be between ${min} and ${max}`);
  }
  return exact;
}

const MAX = 2n ** 64n - 1n;

export function size(name: string, value: number | bigint): bigint {
  return integer(name, value, 0n, MAX);
}

/** Optional counterpart of size(). */
export function limit(name: string, value: number | bigint | undefined): bigint | undefined {
  return value === undefined ? undefined : size(name, value);
}

/** A number that fits the 32 bits it is sent in. */
export function count(name: string, value: number, min: number, max: number): number {
  return Number(integer(name, value, BigInt(min), BigInt(max)));
}

/**
 * Archive paths are UTF-8. A lone surrogate has no encoding and would be
 * replaced silently, so that a lookup could find a different entry.
 */
export function text(name: string, value: string): string {
  if (typeof value !== "string") throw new TypeError(`${name} must be a string`);
  if (!value.isWellFormed()) throw new TypeError(`${name} must be well-formed Unicode`);
  return value;
}

/**
 * Compare archive paths as the format orders them, by their UTF-8 bytes.
 * The default order of JavaScript compares UTF-16 units and differs for
 * characters above U+FFFF.
 */
export function comparePaths(a: string, b: string): number {
  const length = Math.min(a.length, b.length);
  for (let i = 0; i < length; i++) {
    const x = a.charCodeAt(i);
    const y = b.charCodeAt(i);
    if (x === y) continue;
    // Surrogates stand for characters above all others.
    const high = (unit: number) => unit >= 0xd800 && unit <= 0xdfff;
    if (high(x) !== high(y)) return high(x) ? 1 : -1;
    return x < y ? -1 : 1;
  }
  return Math.sign(a.length - b.length);
}
