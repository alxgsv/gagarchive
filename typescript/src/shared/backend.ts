/**
 * What the native Node.js module and the WebAssembly module have in common.
 * Both are generated from Rust, and the compiler checks them against this.
 */
import type { Failure, GagaError } from "./errors.js";
import type { Columns } from "./values.js";

type Maybe<T> = T | null | undefined;

/** Ask for a byte range, or for the next part of an input when length is 0. */
export type Notify = (
  id: number,
  target: number,
  offset: bigint,
  length: number,
  data?: Uint8Array | null,
) => void;

export interface NativeSession {
  cancel(): void;
  reply(id: number, data?: Uint8Array | null): void;
  fail(id: number): void;
  /** Only WebAssembly objects have this. It is optional to call it. */
  free?(): void;
}

/** One result at a time, prepared while waiting for it. */
export interface Pull<T> {
  next(): Promise<Maybe<T>>;
  close?(): void;
  free?(): void;
}

export interface NativeReader {
  id(): Uint8Array;
  info(): BigUint64Array;
  pairing(): string;
  lookup(session: NativeSession, path: string): Promise<Columns>;
  entries(session: NativeSession, directory: string, size: number): Pull<Columns>;
  stream(session: NativeSession, path: string): Pull<Uint8Array>;
  verify(session: NativeSession): Promise<void>;
  free?(): void;
}

export interface Backend {
  createSession(notify: Notify): NativeSession;
  /** Let the page work if native code shares its thread. */
  pause?(): Promise<void>;
  createError(failure: Failure): GagaError;
}
