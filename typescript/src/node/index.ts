/**
 * Read and write Gagarchive archives.
 *
 * @packageDocumentation
 */
export * from "../shared/index.js";
export type { PathLike } from "./paths.js";
export {
  type ArchiveSource,
  type OpenArchiveOptions,
  type OpenOptions,
  Reader,
  checkPath,
  openArchive,
  openIndex,
} from "./reader.js";
export {
  type EntryOptions,
  type FileOptions,
  type Input,
  type Output,
  type WritePosition,
  Writer,
  type WriterOptions,
  createWriter,
} from "./writer.js";
