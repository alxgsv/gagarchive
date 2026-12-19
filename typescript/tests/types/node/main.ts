/** Compiled only. A strict project for Node.js without the DOM library. */
import { type Entry, GagaError, type Reader, createWriter, openArchive } from "gagarchive";
import { type Archive, PackJob, Selection, Source, extract, pack } from "gagarchive/app";
import { type RestorePlan, S3Client, Transfer } from "gagarchive/s3";

const reader: Reader = await openArchive("a.gga", { index: undefined });
const entry: Entry = await reader.lookup("a");
const exact: bigint = entry.originalSize + entry.dataOffset + reader.info.archiveSize;
const time: bigint | null = entry.mtimeNs;
const stream: ReadableStream<Uint8Array> = await reader.stream("a");
export { exact, stream, time };

// @ts-expect-error An exact size is not a number.
export const size: number = entry.originalSize;
// @ts-expect-error The time can be unknown.
export const known: bigint = entry.mtimeNs;
// @ts-expect-error Entries cannot be changed.
entry.path = "b";
// @ts-expect-error A reader comes from openArchive.
new PackJob();
// @ts-expect-error A source has a size.
await openArchive({ read: () => new Uint8Array() });
// @ts-expect-error The spelling of options is checked.
await openArchive("a.gga", { indx: "a.ggi" });

const writer = await createWriter("a.gga");
await writer.addFile("a", new Uint8Array(), { mtimeNs: 5n, codec: "store" });
// @ts-expect-error A number cannot represent the time exactly.
await writer.addFile("a", new Uint8Array(), { mtimeNs: 5 });
// @ts-expect-error A string is not the contents of a file.
await writer.addFile("a", "text");

const archive: Archive = Source.local("a.gga");
await extract(archive, "out", { selection: Selection.literal(["a"]) });
// @ts-expect-error A list of paths can be literal or patterns.
await extract(archive, "out", { selection: ["a"] });
// @ts-expect-error Bytes have no directory for an index.
await extract(new Uint8Array(), "out");
// @ts-expect-error There is no such compression.
await pack("a", "a.gga", { compression: "gzip" });

const client = await S3Client.create();
const transfer: Transfer = await client.pack("a", "s3://a/b");
const plan: RestorePlan = await client.planRestore("s3://a/b");
const expires: Date | null = plan.before.expiresAt;
export { expires, transfer };
// @ts-expect-error A storage class is spelled as in S3.
await client.pack("a", "s3://a/b", { storageClass: "standard" });
// @ts-expect-error The native object is internal.
client.native;

try {
  await reader.verify();
} catch (error) {
  if (error instanceof GagaError && error.kind === "cancelled") error.code satisfies unknown;
  // @ts-expect-error The categories are a closed list.
  if (error instanceof GagaError && error.kind === "canceled") throw error;
}
