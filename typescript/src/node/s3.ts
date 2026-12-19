/**
 * Archives in Amazon S3. This needs the package gagarchive-s3 in the same
 * version as gagarchive.
 *
 * @packageDocumentation
 */
import type { OperationOptions } from "../shared/operation.js";
import { count, limit, text } from "../shared/values.js";
import {
  type JobPhase,
  type Limits,
  type PackReport,
  Source,
  choice,
  convertLimits,
  packSettings,
} from "./app.js";
import type * as Binding from "./binding.js";
import { native, requireS3 } from "./native.js";
import { type PathLike, optionalPath, path } from "./paths.js";
import { type TaskOptions, listing, task } from "./task.js";

requireS3();

export {
  AccessDeniedError,
  CredentialsError,
  ExpiredSessionError,
  MissingRegionError,
  RestoreRequiredError,
} from "./failures.js";

export interface ClientOptions extends OperationOptions {
  /** A profile of the shared AWS configuration. */
  profile?: string | undefined;
  region?: string | undefined;
}

export interface Identity {
  readonly account: string;
  readonly arn: string;
}

export interface ObjectMetadata {
  readonly size: bigint;
  readonly versionId: string | null;
  readonly etag: string | null;
  readonly storageClass: string;
  readonly restore: string | null;
  readonly archiveStatus: string | null;
  readonly archiveId: string | null;
  readonly indexSha256: string | null;
}

export interface S3Object {
  readonly uri: string;
  readonly key: string;
  readonly size: bigint;
  readonly storageClass: string;
}

export interface RestoreStatus {
  readonly object: ObjectMetadata;
  readonly state: string;
  /** Whether the object can be read now. */
  readonly available: boolean;
  readonly expiresAt: Date | null;
}

export interface RestorePlan {
  readonly before: RestoreStatus;
  readonly tier: "bulk" | "standard";
  readonly days: number;
  readonly action: "would_request" | "accepted" | "already_in_progress" | "already_available";
  readonly restoreBytes: bigint;
}

export interface TransferPlan {
  readonly archive: string;
  readonly index: string;
  readonly stage: string;
  readonly archiveId: string;
  readonly storageClass: string;
  readonly maxArchiveBytes: bigint;
  readonly maxIndexBytes: bigint;
  readonly partBytes: bigint;
  readonly scratchBytes: bigint;
  readonly jobDir: string;
}

export interface TransferReport {
  readonly archive: PackReport;
  readonly indexSha256: string;
  readonly parts: number;
  readonly peakSpoolBytes: bigint;
}

export interface RecoveryReport {
  readonly archive: string;
  readonly index: string;
  readonly archiveId: string;
  readonly indexSize: bigint;
  readonly alreadyPublished: boolean;
}

export interface VersionOptions extends OperationOptions {
  /** A version of the object. The current one by default. */
  versionId?: string | undefined;
}

export interface OpenOptions extends VersionOptions {
  /** A detached index to match against the archive. */
  indexUri?: string | undefined;
}

export interface UploadOptions extends OperationOptions {
  /** Default "DEEP_ARCHIVE". Reading it later requires a restore first. */
  storageClass?: "DEEP_ARCHIVE" | "STANDARD" | undefined;
  /** Size of the parts of a multipart upload. Chosen by default. */
  partBytes?: number | bigint | undefined;
  limits?: Limits | undefined;
}

export interface PackUploadOptions extends UploadOptions {
  compression?: "auto" | "store" | "zstd" | undefined;
  maxInventoryBytes?: number | bigint | undefined;
}

export interface WorkDirOptions {
  /** Directory for temporary files. */
  workDir?: PathLike | undefined;
}

export interface ListObjectsOptions extends OperationOptions {
  /** Objects to pass on at once. Default 1000. */
  batchSize?: number | undefined;
}

export interface RestoreOptions extends VersionOptions {
  /** Default "bulk", the cheapest. */
  tier?: "bulk" | "standard" | undefined;
  /** Days to keep the temporary copy. Default 1. */
  days?: number | undefined;
}

export interface RecoverOptions extends TaskOptions, WorkDirOptions {
  partBytes?: number | bigint | undefined;
  limits?: Limits | undefined;
}

function optional(name: string, value: string | undefined): string | undefined {
  return value === undefined ? undefined : text(name, value);
}

function transferSettings(options: UploadOptions & WorkDirOptions): Binding.TransferSettings {
  const { storageClass = "DEEP_ARCHIVE", partBytes, workDir } = options;
  return {
    storageClass: choice("storageClass", storageClass, ["DEEP_ARCHIVE", "STANDARD"]),
    partBytes: limit("partBytes", partBytes),
    workDir: optionalPath("workDir", workDir),
  };
}

function convertStatus(status: Binding.RestoreStatus): RestoreStatus {
  const { expiresAt } = status;
  return { ...status, expiresAt: expiresAt === null ? null : new Date(expiresAt) };
}

/** Configuration and credentials for S3. Create it with S3Client.create. */
export class S3Client {
  /** @internal */
  readonly native: Binding.S3Client;

  private constructor(client: Binding.S3Client) {
    this.native = client;
  }

  /** Find the AWS configuration of this machine. Nothing is sent to S3. */
  static async create(options: ClientOptions = {}): Promise<S3Client> {
    const profile = optional("profile", options.profile);
    const region = optional("region", options.region);
    return new S3Client(
      await task(options, (session) => native.openS3Client(session, profile, region)),
    );
  }

  /** Ask AWS who the credentials belong to. */
  async identity(options: OperationOptions = {}): Promise<Identity> {
    return task(options, (session) => this.native.identity(session));
  }

  /** Read the metadata of one object. */
  async head(uri: string, options: OperationOptions = {}): Promise<ObjectMetadata> {
    text("uri", uri);
    return task(options, (session) => this.native.head(session, uri));
  }

  /** List the objects under a prefix, one S3 page at a time. */
  listObjects(
    prefix: string,
    options: ListObjectsOptions = {},
  ): AsyncGenerator<S3Object, void, void> {
    text("prefix", prefix);
    const size = count("batchSize", options.batchSize ?? 1000, 1, 1 << 20);
    const start = (session: Binding.Session) => this.native.listObjects(session, prefix, size);
    return listing(options, start, (objects) => objects);
  }

  /** Pin one version of an archive or index for use with gagarchive/app. */
  async open(uri: string, options: OpenOptions = {}): Promise<Source> {
    text("uri", uri);
    const version = optional("versionId", options.versionId);
    const index = optional("indexUri", options.indexUri);
    return Source.wrap(
      await task(options, (session) => this.native.open(session, uri, version, index)),
    );
  }

  /** Prepare to pack a directory into S3. Only execute() sends anything. */
  async pack(
    source: PathLike,
    destination: string,
    options: PackUploadOptions & WorkDirOptions = {},
  ): Promise<Transfer> {
    const from = path("source", source);
    text("destination", destination);
    const settings = packSettings({ ...options, index: true });
    const transfer = transferSettings(options);
    return Transfer.create(
      await task({ signal: options.signal }, (session) =>
        this.native.pack(session, from, destination, settings, transfer),
      ),
    );
  }

  /** Check a local archive for an upload. Only execute() sends anything. */
  async upload(
    archive: PathLike,
    destination: string,
    options: UploadOptions & WorkDirOptions = {},
  ): Promise<Transfer> {
    const from = path("archive", archive);
    text("destination", destination);
    const transfer = transferSettings(options);
    const limits = convertLimits(options.limits);
    return Transfer.create(
      await task({ signal: options.signal }, (session) =>
        this.native.upload(session, from, destination, transfer, limits),
      ),
    );
  }

  async restoreStatus(uri: string, options: VersionOptions = {}): Promise<RestoreStatus> {
    text("uri", uri);
    const version = optional("versionId", options.versionId);
    return convertStatus(
      await task(options, (session) => this.native.restoreStatus(session, uri, version)),
    );
  }

  /** Report what restore() would do, without requesting anything. */
  async planRestore(uri: string, options: RestoreOptions = {}): Promise<RestorePlan> {
    return this.#restore(uri, options, false);
  }

  /** Request a temporary copy of an archived object. AWS charges for this. */
  async restore(uri: string, options: RestoreOptions = {}): Promise<RestorePlan> {
    return this.#restore(uri, options, true);
  }

  async #restore(uri: string, options: RestoreOptions, submit: boolean): Promise<RestorePlan> {
    text("uri", uri);
    const version = optional("versionId", options.versionId);
    const tier = choice("tier", options.tier ?? "bulk", ["bulk", "standard"]);
    const days = count("days", options.days ?? 1, -(2 ** 31), 2 ** 31 - 1);
    const plan = await task(options, (session) =>
      this.native.restore(session, uri, version, tier, days, submit),
    );
    return { ...plan, before: convertStatus(plan.before) } as RestorePlan;
  }

  /** Publish the index of an archive whose upload stopped before that. */
  async recoverIndex(stageUri: string, options: RecoverOptions = {}): Promise<RecoveryReport> {
    text("stageUri", stageUri);
    const partBytes = limit("partBytes", options.partBytes);
    const workDir = optionalPath("workDir", options.workDir);
    const limits = convertLimits(options.limits);
    return task(options, (session) =>
      this.native.recoverIndex(session, stageUri, partBytes, workDir, limits),
    );
  }
}

/** A prepared transfer with private temporary files. It can be used once. */
export class Transfer {
  readonly plan: TransferPlan;
  readonly #native: Binding.Transfer;

  /** @internal */
  static create(transfer: Binding.Transfer): Transfer {
    return new Transfer(transfer);
  }

  private constructor(transfer: Binding.Transfer) {
    this.#native = transfer;
    this.plan = transfer.plan()!;
  }

  /** Upload the archive and its index. */
  async execute(options: TaskOptions = {}): Promise<TransferReport> {
    const report = await task(options, (session) => this.#native.execute(session));
    if (!report) throw new Error("the transfer was already executed or closed");
    return report;
  }

  /** Delete the temporary files of a transfer that was not executed. */
  async close(): Promise<void> {
    await task({}, (session) => this.#native.close(session));
  }

  /** The same as close(), for `await using`. */
  async [Symbol.asyncDispose](): Promise<void> {
    await this.close();
  }
}

export interface UploadJobStatus {
  readonly id: string;
  readonly phase: JobPhase;
  /** Whether a process is working on the job now. */
  readonly running: boolean;
  readonly pauseRequested: boolean;
  readonly confirmedBytes: bigint;
  readonly archiveBytes: bigint;
  readonly archiveBytesEstimated: boolean;
  readonly directPack: boolean;
  readonly profile: string | null;
  readonly region: string | null;
}

export interface ResumeReport {
  readonly sentBytes: bigint;
  readonly reusedBytes: bigint;
  readonly sourceBytesRead: bigint;
}

/**
 * Uploads that survive interruptions. The state is in a directory, so any
 * process can continue a job. Open a store with UploadJobs.open.
 */
export class UploadJobs {
  readonly #native: Binding.UploadJobs;

  private constructor(jobs: Binding.UploadJobs) {
    this.#native = jobs;
  }

  static async open(directory: PathLike, options: OperationOptions = {}): Promise<UploadJobs> {
    const root = path("directory", directory);
    return new UploadJobs(await task(options, (session) => native.openUploadJobs(session, root)));
  }

  /** Scan a directory and record a job that packs it into S3. */
  async createPack(
    client: S3Client,
    source: PathLike,
    destination: string,
    options: PackUploadOptions = {},
  ): Promise<UploadJob> {
    const from = path("source", source);
    text("destination", destination);
    const settings = packSettings({ ...options, index: true });
    const transfer = transferSettings(options);
    const id = await task({ signal: options.signal }, (session) =>
      this.#native.createPack(session, client.native, from, destination, settings, transfer),
    );
    return UploadJob.create(this.#native, id);
  }

  /** Check a local archive and record a job that uploads it. */
  async createUpload(
    client: S3Client,
    archive: PathLike,
    destination: string,
    options: UploadOptions = {},
  ): Promise<UploadJob> {
    const from = path("archive", archive);
    text("destination", destination);
    const transfer = transferSettings(options);
    const limits = convertLimits(options.limits);
    const id = await task({ signal: options.signal }, (session) =>
      this.#native.createUpload(session, client.native, from, destination, transfer, limits),
    );
    return UploadJob.create(this.#native, id);
  }

  /** Find a job by ID, including one created by another process. */
  async get(id: string): Promise<UploadJob> {
    const job = UploadJob.create(this.#native, text("id", id));
    await job.status();
    return job;
  }

  async list(): Promise<UploadJobStatus[]> {
    return (await task({}, (session) => this.#native.list(session))) as UploadJobStatus[];
  }
}

/** A handle of one job. The job stays on disk without it. */
export class UploadJob {
  readonly id: string;
  readonly #native: Binding.UploadJobs;

  /** @internal */
  static create(jobs: Binding.UploadJobs, id: string): UploadJob {
    return new UploadJob(jobs, id);
  }

  private constructor(jobs: Binding.UploadJobs, id: string) {
    this.#native = jobs;
    this.id = id;
  }

  async status(): Promise<UploadJobStatus> {
    return (await task({}, (s) => this.#native.status(s, this.id))) as UploadJobStatus;
  }

  /** Ask the working process to stop at the next safe point. */
  async pause(): Promise<void> {
    await task({}, (session) => this.#native.pause(session, this.id));
  }

  /**
   * Work on the job until it is complete. Aborting the signal leaves it
   * resumable, as does the end of this process.
   */
  async resume(client: S3Client, options: TaskOptions = {}): Promise<ResumeReport> {
    return task(options, (session) => this.#native.resume(session, this.id, client.native));
  }

  /** Abort the upload in S3 and discard the job. */
  async cancel(client: S3Client): Promise<void> {
    await task({}, (session) => this.#native.cancel(session, this.id, client.native));
  }
}
