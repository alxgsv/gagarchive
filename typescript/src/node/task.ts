import type { Pull } from "../shared/backend.js";
import { Operation, type OperationOptions } from "../shared/operation.js";
import { Results, flatten } from "../shared/reader.js";
import { Transfer } from "../shared/source.js";
import type * as Binding from "./binding.js";
import { backend } from "./native.js";

/** Cumulative counters of one operation. */
export interface Progress {
  readonly completedEntries: bigint;
  readonly inputBytes: bigint;
  readonly outputBytes: bigint;
}

export interface TaskOptions extends OperationOptions {
  /**
   * Called about 20 times a second while the counters change, and once more
   * before the result. An exception cancels the operation and is thrown after
   * it has stopped. The result waits for promises returned by this function.
   */
  onProgress?: ((progress: Progress) => void | PromiseLike<void>) | undefined;
}

/** Progress is polled, so that a fast operation cannot flood the event loop. */
const INTERVAL = 50;

/** Run a long native operation and report its progress. */
export async function task<T>(
  options: TaskOptions,
  work: (session: Binding.Session) => Promise<T>,
): Promise<T> {
  const { onProgress } = options;
  if (onProgress !== undefined && typeof onProgress !== "function") {
    throw new TypeError("onProgress must be a function");
  }
  const operation = new Operation(backend, options.signal);
  const session = operation.session as Binding.Session;
  let failure: { error: unknown } | undefined;
  const fail = (error: unknown) => {
    failure ??= { error };
    operation.cancel(error);
  };
  const waiting = new Set<Promise<void>>();
  const report = () => {
    const counters = failure ? undefined : session.progress();
    if (!counters) return;
    try {
      const [completedEntries, inputBytes, outputBytes] = counters as unknown as bigint[];
      const result = onProgress!({
        completedEntries: completedEntries!,
        inputBytes: inputBytes!,
        outputBytes: outputBytes!,
      });
      if (typeof result?.then !== "function") return;
      const settled = Promise.resolve(result)
        .catch(fail)
        .then(() => void waiting.delete(settled));
      waiting.add(settled);
    } catch (error) {
      fail(error);
    }
  };
  const timer = onProgress && setInterval(report, INTERVAL);
  try {
    const result = await operation.step(() => work(session));
    clearInterval(timer);
    if (onProgress) report();
    await Promise.all(waiting);
    if (failure) throw (failure as { error: unknown }).error;
    return result;
  } catch (error) {
    // The operation reports that it was cancelled. Say why.
    throw failure ? (failure as { error: unknown }).error : error;
  } finally {
    clearInterval(timer);
    operation.finish();
  }
}

/** Run a native listing. The first batch is requested with the first item. */
export function listing<T, R>(
  { signal }: OperationOptions,
  start: (session: Binding.Session) => Pull<T>,
  decode: (batch: T) => R[],
): AsyncGenerator<R, void, void> {
  const batches = async function* () {
    const operation = new Operation(backend, signal);
    const session = operation.session as Binding.Session;
    const pull = await operation.step(async () => start(session));
    const results = new Results(operation, new Transfer([]), pull, decode);
    try {
      for (let batch; (batch = await results.next()); ) yield batch;
    } finally {
      await results.close();
    }
  };
  return flatten(batches(), signal);
}
