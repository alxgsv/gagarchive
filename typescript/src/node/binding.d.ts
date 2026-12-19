// Generated from crates/native by scripts/build.ts. Do not edit.

export interface ArchiveInfo {
  archiveId: string
  archiveSize: bigint
  indexSize: bigint
  entryCount: bigint
  pageCount: bigint
}
/** Decoded blocks of one file. The end follows a successful digest check. */
export declare class Blocks {
  private constructor()
  next(): Promise<Uint8Array | undefined | null>
  close(): void
}
/** Entries in columns. See src/shared/values.ts. */
export interface Columns {
  paths: Array<string>
  numbers: BigUint64Array
  flags: Uint32Array
  digests: Uint8Array
}
/** Batches of entries. Nothing happens between two calls of next. */
export declare class Entries {
  private constructor()
  next(): Promise<Columns | undefined | null>
}
export interface HttpOptions {
  suffixBytes?: number | undefined
  timeoutMs?: number | undefined
  retries?: number | undefined
}
export interface Identity {
  account: string
  arn: string
}
export interface IndexReport {
  destination: string
  info: ArchiveInfo
}
export interface Limits {
  maxEntries?: bigint | undefined
  maxRootBytes?: bigint | undefined
  maxOutputBytes?: bigint | undefined
  maxDirectoryBytes?: bigint | undefined
}
/** Entries from a local or remote archive. */
export declare class Listing {
  private constructor()
  next(): Promise<Columns | undefined | null>
  close(): void
}
export interface ObjectMetadata {
  size: bigint
  versionId: string | null
  etag: string | null
  storageClass: string
  restore: string | null
  archiveStatus: string | null
  archiveId: string | null
  indexSha256: string | null
}
/** Objects under a prefix, fetched one S3 page at a time. */
export declare class Objects {
  private constructor()
  next(): Promise<Array<S3Object> | undefined | null>
  close(): void
}
export interface PackJobStatus {
  id: string
  phase: string
  running: boolean
  pauseRequested: boolean
  completedEntries: bigint
  totalEntries: bigint
  durableBytes: bigint
  destination: string
}
/** A store of durable local packing jobs. */
export declare class PackJobs {
  private constructor()
  create(session: Session, source: string, destination: string, settings: PackSettings): Promise<string>
  list(session: Session): Promise<Array<PackJobStatus>>
  status(session: Session, id: string): Promise<PackJobStatus>
  pause(session: Session, id: string): Promise<undefined>
  resume(session: Session, id: string): Promise<PackReport>
  cancel(session: Session, id: string): Promise<undefined>
}
export interface PackReport {
  archiveId: string
  archiveSize: bigint
  indexSize: bigint
  entries: bigint
}
export interface PackSettings {
  index: boolean
  compression: 'auto' | 'store' | 'zstd'
  maxInventoryBytes?: bigint | undefined
  limits: Limits
}
export interface Progress {
  completedEntries: bigint
  inputBytes: bigint
  outputBytes: bigint
}
export interface ReadReport {
  info: ArchiveInfo
  progress: Progress
}
export declare class Reader {
  private constructor()
  id(): Uint8Array
  /** Sizes of the archive and its index, then counts of entries and pages. */
  info(): BigUint64Array
  pairing(): string
  lookup(session: Session, path: string): Promise<Columns>
  entries(session: Session, directory: string, size: number): Entries
  /**
   * Decode on a thread of its own. One compressed block can expand to
   * gigabytes, so the decoder itself has to wait for the consumer.
   */
  stream(session: Session, path: string): Blocks
  verify(session: Session): Promise<undefined>
  verifyIndex(session: Session): Promise<undefined>
}
export interface RecoveryReport {
  archive: string
  index: string
  archiveId: string
  indexSize: bigint
  alreadyPublished: boolean
}
export interface RestorePlan {
  before: RestoreStatus
  tier: string
  days: number
  action: string
  restoreBytes: bigint
}
export interface RestoreStatus {
  object: ObjectMetadata
  state: string
  available: boolean
  /** Milliseconds since the Unix epoch, as in Date. */
  expiresAt: number | null
}
export interface ResumeReport {
  sentBytes: bigint
  reusedBytes: bigint
  sourceBytesRead: bigint
}
/** Each client owns its configuration and credential cache. */
export declare class S3Client {
  private constructor()
  identity(session: Session): Promise<Identity>
  head(session: Session, uri: string): Promise<ObjectMetadata>
  listObjects(session: Session, prefix: string, size: number): Objects
  /** Pin one object version, and optionally its detached index. */
  open(session: Session, uri: string, versionId?: string | undefined | null, indexUri?: string | undefined | null): Promise<Source>
  /** Scan the input and reserve scratch space. Only execute contacts S3. */
  pack(session: Session, source: string, destination: string, settings: PackSettings, transfer: TransferSettings): Promise<Transfer>
  /** Check a local archive. Only execute contacts S3. */
  upload(session: Session, archive: string, destination: string, transfer: TransferSettings, limits: Limits): Promise<Transfer>
  restoreStatus(session: Session, uri: string, versionId?: string | undefined | null): Promise<RestoreStatus>
  /** With submit, request a temporary copy. This can incur AWS charges. */
  restore(session: Session, uri: string, versionId: string | undefined | null, tier: 'bulk' | 'standard', days: number, submit: boolean): Promise<RestorePlan>
  recoverIndex(session: Session, stageUri: string, partBytes: bigint | undefined | null, workDir: string | undefined | null, limits: Limits): Promise<RecoveryReport>
}
export interface S3Object {
  uri: string
  key: string
  size: bigint
  storageClass: string
}
export declare class Selection {
  constructor(paths: Array<string>, literal: boolean)
}
/**
 * An operation with its callbacks, cancellation and latest progress.
 * Collecting an abandoned session stops its work.
 */
export declare class Session {
  constructor(notify: (id: number, target: number, offset: bigint, length: number, data?: Uint8Array | null) => void)
  cancel(): void
  reply(id: number, data?: Uint8Array | undefined | null): void
  fail(id: number): void
  /** Entries, input bytes and output bytes, if they changed since last time. */
  progress(): BigUint64Array | null
}
/** An explicit archive location with its pinned remote objects. */
export declare class Source {
  constructor(path: string, embeddedOnly: boolean)
}
/** A single-use plan with private scratch files. */
export declare class Transfer {
  private constructor()
  /** Nothing once the transfer has been executed or closed. */
  plan(): TransferPlan | null
  execute(session: Session): Promise<TransferReport | undefined | null>
  /** Delete the scratch files of a transfer that was not executed. */
  close(session: Session): Promise<undefined>
}
export interface TransferPlan {
  archive: string
  index: string
  stage: string
  archiveId: string
  storageClass: string
  maxArchiveBytes: bigint
  maxIndexBytes: bigint
  partBytes: bigint
  scratchBytes: bigint
  jobDir: string
}
export interface TransferReport {
  archive: PackReport
  indexSha256: string
  parts: number
  peakSpoolBytes: bigint
}
/** How to store the objects of one transfer or job. */
export interface TransferSettings {
  storageClass: 'DEEP_ARCHIVE' | 'STANDARD'
  partBytes?: bigint | undefined
  workDir?: string | undefined
}
export interface UploadJobStatus {
  id: string
  phase: string
  running: boolean
  pauseRequested: boolean
  confirmedBytes: bigint
  archiveBytes: bigint
  archiveBytesEstimated: boolean
  directPack: boolean
  profile: string | null
  region: string | null
}
/** A store of durable uploads and direct packing jobs. */
export declare class UploadJobs {
  private constructor()
  createPack(session: Session, client: S3Client, source: string, destination: string, settings: PackSettings, transfer: TransferSettings): Promise<string>
  createUpload(session: Session, client: S3Client, archive: string, destination: string, transfer: TransferSettings, limits: Limits): Promise<string>
  list(session: Session): Promise<Array<UploadJobStatus>>
  status(session: Session, id: string): Promise<UploadJobStatus>
  pause(session: Session, id: string): Promise<undefined>
  resume(session: Session, id: string, client: S3Client): Promise<ResumeReport>
  cancel(session: Session, id: string, client: S3Client): Promise<undefined>
}
export interface WritePosition {
  archiveOffset: bigint
  entryCount: bigint
  pageCount: bigint
  pageBytes: bigint
  descriptorBytes: bigint
}
/** Dropping this abandons unfinished output and ends the thread. */
export declare class Writer {
  private constructor()
  id(): string
  /** Without data, parts of the input are requested as target 2. */
  addFile(session: Session, path: string, data: Uint8Array | undefined | null, compress: boolean, mode?: number | undefined | null, mtimeNs?: bigint | undefined | null): Promise<Columns>
  addDirectory(path: string, mode?: number | undefined | null, mtimeNs?: bigint | undefined | null): Promise<Columns>
  checkpoint(): Promise<WritePosition>
  /** Complete the outputs. Staged paths are published archive first. */
  finish(): Promise<ArchiveInfo>
  /** Abandon unfinished output and wait until staged files are gone. */
  close(): Promise<undefined>
}
export interface WriterOptions {
  archiveId?: Uint8Array | undefined
  pageSize?: number | undefined
  zstdLevel?: number | undefined
}
export declare function buildIndex(session: Session, archive: Source, destination: string | undefined | null, limits: Limits): Promise<IndexReport>
export declare function checkPath(path: string): void
export declare function extract(session: Session, archive: Source, destination: string, selection: Selection | undefined | null, limits: Limits): Promise<ReadReport>
export declare function listEntries(session: Session, archive: Source, selection: Selection | undefined | null, size: number, limits: Limits): Listing
export declare function openHttp(session: Session, url: string, indexUrl: string | undefined | null, options: HttpOptions): Promise<Source>
export declare function openPackJobs(session: Session, root: string): Promise<PackJobs>
/**
 * Open files by path and JavaScript sources by size. The archive is target 0
 * and the index is target 1 of all requests.
 */
export declare function openReader(session: Session, archive: string | bigint | undefined | null, index: string | bigint | undefined | null, limits: Limits): Promise<Reader>
export declare function openS3Client(session: Session, profile?: string | undefined | null, region?: string | undefined | null): Promise<S3Client>
export declare function openUploadJobs(session: Session, root: string): Promise<UploadJobs>
/**
 * Outputs without a path belong to JavaScript, the archive as target 0 and
 * the index as target 1 of all requests.
 */
export declare function openWriter(session: Session, archive: string | undefined | null, withIndex: boolean, index: string | undefined | null, options: WriterOptions): Promise<Writer>
export declare function pack(session: Session, source: string, destination: string, settings: PackSettings): Promise<PackReport>
export declare function verify(session: Session, archive: Source, limits: Limits): Promise<ReadReport>
