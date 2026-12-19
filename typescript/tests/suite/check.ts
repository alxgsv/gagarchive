/** Assertions without node:assert, so that the suite also runs in a browser. */

function show(value: unknown): string {
  return JSON.stringify(
    value,
    (_, item) => {
      if (typeof item === "bigint") return `${item}n`;
      if (item instanceof Uint8Array) return `bytes(${item.length}) ${item.slice(0, 40)}`;
      return item === undefined ? "undefined" : item;
    },
    1,
  );
}

function same(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (a instanceof Uint8Array || b instanceof Uint8Array) {
    return (
      a instanceof Uint8Array &&
      b instanceof Uint8Array &&
      a.length === b.length &&
      a.every((byte, i) => byte === b[i])
    );
  }
  const keys = Object.keys(a);
  return (
    Array.isArray(a) === Array.isArray(b) &&
    keys.length === Object.keys(b).length &&
    keys.every((key) => same(Reflect.get(a, key), Reflect.get(b, key)))
  );
}

export function ok(value: unknown, message = "expected a true value"): asserts value {
  if (!value) throw new Error(message);
}

export function equal(actual: unknown, expected: unknown, message = ""): void {
  ok(same(actual, expected), `${message}\nactual: ${show(actual)}\nexpected: ${show(expected)}`);
}

type Class = abstract new (...args: never[]) => unknown;

/** Expect a rejection of this class and return the error. */
export async function rejects<T extends Class>(
  work: () => unknown,
  expected: T,
  message = "",
): Promise<InstanceType<T>> {
  let result;
  try {
    result = await work();
  } catch (error) {
    ok(error instanceof expected, `${message} expected ${expected.name}, got ${error}`);
    return error as InstanceType<T>;
  }
  throw new Error(`${message} expected ${expected.name}, got ${show(result)}`);
}

export async function collect<T>(items: AsyncIterable<T>): Promise<T[]> {
  const result: T[] = [];
  for await (const item of items) result.push(item);
  return result;
}

export function concat(parts: readonly Uint8Array[]): Uint8Array {
  const result = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0));
  let offset = 0;
  for (const part of parts) {
    result.set(part, offset);
    offset += part.length;
  }
  return result;
}

/** Safari and older browsers cannot iterate a stream. */
export async function drain(stream: ReadableStream<Uint8Array>): Promise<Uint8Array> {
  const reader = stream.getReader();
  const parts = [];
  for (;;) {
    const { done, value } = await reader.read();
    if (done) return concat(parts);
    parts.push(value);
  }
}

export function fromHex(text: string): Uint8Array {
  return Uint8Array.from(text.match(/../g) ?? [], (byte) => parseInt(byte, 16));
}
