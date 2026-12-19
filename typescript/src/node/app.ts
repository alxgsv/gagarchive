/**
 * Complete workflows for local directories and archives.
 *
 * @packageDocumentation
 */
import type { OperationOptions } from "../shared/operation.js";
import type { ListOptions, ReadLimits } from "../shared/reader.js";
import { type ArchiveInfo, type Entry, count, decodeEntries, limit, text } from "../shared/values.js";
import type * as Binding from "./binding.js";
import { call, native } from "./native.js";
import { type PathLike, optionalPath, path } from "./paths.js";
import { limits as readLimits } from "./reader.js";
import { type Progress, type TaskOptions, listing, task } from "./task.js";

export type { OperationOptions } from "../shared/operation.js";
export type { ListOptions, ReadLimits } from "../shared/reader.js";
export type { ArchiveInfo, Entry } from "../shared/values.js";
export type { PathLike } from "./paths.js";
export type { Progress, TaskOptions } from "./task.js";

export interface Limits extends ReadLimits {
  /** Entries to process. Unlimited by default. */
  maxEntries?: number | bigint | undefined;
}

/** @internal */
export function convertLimits(limits: Limits = {}): Binding.Limits {
  return { ...readLimits(limits), maxEntries: limit("maxEntries", limits.maxEntries) };
}

/** @internal */
export function choice<T extends string>(name: string, value: T, allowed: readonly T[]): T {
  if (!allowed.includes(value)) {
    throw new TypeError(`${name} must be one of ${allowed.join(", ")}`);
  }
  return value;
}

/** A set of entries. A selected directory includes everything below it. */
export class Selection {
  #native: Binding.Selection;

  /**
   * Select by glob patterns, as the command line does: `*` and `?` stay within
   * one name, `**` crosses directories. Use Selection.literal for exact names.
   */
  constructor(patterns: Iterable<string>) {
    this.#native = createSelection(patterns, false);
  }

  /** Select exactly these paths, with no special characters. */
  static literal(paths: Iterable<string>): Selection {
    const selection = new Selection([]);
    selection.#native = createSelection(paths, true);
    return selection;
  }

  /** @internal */
  static unwrap(selection: Selection | undefined): Binding.Selection | undefined {
    if (selection === undefined) return undefined;
    if (!(selection instanceof Selection)) throw new TypeError("expected a Selection");
    return selection.#native;
  }
}

function createSelection(values: Iterable<string>, literal: boolean): Binding.Selection {
  // Iterating a string would select each of its characters.
  if (typeof values === "string") throw new TypeError("expected an array of archive paths");
  const paths = Array.from(values, (value) => text("path", value));
  return call(() => new native.Selection(paths, literal));
}

export interface LocalOptions {
  /** Ignore a detached index next to the archive. */
  embeddedOnly?: boolean | undefined;
}

export interface HttpOptions extends OperationOptions {
  /** A detached index to match against the archive. */
  indexUrl?: string | URL | undefined;
  /** Bytes to request from the end first, from 64 to 1 MiB. Default 64. */
  suffixBytes?: number | undefined;
  /** For connecting and for each read, at most an hour. Default 30,000. */
  timeoutMs?: number | undefined;
  /** Further attempts at each request, at most 3. Default 1. */
  retries?: number | undefined;
}

/** A location of an archive. Remote objects are pinned to one version. */
export class Source {
  readonly #native: Binding.Source;

  private constructor(source: Binding.Source) {
    this.#native = source;
  }

  /** @internal */
  static wrap(source: Binding.Source): Source {
    return new Source(source);
  }

  /** @internal */
  static unwrap(archive: Archive): Binding.Source {
    return (archive instanceof Source ? archive : Source.local(archive)).#native;
  }

  static local(archive: PathLike, options: LocalOptions = {}): Source {
    const { embeddedOnly = false } = options;
    return Source.wrap(new native.Source(path("archive", archive), Boolean(embeddedOnly)));
  }

  /** Open an archive or index over HTTP(S), with transfers in native code. */
  static async http(url: string | URL, options: HttpOptions = {}): Promise<Source> {
    const { indexUrl, suffixBytes, timeoutMs, retries } = options;
    const settings: Binding.HttpOptions = {
      suffixBytes:
        suffixBytes === undefined ? undefined : count("suffixBytes", suffixBytes, 64, 1 << 20),
      timeoutMs:
        timeoutMs === undefined ? undefined : count("timeoutMs", timeoutMs, 1, 3_600_000),
      retries: retries === undefined ? undefined : count("retries", retries, 0, 3),
    };
    const index = indexUrl === undefined ? undefined : text("indexUrl", String(indexUrl));
    const archive = text("url", String(url));
    return Source.wrap(
      await task(options, (session) => native.openHttp(session, archive, index, settings)),
    );
  }
}

/** A path, which can have a detached index next to it, or a Source. */
export type Archive = PathLike | Source;

export interface PackOptions extends TaskOptions {
  /** Also write a detached index next to the archive. */
  index?: boolean | undefined;
  /** Default "auto", which stores files that do not shrink. */
  compression?: "auto" | "store" | "zstd" | undefined;
  /** Ceiling for the temporary file inventory. */
  maxInventoryBytes?: number | bigint | undefined;
  limits?: Limits | undefined;
}

/** @internal */
export function packSettings(options: Omit<PackOptions, "onProgress">): Binding.PackSettings {
  const { compression = "auto", index = false } = options;
  return {
    index: Boolean(index),
    compression: choice("compression", compression, ["auto", "store", "zstd"]),
    maxInventoryBytes: limit("maxInventoryBytes", options.maxInventoryBytes),
    limits: convertLimits(options.limits),
  };
}

export interface PackReport {
  readonly archiveId: string;
  readonly archiveSize: bigint;
  readonly indexSize: bigint;
  readonly entries: bigint;
}

/** Pack a directory or file. The archive appears only once it is complete. */
export async function pack(
  source: PathLike,
  destination: PathLike,
  options: PackOptions = {},
): Promise<PackReport> {
  const from = path("source", source);
  const to = path("destination", destination);
  const settings = packSettings(options);
  return task(options, (session) => native.pack(session, from, to, settings));
}

export interface ReadOptions extends TaskOptions {
  limits?: Limits | undefined;
}

export interface IndexReport {
  readonly destination: string;
  readonly info: ArchiveInfo;
}

/** Save a detached index, by default next to a local archive. */
export async function buildIndex(
  archive: Archive,
  destination?: PathLike,
  options: ReadOptions = {},
): Promise<IndexReport> {
  const source = Source.unwrap(archive);
  const to = optionalPath("destination", destination);
  const limits = convertLimits(options.limits);
  return task(options, (session) => native.buildIndex(session, source, to, limits));
}

export interface ListEntriesOptions extends ListOptions {
  limits?: Limits | undefined;
}

/**
 * List an archive in the byte order of the paths. Entries that precede an
 * error are delivered before it is thrown.
 */
export function listEntries(
  archive: Archive,
  selection?: Selection,
  options: ListEntriesOptions = {},
): AsyncGenerator<Entry, void, void> {
  const source = Source.unwrap(archive);
  const selected = Selection.unwrap(selection);
  const size = count("batchSize", options.batchSize ?? 1000, 1, 1 << 20);
  const limits = convertLimits(options.limits);
  const start = (session: Binding.Session) =>
    native.listEntries(session, source, selected, size, limits);
  return listing(options, start, decodeEntries);
}

export interface ReadReport {
  readonly info: ArchiveInfo;
  readonly progress: Progress;
}

/** Check every byte of an archive, and of its detached index if it has one. */
export async function verify(archive: Archive, options: ReadOptions = {}): Promise<ReadReport> {
  const source = Source.unwrap(archive);
  const limits = convertLimits(options.limits);
  return task(options, (session) => native.verify(session, source, limits));
}

export interface ExtractOptions extends ReadOptions {
  /** Everything by default. */
  selection?: Selection | undefined;
}

/** Extract files. Existing files are never replaced. */
export async function extract(
  archive: Archive,
  destination: PathLike,
  options: ExtractOptions = {},
): Promise<ReadReport> {
  const source = Source.unwrap(archive);
  const to = path("destination", destination);
  const selected = Selection.unwrap(options.selection);
  const limits = convertLimits(options.limits);
  return task(options, (session) => native.extract(session, source, to, selected, limits));
}

/** State of a job on disk, which can belong to another process. */
export type JobPhase =
  | "writing"
  | "staging"
  | "completing"
  | "publishing"
  | "cleanup"
  | "completed"
  | "cancelling"
  | "cancelled";

export interface PackJobStatus {
  readonly id: string;
  readonly phase: JobPhase;
  /** Whether a process is working on the job now. */
  readonly running: boolean;
  readonly pauseRequested: boolean;
  readonly completedEntries: bigint;
  readonly totalEntries: bigint;
  readonly durableBytes: bigint;
  readonly destination: string;
}

/**
 * Packing that survives interruptions. The state is in a directory, so any
 * process can continue a job. Open a store with PackJobs.open.
 */
export class PackJobs {
  readonly #native: Binding.PackJobs;

  private constructor(native: Binding.PackJobs) {
    this.#native = native;
  }

  static async open(directory: PathLike, options: OperationOptions = {}): Promise<PackJobs> {
    const root = path("directory", directory);
    return new PackJobs(await task(options, (session) => native.openPackJobs(session, root)));
  }

  /** Scan the source and record a job. Call resume() to start it. */
  async create(
    source: PathLike,
    destination: PathLike,
    options: Omit<PackOptions, "onProgress"> = {},
  ): Promise<PackJob> {
    const from = path("source", source);
    const to = path("destination", destination);
    const settings = packSettings(options);
    const { signal } = options;
    const id = await task({ signal }, (s) => this.#native.create(s, from, to, settings));
    return PackJob.create(this.#native, id);
  }

  /** Find a job by ID, including one created by another process. */
  async get(id: string): Promise<PackJob> {
    const job = PackJob.create(this.#native, text("id", id));
    await job.status();
    return job;
  }

  async list(): Promise<PackJobStatus[]> {
    return (await task({}, (session) => this.#native.list(session))) as PackJobStatus[];
  }
}

/** A handle of one job. The job stays on disk without it. */
export class PackJob {
  readonly id: string;
  readonly #native: Binding.PackJobs;

  /** @internal */
  static create(native: Binding.PackJobs, id: string): PackJob {
    return new PackJob(native, id);
  }

  private constructor(native: Binding.PackJobs, id: string) {
    this.#native = native;
    this.id = id;
  }

  async status(): Promise<PackJobStatus> {
    return (await task({}, (s) => this.#native.status(s, this.id))) as PackJobStatus;
  }

  /** Ask the working process to stop at the next safe point. */
  async pause(): Promise<void> {
    await task({}, (session) => this.#native.pause(session, this.id));
  }

  /**
   * Work on the job until it is complete. Aborting the signal leaves it
   * resumable, as does the end of this process.
   */
  async resume(options: TaskOptions = {}): Promise<PackReport> {
    return task(options, (session) => this.#native.resume(session, this.id));
  }

  /** Discard the job and its temporary files. */
  async cancel(): Promise<void> {
    await task({}, (session) => this.#native.cancel(session, this.id));
  }
}
