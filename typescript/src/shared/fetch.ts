import {
  GagaError,
  type GagaErrorOptions,
  SourceChangedError,
  UnavailableError,
  UnsupportedError,
} from "./errors.js";
import { type OperationOptions, checkSignal, cancelled } from "./operation.js";
import type { ByteSource, SourceOptions } from "./source.js";
import { count } from "./values.js";

type Url = string | URL;

export interface FetchOptions extends OperationOptions {
  /**
   * Bytes to request from the end of the object, from 64 to 1 MiB. A request
   * that covers the whole index makes later lookups free. Default 64 KiB.
   */
  suffixBytes?: number | undefined;
  /** Additional request headers, such as Authorization. */
  headers?: ConstructorParameters<typeof Headers>[0] | undefined;
  /** Whether to send cookies. Default "same-origin", as for fetch. */
  credentials?: "omit" | "same-origin" | "include" | undefined;
  /** Replacement for the global fetch function. */
  fetch?: typeof globalThis.fetch | undefined;
}

interface Pin {
  etag: string;
  length: bigint;
}

interface Block {
  offset: bigint;
  bytes: Uint8Array;
}

const CACHE_BYTES = 8 << 20;

const unavailable = (message: string, options?: GagaErrorOptions) =>
  new UnavailableError(message, options);
const changed = () => new SourceChangedError("remote object version changed");

/**
 * Reads byte ranges of one version of an HTTP object. Create it with
 * fetchSource. Any response that is not exactly the requested range of the
 * same version is rejected before its body is read.
 */
export class FetchSource implements ByteSource {
  readonly size: bigint;
  /** The strong validator that every further response must repeat. */
  readonly etag: string;
  readonly #client: Client;
  readonly #tail: Block;
  readonly #blocks = new Map<string, Uint8Array>();
  #cached = 0;

  /** @internal */
  static create(client: Client, pin: Pin, tail: Uint8Array): FetchSource {
    return new FetchSource(client, pin, tail);
  }

  private constructor(client: Client, pin: Pin, tail: Uint8Array) {
    this.#client = client;
    this.size = pin.length;
    this.etag = pin.etag;
    this.#tail = { offset: pin.length - BigInt(tail.length), bytes: tail };
  }

  async read(offset: bigint, length: number, { signal }: SourceOptions): Promise<Uint8Array> {
    const range = this.#range(offset, BigInt(length));
    if (length === 0) return new Uint8Array();
    if (offset >= this.#tail.offset) return this.#known(range);
    // Pages are validated on every use, so only transport bytes are cached.
    const key = `${offset}-${length}`;
    const known = this.#blocks.get(key);
    if (known) {
      this.#blocks.delete(key);
      this.#blocks.set(key, known);
      return known;
    }
    const response = await this.#client.request(range, this, signal);
    const bytes = await collect(response.body, length);
    if (length <= CACHE_BYTES) this.#remember(key, bytes);
    return bytes;
  }

  async stream(
    offset: bigint,
    length: bigint,
    { signal }: SourceOptions,
  ): Promise<AsyncIterable<Uint8Array>> {
    const { start, end } = this.#range(offset, length);
    const tail = this.#tail.offset;
    const known = end > tail ? this.#known({ start: start > tail ? start : tail, end }) : undefined;
    if (start >= tail || start === end) return once(known ?? new Uint8Array());
    // Request only what the first response did not contain.
    const missing = { start, end: known ? tail : end };
    const { body } = await this.#client.request(missing, this, signal);
    return known ? followed(body, known) : body;
  }

  #range(offset: bigint, length: bigint): Range {
    const end = offset + length;
    if (offset < 0n || length < 0n || end > this.size) {
      throw new RangeError("the range is outside of the object");
    }
    return { start: offset, end };
  }

  /** A part of the end of the object, which is in memory. */
  #known({ start, end }: Range): Uint8Array {
    const { offset, bytes } = this.#tail;
    return bytes.subarray(Number(start - offset), Number(end - offset));
  }

  #remember(key: string, bytes: Uint8Array): void {
    this.#blocks.set(key, bytes);
    this.#cached += bytes.length;
    for (const [oldest, block] of this.#blocks) {
      if (this.#cached <= CACHE_BYTES) break;
      this.#blocks.delete(oldest);
      this.#cached -= block.length;
    }
  }
}

interface Range {
  start: bigint;
  end: bigint;
}

class Client {
  readonly #url: Url | (() => Url | PromiseLike<Url>);
  readonly #options: FetchOptions;
  #current: Promise<string> | undefined;

  constructor(url: Url | (() => Url | PromiseLike<Url>), options: FetchOptions) {
    this.#url = url;
    this.#options = options;
  }

  /** The address in use. A rejected one is replaced by asking once more. */
  #resolve(rejected?: string): Promise<string> {
    const url = this.#url;
    const next = async () => String(typeof url === "function" ? await url() : url);
    const current = (this.#current ?? next()).then((value) =>
      value === rejected ? next() : value,
    );
    this.#current = current;
    // Ask again next time when the caller could not provide an address.
    current.catch(() => {
      if (this.#current === current) this.#current = undefined;
    });
    return current;
  }

  async #send(url: string, headers: Headers, signal: AbortSignal) {
    const { credentials, fetch = globalThis.fetch } = this.#options;
    check(url);
    const controller = new AbortController();
    try {
      // A cached or redirected response could belong to another version. The
      // types of Node.js 22 do not know "cache", so the object has a name.
      const init = {
        headers,
        cache: "no-store" as const,
        redirect: "error" as const,
        signal: AbortSignal.any([signal, controller.signal]),
        ...(credentials && { credentials }),
      };
      const response = await fetch(url, init);
      return { response, abort: () => controller.abort() };
    } catch (error) {
      if (signal.aborted) throw error;
      const code = (error as { cause?: { code?: unknown } }).cause?.code;
      // Browsers hide the reason, and Node.js puts the address into it.
      throw unavailable(
        "HTTP request failed. Check the network, and in a browser the CORS rules of the server",
        { code: typeof code === "string" ? code : undefined },
      );
    }
  }

  async request(range: Range | number, pin: FetchSource | undefined, signal: AbortSignal) {
    const headers = new Headers(this.#options.headers);
    const requested =
      typeof range === "number" ? `bytes=-${range}` : `bytes=${range.start}-${range.end - 1n}`;
    headers.set("Range", requested);
    if (pin) headers.set("If-Match", pin.etag);
    let url = await this.#resolve();
    let { response, abort } = await this.#send(url, headers, signal);
    if ([401, 403].includes(response.status) && typeof this.#url === "function") {
      abort();
      url = await this.#resolve(url);
      ({ response, abort } = await this.#send(url, headers, signal));
    }
    try {
      const checked = validate(response, range, pin);
      const length = checked.range.end - checked.range.start;
      return { ...checked, body: parts(response, length, abort, signal) };
    } catch (error) {
      // Never download a body that was not asked for.
      abort();
      throw error;
    }
  }
}

function check(url: string): void {
  const { location } = globalThis as { location?: { href: string } };
  let parsed;
  try {
    parsed = new URL(url, location?.href);
  } catch {
    // The built-in error contains the address, which can be signed.
  }
  if (
    !parsed ||
    !["http:", "https:"].includes(parsed.protocol) ||
    parsed.username !== "" ||
    parsed.password !== "" ||
    url.includes("#")
  ) {
    throw new UnsupportedError("expected an HTTP(S) URL without userinfo or fragment");
  }
}

function validate(
  { status, headers }: Response,
  range: Range | number,
  pin: FetchSource | undefined,
): { pin: Pin; range: Range } {
  if (status !== 206) {
    if (status === 412 && pin) throw changed();
    if (status === 200) throw unavailable("server ignored HTTP Range", { status });
    if (status === 401 || status === 403) {
      const message =
        "HTTP access denied. A signed URL may have expired. Pass a function that returns a new one";
      throw unavailable(message, { status });
    }
    throw unavailable("expected HTTP 206 Partial Content", { status });
  }
  const etag = headers.get("ETag");
  if (pin && etag !== null && etag !== pin.etag) throw changed();
  if (etag === null || !/^"[\x21\x23-\x7e\x80-\xff]*"$/.test(etag)) {
    throw unavailable(
      "HTTP range reads require a strong ETag. In a browser, the CORS rules must expose it",
      { status },
    );
  }
  const parsed = /^bytes (\d{1,19})-(\d{1,19})\/(\d{1,19})$/.exec(
    headers.get("Content-Range") ?? "",
  );
  if (!parsed) {
    throw unavailable(
      "parse HTTP Content-Range. In a browser, the CORS rules must expose this header",
      { status },
    );
  }
  const start = BigInt(parsed[1]!);
  const end = BigInt(parsed[2]!) + 1n;
  const length = BigInt(parsed[3]!);
  if (pin && pin.size !== length) throw changed();
  const suffix = typeof range === "number" ? length - BigInt(range) : 0n;
  const expected =
    typeof range === "number" ? { start: suffix > 0n ? suffix : 0n, end: length } : range;
  if (start !== expected.start || end !== expected.end) {
    throw unavailable("unexpected HTTP Content-Range", { status });
  }
  const encoding = headers.get("Content-Encoding");
  if (encoding !== null && encoding.toLowerCase() !== "identity") {
    throw unavailable("expected identity HTTP representation", { status });
  }
  const size = headers.get("Content-Length");
  if (size !== null && size !== String(end - start)) {
    throw unavailable("unexpected HTTP Content-Length", { status });
  }
  return { pin: { etag, length }, range: { start, end } };
}

async function* once(bytes: Uint8Array): AsyncGenerator<Uint8Array, void, void> {
  yield bytes;
}

async function* followed(
  body: AsyncGenerator<Uint8Array, void, void>,
  rest: Uint8Array,
): AsyncGenerator<Uint8Array, void, void> {
  yield* body;
  yield rest;
}

/** Read the body on demand and close the connection when nobody reads on. */
async function* parts(
  response: Response,
  length: bigint,
  abort: () => void,
  signal: AbortSignal,
): AsyncGenerator<Uint8Array, void, void> {
  const reader = response.body?.getReader();
  let done = false;
  let received = 0n;
  try {
    while (reader) {
      const part = await reader.read();
      done = part.done;
      if (part.done) return;
      received += BigInt(part.value.length);
      yield part.value;
    }
  } catch (error) {
    if (signal.aborted) throw error;
    throw unavailable("HTTP transfer interrupted");
  } finally {
    // Whoever has all bytes stops before the end is reported. Wait for it, so
    // that the connection can be used again.
    if (reader && !done && received === length) {
      done = await reader.read().then((part) => part.done).catch(() => false);
    }
    if (!done) abort();
  }
}

async function collect(
  body: AsyncGenerator<Uint8Array, void, void>,
  length: number,
): Promise<Uint8Array> {
  const bytes = new Uint8Array(length);
  let filled = 0;
  for await (const part of body) {
    if (part.length > length - filled) throw unavailable("unexpected HTTP body length");
    bytes.set(part, filled);
    filled += part.length;
  }
  if (filled !== length) throw unavailable("HTTP transfer interrupted");
  return bytes;
}

/**
 * Open an archive or index over HTTP(S). The first request reads the end of
 * the object and pins its version. Pass a function instead of a fixed URL to
 * provide a new signed URL after the old one has expired.
 */
export async function fetchSource(
  url: Url | (() => Url | PromiseLike<Url>),
  options: FetchOptions = {},
): Promise<FetchSource> {
  const { signal = new AbortController().signal } = options;
  const suffix = count("suffixBytes", options.suffixBytes ?? 64 << 10, 64, 1 << 20);
  checkSignal(options.signal);
  const client = new Client(url, options);
  try {
    const { pin, range, body } = await client.request(suffix, undefined, signal);
    const tail = await collect(body, Number(range.end - range.start));
    return FetchSource.create(client, pin, tail);
  } catch (error) {
    if (signal.aborted && !(error instanceof GagaError)) throw cancelled(signal);
    throw error;
  }
}
