/** Compiled only. A strict project for browsers without Node.js types. */
import * as ga from "gagarchive-browser";

const source: ga.FetchSource = await ga.fetchSource("/a.gga", { suffixBytes: 100 });
const reader: ga.Reader = await ga.openArchive(source, { signal: AbortSignal.timeout(5) });
await ga.openArchive(new Blob());
export const body = new Response(await reader.stream("a"));
for await (const batch of reader.entryBatches()) batch satisfies ga.Entry[];

// @ts-expect-error A browser has no paths. Use fetchSource for a URL.
await ga.openArchive("a.gga");
// @ts-expect-error Only the Node.js package can write.
ga.createWriter;
// @ts-expect-error Only the Node.js package has this method.
await reader.verifyIndex();
