/** Remote archives over HTTP, from another origin than the page. */
import { collect, concat, drain, equal, ok, rejects } from "./check.ts";
import type { Context } from "./format.ts";

/** What the server of tests/server.ts has seen. */
export interface Request {
  method: string;
  mode: string;
  range: string | null;
  ifMatch: string | null;
  authorization: string | null;
  cookie: string | null;
  status: number;
  sent: number;
  complete: boolean;
}

export interface RemoteContext extends Context {
  origin: string;
}

/** Take the requests since the last call, without the CORS preflights. */
async function take({ origin }: RemoteContext): Promise<Request[]> {
  const response = await fetch(`${origin}/_log`);
  const requests = (await response.json()) as Request[];
  return requests.filter((request) => request.method !== "OPTIONS");
}

export const remoteCases: Record<string, (context: RemoteContext) => Promise<void>> = {
  async "reads a known file with three bounded requests"(context) {
    const { api, load, origin } = context;
    await take(context);
    const bytes = await load("large.gga");
    const source = await api.fetchSource(`${origin}/ok/large.gga`);
    equal([source.size, source.etag], [BigInt(bytes.length), '"one"']);
    const reader = await api.openArchive(source);
    const entry = await reader.lookup("large");
    const content = await reader.read("large");
    equal(content.length, Number(entry.originalSize));
    // The end of the contents came with the first response.
    const [from, to] = [entry.dataOffset, source.size - 65536n - 1n];
    ok(to < entry.dataOffset + entry.storedSize);
    const seen = await take(context);
    equal(
      seen.map(({ range, ifMatch, status }) => [range, ifMatch, status]),
      [
        ["bytes=-65536", null, 206],
        ["bytes=0-31", '"one"', 206],
        [`bytes=${from}-${to}`, '"one"', 206],
      ],
    );
    equal(await drain(await reader.stream("large")), content);
    equal((await take(context)).length, 1);
  },

  async "requests nothing that it already has"(context) {
    const { api, load, origin } = context;
    await take(context);
    const small = await api.openArchive(await api.fetchSource(`${origin}/ok/unicode.gga`));
    const entries = await collect(small.entries());
    for (const { path, kind } of entries) if (kind === "file") await small.read(path);
    await small.verify();
    equal((await take(context)).length, 1);

    const bytes = await load("large.gga");
    const source = await api.fetchSource(`${origin}/ok/large.gga`, { suffixBytes: 1000 });
    const { signal } = new AbortController();
    const known = bytes.length - 1000;
    for (const [start, end] of [
      [known - 10, known + 10],
      [known - 10, known],
      [known, bytes.length],
      [known + 5, known + 5],
      [0, bytes.length],
    ] as const) {
      const parts = await source.stream(BigInt(start), BigInt(end - start), { signal });
      equal(concat(await collect(parts)), bytes.slice(start, end), `${start}-${end}`);
    }
    equal(
      (await take(context)).map(({ range, complete }) => [range, complete]),
      [
        ["bytes=-1000", true],
        [`bytes=${known - 10}-${known - 1}`, true],
        [`bytes=${known - 10}-${known - 1}`, true],
        [`bytes=0-${known - 1}`, true],
      ],
    );
    const outside = [
      () => source.read(BigInt(known), 1001, { signal }),
      () => source.stream(BigInt(known), 1001n, { signal }),
    ];
    for (const read of outside) await rejects(async () => read(), RangeError);
  },

  async "browses an archive without reading its contents"(context) {
    const { api, load, origin } = context;
    await take(context);
    const source = await api.fetchSource(`${origin}/ok/large.gga`, { suffixBytes: 64 });
    const reader = await api.openArchive(source);
    equal((await collect(reader.entries())).length, 1);
    await reader.lookup("large");
    await reader.lookup("large");
    const seen = await take(context);
    const total = seen.reduce((sum, request) => sum + request.sent, 0);
    ok(seen.length <= 6 && total < 1000, `${seen.length} requests for ${total} bytes`);
    ok(seen.every((request) => /^bytes=(-\d+|\d+-\d+)$/.test(request.range ?? "")));
    ok((await load("large.gga")).length > 3_000_000);
  },

  async "reads every valid vector over HTTP"(context) {
    const { api, manifest, origin } = context;
    for (const name of Object.keys(manifest.valid)) {
      for (const suffixBytes of [64, 100, 65536]) {
        const open = (type: string) =>
          api.fetchSource(`${origin}/ok/${name}.${type}`, { suffixBytes });
        const index = await open("ggi");
        const reader = await api.openArchive(await open("gga"), { index });
        await reader.verify();
        const entries = await collect(reader.entries());
        equal(entries.length, manifest.valid[name]!.entries.length);
        for (const { path, kind, originalSize } of entries) {
          if (kind === "file") equal((await reader.read(path)).length, Number(originalSize));
        }
      }
    }
    await take(context);
  },

  async "disconnects from a server that answers with the whole object"(context) {
    const { api, origin } = context;
    await take(context);
    const open = () => api.fetchSource(`${origin}/full/large.gga`);
    const error = await rejects(open, api.UnavailableError);
    equal([error.kind, error.status], ["unavailable", 200]);
    ok(error.message.includes("ignored HTTP Range"));
    // The connection is closed asynchronously.
    await new Promise((resolve) => setTimeout(resolve, 300));
    const [request] = await take(context);
    equal([request!.status, request!.complete], [200, false]);
    ok(request!.sent < 32 << 20, `the server sent ${request!.sent} bytes`);
  },

  async "detects an object that was replaced"(context) {
    const { api, origin } = context;
    for (const mode of ["replaced", "swapped"]) {
      await take(context);
      const reader = await api.openArchive(
        await api.fetchSource(`${origin}/${mode}/large.gga`),
      );
      const error = await rejects(() => reader.read("large"), api.SourceChangedError, mode);
      equal(error.kind, "source_changed");
      const stream = async () => drain(await reader.stream("large"));
      await rejects(stream, api.SourceChangedError, mode);
    }
    await take(context);
  },

  async "rejects responses that do not identify one exact range"(context) {
    const { api, origin } = context;
    const modes = ["weak", "no-etag", "wrong-range", "encoded", "redirect", "status/500"];
    for (const mode of [...modes, "status/404"]) {
      const url = `${origin}/${mode}/single.gga?secret=123`;
      const error = await rejects(() => api.fetchSource(url), api.UnavailableError, mode);
      const shown = `${error.message} ${String(error.cause)} ${error.stack}`;
      ok(!shown.includes("secret") && !shown.includes(origin), `address in ${shown}`);
      if (mode === "status/404") equal(error.status, 404);
    }
    await take(context);
    for (const url of ["ftp://a/b", "http://user:pass@host/", `${origin}/ok/a#b`]) {
      const error = await rejects(() => api.fetchSource(url), api.UnsupportedError);
      ok(!error.message.includes("pass@"));
    }
    equal(await take(context), []);
  },

  async "reports an interrupted transfer"(context) {
    const { api, origin } = context;
    await take(context);
    const reader = await api.openArchive(await api.fetchSource(`${origin}/short/large.gga`));
    await rejects(() => reader.read("large"), api.UnavailableError);
    await rejects(async () => drain(await reader.stream("large")), api.UnavailableError);
    await take(context);
  },

  async "asks once for a new address when a signed one has expired"(context) {
    const { api, origin } = context;
    const expire = (before: number) => fetch(`${origin}/_expire?before=${before}`);
    await expire(0);
    let token = 0;
    let calls = 0;
    const renew = async () => {
      calls += 1;
      return `${origin}/signed/large.gga?token=${token}`;
    };
    const fixed = await api.openArchive(await api.fetchSource(await renew()));
    const renewed = await api.openArchive(await api.fetchSource(renew));
    equal(calls, 2);
    await expire(1);
    token = 1;
    const error = await rejects(() => fixed.read("large"), api.UnavailableError);
    equal(error.status, 403);
    ok(error.message.includes("function that returns a new one"));
    // Both operations wait for the same new address.
    await Promise.all([renewed.read("large"), renewed.read("large")]);
    equal(calls, 3);
    await renewed.read("large");
    equal(calls, 3);

    // A function that keeps returning expired addresses is not asked forever.
    await expire(2);
    equal((await rejects(() => renewed.read("large"), api.UnavailableError)).status, 403);
    equal(calls, 4);
    await take(context);
  },

  async "sends additional headers with every request"(context) {
    const { api, origin } = context;
    await take(context);
    const headers = { Authorization: "Bearer token" };
    const source = await api.fetchSource(`${origin}/ok/large.gga`, { headers });
    await (await api.openArchive(source)).read("large");
    const seen = await take(context);
    equal(seen.length, 3);
    ok(seen.every((request) => request.authorization === "Bearer token"));
    ok(seen.every((request) => request.cookie === null));
  },

  async "cancels a transfer that does not progress"(context) {
    const { api, origin } = context;
    await take(context);
    const reader = await api.openArchive(await api.fetchSource(`${origin}/stuck/large.gga`));
    const reason = new Error("enough");
    for (const use of [
      (signal: AbortSignal) => reader.read("large", { signal }),
      async (signal: AbortSignal) => drain(await reader.stream("large", { signal })),
    ]) {
      const controller = new AbortController();
      setTimeout(() => controller.abort(reason), 50);
      const error = await rejects(() => use(controller.signal), api.CancelledError);
      ok(error.cause === reason);
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
    const seen = await take(context);
    equal(
      seen.slice(2).map((request) => request.complete),
      [false, false],
    );
    const signal = AbortSignal.abort(reason);
    const open = () => api.fetchSource(`${origin}/ok/large.gga`, { signal });
    ok((await rejects(open, api.CancelledError)).cause === reason);
    equal(await take(context), []);
  },
};

/** Only browsers enforce CORS. */
export const browserCases: typeof remoteCases = {
  async "explains which CORS rules are missing"(context) {
    const { api, origin } = context;
    const blocked = () => api.fetchSource(`${origin}/no-cors/single.gga`);
    ok(/CORS/.test((await rejects(blocked, api.UnavailableError)).message));
    const hidden = () => api.fetchSource(`${origin}/hidden/single.gga`);
    ok(/CORS rules must expose/.test((await rejects(hidden, api.UnavailableError)).message));
    await take(context);
  },
};
