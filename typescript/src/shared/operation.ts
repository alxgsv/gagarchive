import type { Backend, NativeSession } from "./backend.js";
import { CancelledError, parseFailure } from "./errors.js";

export interface OperationOptions {
  /** Stops the operation. It rejects with a CancelledError once it has stopped. */
  signal?: AbortSignal | undefined;
}

export interface Request {
  target: number;
  offset: bigint;
  length: number;
  data: Uint8Array | null | undefined;
}

type Answer = Uint8Array | null | void;
export type Handler = (
  request: Request,
  signal: AbortSignal,
) => Answer | PromiseLike<Answer>;

export function cancelled(signal: AbortSignal): CancelledError {
  return new CancelledError("operation cancelled", { cause: signal.reason });
}

/** Check arguments that native code cannot check, before any work starts. */
export function checkSignal(signal: AbortSignal | undefined): void {
  if (signal === undefined) return;
  if (!(signal instanceof AbortSignal)) throw new TypeError("signal must be an AbortSignal");
  if (signal.aborted) throw cancelled(signal);
}

/**
 * One native operation with the callbacks it needs. Native code holds the
 * callback, and the callback holds only a weak reference, so an abandoned
 * operation can be collected together with its threads and buffers.
 */
export class Operation {
  readonly session: NativeSession;
  readonly #backend: Backend;
  readonly #handler: Handler | undefined;
  readonly #caller: AbortSignal | undefined;
  readonly #controller = new AbortController();
  readonly #raised = new Map<number, unknown>();
  readonly #abort: (() => void) | undefined;
  #done = false;

  constructor(backend: Backend, signal: AbortSignal | undefined, handler?: Handler) {
    checkSignal(signal);
    const self = new WeakRef(this);
    this.#backend = backend;
    this.#handler = handler;
    this.#caller = signal;
    this.session = backend.createSession((id, target, offset, length, data) => {
      const operation = self.deref();
      if (operation) void operation.#answer(id, { target, offset, length, data });
    });
    if (signal) {
      this.#abort = () => self.deref()?.cancel(cancelled(signal));
      signal.addEventListener("abort", this.#abort);
    }
  }

  /** Aborted when the operation is cancelled or has failed. */
  get signal(): AbortSignal {
    return this.#controller.signal;
  }

  async #answer(id: number, request: Request): Promise<void> {
    try {
      const data = await this.#handler!(request, this.signal);
      if (!this.#done) this.session.reply(id, data ?? null);
    } catch (error) {
      if (this.#done) return;
      this.#raised.set(id, error);
      this.session.fail(id);
    }
  }

  cancel(reason?: unknown): void {
    if (this.#done) return;
    this.session.cancel();
    this.#controller.abort(reason);
  }

  /** Replace an encoded error with the caller's exception or a GagaError. */
  translate(error: unknown): unknown {
    const failure = parseFailure(error);
    if (!failure) return error;
    const { kind, raised } = failure;
    if (raised !== undefined && this.#raised.has(raised)) return this.#raised.get(raised);
    if (kind === "cancelled" && this.#caller?.aborted) return cancelled(this.#caller);
    return this.#backend.createError(failure);
  }

  /**
   * Run one step. A failed step ends the whole operation. No step starts after
   * the caller has cancelled, even if its result is already waiting.
   */
  async step<T>(work: () => Promise<T>): Promise<T> {
    try {
      checkSignal(this.#caller);
      return await work();
    } catch (error) {
      const translated = this.translate(error);
      this.cancel(translated);
      this.finish();
      throw translated;
    }
  }

  finish(): void {
    if (this.#done) return;
    this.#done = true;
    if (this.#abort) this.#caller!.removeEventListener("abort", this.#abort);
    this.session.free?.();
  }
}

/** Run an operation that has a single result. */
export async function run<T>(
  operation: Operation,
  work: (session: NativeSession) => Promise<T>,
): Promise<T> {
  const result = await operation.step(() => work(operation.session));
  operation.finish();
  return result;
}
