/** An HTTP server that records its requests and can misbehave on demand. */
import {
  type IncomingMessage,
  type RequestListener,
  type ServerResponse,
  createServer,
} from "node:http";
import type { AddressInfo } from "node:net";
import type { Request } from "./suite/fetch.ts";
import { load } from "./support.ts";

/** The fields of an S3 CORS rule that matter here. */
export interface Cors {
  AllowedOrigins: string[];
  AllowedHeaders: string[];
  ExposeHeaders: string[];
}

interface Options {
  /** Files in addition to the shared vectors. */
  files?: Record<string, Uint8Array>;
  cors?: Cors;
}

const everything: Cors = {
  AllowedOrigins: ["*"],
  AllowedHeaders: ["Range", "If-Match", "Authorization"],
  ExposeHeaders: ["Content-Range", "ETag"],
};

/** Serve on a free port of the loopback interface. */
export async function listen(handler: RequestListener) {
  const server = createServer(handler);
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    origin: `http://127.0.0.1:${(server.address() as AddressInfo).port}`,
    async stop() {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    },
  };
}

/** Larger than what a socket can buffer, so that a disconnect is visible. */
const FULL = 64 << 20;

export class ArchiveServer {
  readonly #files: Record<string, Uint8Array>;
  readonly #cors: Record<string, string>;
  readonly #expose: Record<string, string>;
  #site: Awaited<ReturnType<typeof listen>> | undefined;
  #log: Request[] = [];
  #expired = 0;

  private constructor({ files = {}, cors = everything }: Options) {
    this.#files = files;
    this.#cors = {
      "Access-Control-Allow-Origin": cors.AllowedOrigins[0]!,
      "Access-Control-Allow-Headers": cors.AllowedHeaders.join(", "),
    };
    this.#expose = { "Access-Control-Expose-Headers": cors.ExposeHeaders.join(", ") };
  }

  static async start(options: Options = {}): Promise<ArchiveServer> {
    const server = new ArchiveServer(options);
    server.#site = await listen((request, response) => {
      server.#handle(request, response).catch((error: unknown) => {
        console.error(error);
        response.destroy();
      });
    });
    return server;
  }

  get origin(): string {
    return this.#site!.origin;
  }

  async stop(): Promise<void> {
    await this.#site!.stop();
  }

  async #handle(request: IncomingMessage, response: ServerResponse): Promise<void> {
    const url = new URL(request.url!, this.origin);
    const [cors, expose] = [this.#cors, this.#expose];
    const [, mode = "", ...rest] = url.pathname.split("/");
    if (mode === "_log") {
      response.writeHead(200, { ...cors, "Content-Type": "application/json" });
      response.end(JSON.stringify(this.#log));
      this.#log = [];
      return;
    }
    if (mode === "_expire") {
      this.#expired = Number(url.searchParams.get("before"));
      response.writeHead(204, cors).end();
      return;
    }
    const { range, authorization, cookie } = request.headers;
    const entry: Request = {
      method: request.method!,
      mode,
      range: range ?? null,
      ifMatch: request.headers["if-match"] ?? null,
      authorization: authorization ?? null,
      cookie: cookie ?? null,
      status: 0,
      sent: 0,
      complete: false,
    };
    this.#log.push(entry);
    response.on("finish", () => (entry.complete = true));
    const reply = (status: number, headers: Record<string, string | number> = {}) => {
      entry.status = status;
      response.writeHead(status, { ...cors, ...expose, ...headers });
    };

    if (mode === "no-cors") {
      entry.status = 206;
      response.writeHead(206).end();
      return;
    }
    if (request.method === "OPTIONS") {
      reply(204);
      response.end();
      return;
    }
    if (mode === "full") {
      reply(200, { "Content-Length": FULL, ETag: '"full"' });
      const part = Buffer.alloc(1 << 16);
      const send = () => {
        while (entry.sent < FULL && !response.destroyed) {
          entry.sent += part.length;
          if (!response.write(part)) return;
        }
        if (!response.destroyed) response.end();
      };
      response.on("drain", send);
      send();
      return;
    }
    if (mode === "status") {
      reply(Number(rest[0]));
      response.end("<html>an error page with https://secret.example/</html>");
      return;
    }
    if (mode === "redirect") {
      reply(302, { Location: `${this.origin}/ok/${rest.join("/")}` });
      response.end();
      return;
    }
    if (mode === "signed" && Number(url.searchParams.get("token")) < this.#expired) {
      reply(403);
      response.end("<Error><Code>ExpiredToken</Code></Error>");
      return;
    }

    const name = rest.join("/");
    const bytes = this.#files[name] ?? (await load(name));
    // Opening an archive takes two requests, for its end and its header.
    const opened = this.#log.filter((other) => other.mode === mode && other.range).length > 2;
    const version = ["replaced", "swapped"].includes(mode) && opened ? "two" : "one";
    const etags: Record<string, Record<string, string>> = {
      weak: { ETag: 'W/"one"' },
      "no-etag": {},
    };
    const etag = etags[mode] ?? { ETag: `"${version}"` };
    const match = request.headers["if-match"];
    if (match !== undefined && match !== `"${version}"` && mode !== "swapped") {
      reply(412, etag);
      response.end();
      return;
    }
    const parsed = /^bytes=(\d*)-(\d*)$/.exec(range ?? "");
    if (!parsed) {
      reply(400);
      response.end();
      return;
    }
    const size = bytes.length;
    const start = parsed[1] === "" ? Math.max(0, size - Number(parsed[2])) : Number(parsed[1]);
    const end = parsed[1] === "" ? size : Math.min(size, Number(parsed[2]) + 1);
    const body = bytes.subarray(start, end);
    const from = mode === "wrong-range" ? start + 1 : start;
    const headers: Record<string, string | number> = {
      ...etag,
      "Content-Length": body.length,
      "Content-Range": `bytes ${from}-${end - 1}/${size}`,
    };
    if (mode === "encoded") headers["Content-Encoding"] = "br";
    if (mode === "hidden") headers["Access-Control-Expose-Headers"] = "Content-Length";
    reply(206, headers);
    if (mode === "short" && opened) {
      response.write(body.subarray(0, body.length / 2));
      setTimeout(() => response.destroy(), 20);
      return;
    }
    if ((mode === "stuck" && opened) || (mode === "slow" && body.length > 100_000)) {
      response.write(body.subarray(0, 10));
      return;
    }
    entry.sent = body.length;
    response.end(body);
  }
}
