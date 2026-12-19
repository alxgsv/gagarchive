# Gagarchive File Format Specification

| Field | Value |
| --- | --- |
| Version | 1 |
| Status | Draft |
| Last updated | 2026-12-18 |
| Archive extension | `.gga` |
| External index extension | `.ggi` |

## Overview

Gagarchive stores a tree of regular files and directories in one immutable
archive. A reader can locate a file by path and retrieve it with byte-range
reads. Each file is stored verbatim or compressed independently.

Every archive embeds its own index. An optional external copy of that index
lets a reader browse the tree while the archive is offline or awaiting
restoration from cold storage. Each index describes exactly one archive.

The binary encoding may change while this specification is a draft.
Implementers should record the revision they target.

## 1. Conventions and scope

The words **MUST**, **MUST NOT**, **SHOULD**, **SHOULD NOT**, and **MAY** carry
their [RFC 2119](https://www.rfc-editor.org/rfc/rfc2119.html) meanings only
when capitalized, following [RFC 8174](https://www.rfc-editor.org/rfc/rfc8174.html).

Version 1 covers regular files, directories, paths, modification times, and
basic permission bits. It excludes multi-volume files, links, device nodes,
ownership, extended attributes, encryption, and in-place updates. A writer
MUST report unsupported source entries or omissions to the caller. It MUST NOT
silently follow symbolic links.

Sections 2–9 specify the format and its processing rules. Appendices A–D
provide examples and interoperability tests.

### 1.1. Terminology

| Term | Meaning |
| --- | --- |
| File | A regular file in the archived tree, possibly empty. |
| Directory | A container for files and other directories, possibly empty. |
| Root directory | The implicit top-level directory of the tree. It has no entry of its own. |
| Path | The unique name of a file or directory relative to the root directory. |
| Entry | One index record describing a file or directory at a given path. |
| Payload | The stored bytes of a file, either verbatim or compressed. |
| Index page | A sequence of complete entries sorted by path. |
| Index root | A fixed-size header followed by one descriptor per index page. |

A **writer** produces archives. An **index reader** lists and locates entries
without requiring the archive. An **archive reader** also retrieves and decodes
file contents. A **validator** checks an entire archive. Implementations MAY
provide any combination of these roles.

## 2. Data model and naming

An archive represents one snapshot. Creating a different snapshot, including
repacking it with different storage parameters, MUST generate a new archive
identifier. Byte-for-byte copies retain their identifier. The identifier is a
random UUIDv4 encoded as 16 octets in network order per
[RFC 9562, Section 5.4](https://www.rfc-editor.org/rfc/rfc9562.html#section-5.4).

The conventional archive extension is `.gga`. To derive the external index
name, replace only the final `.gga` with `.ggi`, preserving the directory
and the rest of the name. For example, `photos/2024.12.gga` pairs with
`photos/2024.12.ggi`. The reverse substitution locates a candidate archive.

Readers SHOULD look for that sibling when the caller has not supplied an
explicit location. Names and locations are discovery hints. Section 6.3
defines the checks required before using an external index for extraction.
Neither file contains a required storage path or URL.
Renaming an archive does not change any bytes in it.

An external index MUST be a byte-for-byte copy of the embedded index,
including its initial magic and footer. A writer MAY omit the external copy.
It MUST always write the embedded index.

## 3. Binary conventions and layout

An octet is eight bits. All sizes and offsets count octets. All integers are
little-endian. `u8`, `u16`, `u32`, and `u64` are unsigned integers of the
indicated width. `i64` is a signed two's-complement integer. `bytes[n]` is a
sequence of exactly `n` octets. UUIDs, digests, and magic values are byte
sequences. Table offsets are relative to the start of the structure in that
table. Strings have no terminator. Structures have no implicit padding.

All offsets are zero-based. The two stored offsets have different origins.

| Field | Offset zero |
| --- | --- |
| `data_offset` | First octet of the archive (`GAGARCH` followed by NUL) |
| `page_offset` | First octet of the index (`GAGINDEX`) |

All intervals use the half-open form `[start, end)`. All digests are the 32
raw octets of [SHA-256](https://www.rfc-editor.org/rfc/rfc6234.html). A
hashed region MUST be shorter than 2^61 octets, including decoded file data
when computing a file digest.

Writers MUST set every `version` field to 1 and every `reserved` field to
zero. Version 1 readers MUST reject a nonzero `reserved` field, an
unsupported version, or an unknown entry kind or codec in any structure
they read.

```text
Archive (.gga)                                              end of archive
+----------+---------------+----------+-----------+------------+-----------+
| Header   | File payloads | Magic    | Pages     | Index root | Footer    |
| 32       | 0 or more     | 8        | 0 or more | >= 64      | 64        |
+----------+---------------+----------+-----------+------------+-----------+
0         32               B          B+8         D            F           A
                           |<---------------- I octets ------------------->|
                           +----------+-----------+------------+-----------+
External index (.ggi)      | Magic    | Pages     | Index root | Footer    |
                           +----------+-----------+------------+-----------+
                           0          8           I-64-R       I-64        I
```

| Symbol | Meaning |
| --- | --- |
| `A` | Total archive size, including the index |
| `I` | Total index size, including the 8-octet magic and 64-octet footer |
| `R` | Index root size, including its header and all page descriptors |
| `B = A - I` | Absolute start of the embedded index |
| `F = A - 64` | Absolute start of the archive footer |
| `D = F - R` | Absolute start of the index root in the archive |

The archive MUST have `A >= 168`, `136 <= I <= A - 32`, and
`64 <= R <= I - 72`. Every encoded size and computed offset MUST fit in
`u64`. Readers MUST check bounds before subtraction, addition, allocation,
or conversion to a platform-specific integer type.

### 3.1. Archive header

| Offset | Type | Field | Value |
| ---: | --- | --- | --- |
| 0 | bytes[8] | magic | `47 41 47 41 52 43 48 00` (`GAGARCH` and NUL) |
| 8 | u32 | version | 1 |
| 12 | u32 | reserved | 0 |
| 16 | bytes[16] | archive_id | UUIDv4 |

The payload region starts immediately after the header. Section 5 defines
its exact relationship to the entries.

### 3.2. Footer

The final 64 octets are identical in the archive and its external index.
A reader can discover both variable-length regions with one suffix read.

| Offset | Type | Field | Value |
| ---: | --- | --- | --- |
| 0 | bytes[8] | magic | `47 41 47 46 4f 4f 54 00` (`GAGFOOT` and NUL) |
| 8 | u32 | version | 1 |
| 12 | u32 | reserved | 0 |
| 16 | u64 | index_size | `I` |
| 24 | u64 | root_size | `R` |
| 32 | bytes[32] | root_digest | SHA-256 of the `R` octets immediately preceding this footer |

The digest of the index root covers every page descriptor, including each
page digest. A reader can therefore check one page without reading its
neighbors. The index magic and footer are outside the scope of `root_digest`.

## 4. Index

Every index MUST start with the eight octets `47 41 47 49 4e 44 45 58`
(`GAGINDEX`, no terminator). This marker occupies archive interval
`[B, B + 8)` and external index interval `[0, 8)`. The index pages follow
the marker. The index root MUST immediately follow the pages and end
exactly where the footer begins.

### 4.1. Index root

The index root starts with a 64-octet header followed by exactly
`page_count` variable-length descriptors. The header and descriptors
MUST occupy exactly `R` octets.

| Offset | Type | Field | Value |
| ---: | --- | --- | --- |
| 0 | bytes[8] | magic | `47 41 47 52 4f 4f 54 00` (`GAGROOT` and NUL) |
| 8 | u32 | version | 1 |
| 12 | u32 | reserved | 0 |
| 16 | bytes[16] | archive_id | Same UUID as the archive header |
| 32 | u64 | archive_size | `A`, even in an external index |
| 40 | u64 | index_size | `I`, matching the footer |
| 48 | u64 | entry_count | Total files and explicit directories |
| 56 | u64 | page_count | Number of index pages |

For an empty archive, both counts are zero, `R = 64`, `I = 136`, and
`A = 168`. The index root immediately follows the index magic.

### 4.2. Page descriptor

| Offset | Type | Field | Meaning |
| ---: | --- | --- | --- |
| 0 | u64 | page_offset | Byte offset from the beginning of the index |
| 8 | u64 | page_size | Encoded length of the page |
| 16 | u32 | entries | Number of entries in this page, at least one |
| 20 | u32 | key_size | Length of the first path in octets |
| 24 | bytes[32] | page_digest | SHA-256 of the exact encoded page |
| 56 | bytes[key_size] | first_path | Exact path bytes of the first entry |

Descriptors MUST follow page order. If pages exist, the first descriptor
MUST have `page_offset = 8`. Pages MUST be contiguous, disjoint, and fill
`[8, I - 64 - R)` in the index.
The sum of all descriptor entry counts MUST equal `entry_count`.

A page consists solely of the indicated number of complete entry records.
Records MUST consume the page exactly. Pages are uncompressed. Each page
MUST be at most 1,048,576 octets. Writers SHOULD target roughly 65,536
octets per page to limit transfer for a single lookup.

### 4.3. Paths and ordering

A path MUST be a well-formed [UTF-8](https://www.rfc-editor.org/rfc/rfc3629.html)
sequence of 1 to 65,535 octets relative to the root directory. The only
separator is ASCII `/`. Empty components, components equal to `.` or `..`,
NUL, and backslash are forbidden. Directory paths have no trailing slash.
The first two octets of the complete path MUST NOT match `^[A-Za-z]:`.
This excludes both `C:/x` and `c:x`. The path `d/c:x` is valid in the
archive, subject to filesystem restrictions on extraction (Section 9).

Writers and readers MUST compare complete paths lexicographically by
unsigned UTF-8 octet. At the first difference, the smaller octet sorts
first. A proper prefix sorts before the longer path. Equality requires
identical octets. Implementations MUST NOT apply Unicode normalization,
case folding, or locale-specific collation when building or searching the
index. An initial `ef bb bf` encodes U+FEFF as part of the path. Readers
and writers MUST preserve it, including in descriptor keys. Appendix C
gives test vectors.

Each entry describes either a regular file or a directory. Every parent
directory except the root directory MUST have its own entry with `kind = 1`.
A file MUST NOT have children. For example, the file `photos/a.jpg`
requires a directory entry for `photos`. A file entry at `photos` would
make that tree invalid.

Entry paths MUST be strictly increasing across the entire index, including
page boundaries. Duplicate paths are invalid. Descriptor keys follow the
same order. Every path on a page MUST be greater than or equal to that
page's key and strictly less than the next key, if present.

## 5. Entries and payloads

### 5.1. Entry record

| Offset | Type | Field | Meaning |
| ---: | --- | --- | --- |
| 0 | u32 | path_size | Length of the path in octets |
| 4 | u8 | kind | 0 for a regular file, 1 for a directory |
| 5 | u8 | codec | 0 for Store, 1 for Zstandard |
| 6 | u16 | mode | POSIX permission bits `0000`–`0777` (octal), or `0xffff` if unknown |
| 8 | i64 | mtime_ns | Nanoseconds since 1970-01-01 00:00:00 UTC, ignoring leap seconds, or `-2^63` if unknown |
| 16 | u64 | data_offset | Byte offset from the beginning of the archive |
| 24 | u64 | stored_size | Length of the encoded payload |
| 32 | u64 | original_size | Length of the decoded file |
| 40 | bytes[32] | content_digest | SHA-256 of decoded file contents, or 32 zero octets for a directory |
| 72 | bytes[path_size] | path | Path as defined in Section 4.3 |

Each record occupies exactly `72 + path_size` octets.

### 5.2. Payload placement

Start a cursor at archive offset 32. In index order, each entry MUST have
`data_offset` equal to the cursor. Advance it by `stored_size`. The final
cursor MUST equal `B`. This rule forbids gaps, shared payloads, and overlaps.
Zero-length entries may share an offset.

Directories and empty files MUST use Store with both sizes zero. An empty
file has the SHA-256 digest of the empty byte string. A directory has the
all-zero digest. Neither requires a payload read.

### 5.3. Codecs

* **Store (0).** The payload is the original file. Both sizes MUST be equal.
* **Zstandard (1).** The payload MUST be exactly one standard
  [RFC 8878](https://www.rfc-editor.org/rfc/rfc8878.html) Zstandard frame.
  The declared [`Window_Size`](https://www.rfc-editor.org/rfc/rfc8878.html#section-3.1.1.1.2)
  MUST NOT exceed 8,388,608 octets (8 MiB), regardless of the actual memory
  used by the decoder. For a single-segment frame, `Window_Size` equals
  `Frame_Content_Size`. Readers MUST check this limit before allocating
  the decoding window. The frame MUST NOT require a dictionary or
  carry a dictionary ID field. Skippable
  frames, concatenated frames, and trailing bytes are forbidden. If present,
  the frame content size MUST match `original_size`. If the frame carries
  a `Content_Checksum`, readers decoding the file MUST verify it and
  reject a mismatch even if the decoded file's SHA-256 matches. Writers
  MAY omit this optional frame checksum.

Archive readers MUST support both codecs. Writers MAY implement Store alone.
Writers SHOULD use Store when compression provides no size benefit. No file
depends on another file's compression state.

## 6. Reading and validation

### 6.1. Opening an archive or index

1. For object length `L`, reject `L < 136` before computing the footer
   offset. Read the last 64 octets. Check the footer magic, version,
   and reserved field. Require `136 <= I <= L`
   and `64 <= R <= I - 72`. For an external index require `I = L`. For
   an archive require `I <= L - 32`. Readers MUST check these bounds and
   `R < 2^61` before allocating storage for the root or issuing a read
   based on `R`. A larger initial suffix read may already contain the root.
2. Read the index root at `[L - 64 - R, L - 64)`. Verify its digest against
   `root_digest` before using its descriptors. Check the header (including
   magic, version, reserved field, UUID, and sizes), descriptor bounds,
   ordering, and counts. Apply all Section 3 size constraints using the
   archive size `A` from the index root. For an archive require `A = L`.
3. When opening the archive itself, validate the archive header and match
   its UUID to the UUID in the index root. An external index can be read
   without the archive header.
4. Set `base = L - I`. This gives zero for an external index. Check
   `[base, base + 8)` for `GAGINDEX`. A range reader MAY defer this check
   for a point lookup if those octets are outside the requested ranges.
   A reader that observes an incorrect marker MUST reject the index.
5. When a page is needed, read `[base + p, base + p + n)` for its
   descriptor's offset `p` and length `n`. The offset already includes
   the marker. Validate the page as specified in Section 6.2.

Apart from the permitted deferral in step 4, readers MUST perform these
checks before trusting the corresponding offsets.
An index reader MAY open an external index without access to the archive.

### 6.2. Looking up a path

Find the last descriptor whose `first_path` is less than or equal to the
requested path. If there is none, the path is absent. Otherwise read the
selected page and search for the exact path. A valid page with no match
indicates absence.

Before using a page for a lookup or listing, readers MUST perform the
following checks on the entire page, including records after a matching path.

1. Verify `page_digest`, the record count, exact consumption of the page,
   and equality of its first path with the descriptor key (Section 4.2).
2. Check all paths, strict ordering, and the descriptor's key interval
   (Section 4.3). Check the entry fields, including sizes, kinds, codecs,
   modes, and the rules for directories and empty files (Section 5).
   Reject any `original_size >= 2^61` before decoding.
3. Require `32 <= data_offset <= B` and `stored_size <= B - data_offset`
   for every record. For consecutive records on the page, the next
   `data_offset` MUST equal the preceding `data_offset + stored_size`.
4. On the first page require the first offset to equal 32. On the last
   page require the last offset plus its stored size to equal `B`.
   Both checks apply to a single-page index.

Readers MUST reject a failed check. A point lookup need not read neighboring
pages to check the payload cursor or find parents, or decode unrelated
payloads. Section 6.4 defines full validation.

To extract a nonempty file, fetch `[data_offset, data_offset + stored_size)`
from the archive. Decode the payload, consuming exactly `stored_size` octets. Reject
output exceeding `original_size` immediately. Both the final length and
content digest MUST match the entry. A streaming API MUST report any final
verification failure and document that bytes delivered before completion
are provisional.

For a recursive listing of the root directory, use the empty prefix and
return all entries in order. The empty prefix is a query, never a stored
path. For the descendants of a directory `p`, use the prefix `p/` so
`photos-old` stays outside the subtree of `photos`. Start at the first
path greater than or equal to the prefix, advancing to the next page if
the candidate page ends before that path. Continue across pages until
the first nonmatching path or the end of the index.

### 6.3. Matching an external index

Before using an external index to read a payload, an archive reader MUST
complete the following checks.

1. Open the external index under Section 6.1 and validate each page it
   uses under Section 6.2.
2. Require the actual archive length to equal `archive_size` in the
   external index root.
3. Validate the entire 32-octet archive header under Section 3.1, including
   magic, version, reserved field, and UUIDv4 encoding. Require the UUID
   to equal `archive_id` in the external index root.
4. Require byte-for-byte equality of the two 64-octet footers.

These checks do not require reading the embedded index root or pages.
The reader MAY cache results while both object versions remain unchanged.
If any check fails, it MUST reject the pairing. It MAY report the failure
and reopen the archive using only its embedded index.

If the archive is unavailable, the index remains usable for browsing. A
reader MUST distinguish an unchecked pairing from a confirmed mismatch.
Matching names, lengths, or user-supplied metadata alone MUST NOT be reported
as verification of archive contents.

### 6.4. Levels of validation

A point lookup validates only the structures it consumes. A full validator
MUST open the archive under Section 6.1, check the index magic, validate
every page under Section 6.2, check all parent relationships, carry the
Section 5.2 cursor across all page boundaries, and verify every file.
If asked to validate an external copy against the archive in full, it MUST
compare the entire index byte for byte with the archive suffix.

A reader MUST distinguish absence from unavailable data, malformed input,
integrity failure, unsupported features, and local resource limits. In
particular, a failed page read MUST NOT produce a successful empty listing.

## 7. Writing and recovery

A writer can emit the header and payloads sequentially in path order while
recording entry metadata. It can spool completed pages outside the output
stream. After the last payload it can determine all page sizes and descriptor
lengths, compute `A`, `I`, and `R`, and append `GAGINDEX`, the pages, the
index root, and the footer in that order. This procedure requires no
backward writes to the archive.

Writers MUST publish only complete archives as successful outputs. When
producing a pair, a writer SHOULD publish the archive first and then the
external index. Readers MUST tolerate discovering either object alone.

To regenerate an external index, open the archive, validate the index
magic, structures, and page digests, and copy `[A - I, A)` verbatim. No payload
decoding is required. If the embedded index is damaged, a known-good
external copy can assist explicit recovery. Both copies contain the only
mapping from paths to payloads. Loss of both can make recovery impossible.

## 8. Compatibility

Version 1 has no optional extension blocks. Writers MUST NOT append bytes
after the footer. A change to record interpretation, layout, or codec
assignment requires a new format version. A reader encountering unknown
format features MUST fail explicitly. Applications SHOULD retain the
original bytes when migrating archives to a new version.

## 9. Security considerations

* **Untrusted input.** Readers MUST validate magic values, lengths, counts,
  integer arithmetic, and bounds before following offsets. They MUST enforce
  resource limits on metadata, decoder memory, and decoded output. An
  implementation MAY decline an otherwise valid archive under local limits.
* **Filesystem extraction.** Extractors MUST confine writes to the chosen
  destination, including when existing filesystem entries are links or
  change during extraction. They MUST reject unsafe platform-specific names
  and detect collisions caused by case folding or normalization. They MUST
  avoid overwriting existing files without explicit authorization. They
  SHOULD verify temporary output before publishing it under the final name.
* **Integrity and authenticity.** Digests detect corruption. Anyone able to
  replace the archive can recompute them. UUIDs do not prove authorship.
  Applications requiring authenticity need a trusted digest or signature
  obtained through a trusted channel.
* **Privacy.** The index exposes all paths, sizes, timestamps, permission
  bits, and content digests. Digests can reveal the presence of known files.
  Protect external indexes and their backups accordingly.
  Byte-range access alone provides no per-file access control.

## 10. Normative references

- [RFC 2119](https://www.rfc-editor.org/rfc/rfc2119.html) and
  [RFC 8174](https://www.rfc-editor.org/rfc/rfc8174.html) — BCP 14 requirement levels.
- [RFC 3629](https://www.rfc-editor.org/rfc/rfc3629.html) — UTF-8.
- [RFC 6234](https://www.rfc-editor.org/rfc/rfc6234.html) — SHA-256.
- [RFC 8878](https://www.rfc-editor.org/rfc/rfc8878.html) — Zstandard.
- [RFC 9562](https://www.rfc-editor.org/rfc/rfc9562.html) — UUIDs.

## Appendix A. Interoperability vector

The following complete archive contains one file named `a` whose three
octets are ASCII `abc` without a newline. It uses Store, unknown mode,
unknown modification time, and UUID `00112233-4455-4677-8899-aabbccddeeff`.
The first column is a hexadecimal offset and is excluded from the data.

```text
0000  47 41 47 41 52 43 48 00 01 00 00 00 00 00 00 00
0010  00 11 22 33 44 55 46 77 88 99 aa bb cc dd ee ff
0020  61 62 63 47 41 47 49 4e 44 45 58 01 00 00 00 00
0030  00 ff ff 00 00 00 00 00 00 00 80 20 00 00 00 00
0040  00 00 00 03 00 00 00 00 00 00 00 03 00 00 00 00
0050  00 00 00 ba 78 16 bf 8f 01 cf ea 41 41 40 de 5d
0060  ae 22 23 b0 03 61 a3 96 17 7a 9c b4 10 ff 61 f2
0070  00 15 ad 61 47 41 47 52 4f 4f 54 00 01 00 00 00
0080  00 00 00 00 00 11 22 33 44 55 46 77 88 99 aa bb
0090  cc dd ee ff 2d 01 00 00 00 00 00 00 0a 01 00 00
00a0  00 00 00 00 01 00 00 00 00 00 00 00 01 00 00 00
00b0  00 00 00 00 08 00 00 00 00 00 00 00 49 00 00 00
00c0  00 00 00 00 01 00 00 00 01 00 00 00 94 d7 84 d6
00d0  71 73 91 0e 9b ff 15 88 7f db 81 7d ab eb 62 77
00e0  83 01 8e 83 6d 28 b5 0d ac 99 a3 69 61 47 41 47
00f0  46 4f 4f 54 00 01 00 00 00 00 00 00 00 0a 01 00
0100  00 00 00 00 00 79 00 00 00 00 00 00 00 3d 64 6b
0110  ff 4b 62 2e 9f 6b 86 0c e8 44 f7 a9 ae c9 1c 2e
0120  b8 f4 f6 85 a0 71 a0 1f ae d9 64 ec 2b
```

The following offsets and sizes are decimal.

| Region | Archive interval | External index interval |
| --- | --- | --- |
| Header | [0, 32) | Absent |
| Payload | [32, 35) | Absent |
| Index magic | [35, 43) | [0, 8) |
| Page | [43, 116) | [8, 81) |
| Index root | [116, 237) | [81, 202) |
| Footer | [237, 301) | [202, 266) |

| Object | SHA-256 in hexadecimal |
| --- | --- |
| Archive, 301 octets | `f991e656548de3539ea797c87b7469f673c72dbef4f1648b49f14f863a5f4e09` |
| External index, 266 octets | `fbb6440c0ce2a3fe6331d0198d7fc972392d7a8882bb5f3c5e5360d26dfb2df8` |

Apply each change independently to the original archive. All offsets below
are decimal archive offsets.

| Change | Expected failure |
| --- | --- |
| Set octet 12 to `01` | Nonzero reserved field in the archive header |
| Set octet 16 to `01` | Archive header and index root UUIDs differ |
| Set octet 32 to `62` | File content digest mismatch |
| Flip one bit at offset 35 | Invalid index magic during full validation, even though `root_digest` still matches |
| Flip one bit at offset 115 | Page digest mismatch |
| Flip one bit at offset 236 | Index root digest mismatch |

## Appendix B. Reading the example over HTTP

Use the same object version across reads, for example by sending a strong
ETag with `If-Match`. Invalidate cached offsets and pairing results if the
version changes. HTTP range ends are inclusive, so `[s, e)` maps to
`bytes=s-(e-1)` when `e > s`. See
[RFC 9110, Section 14](https://www.rfc-editor.org/rfc/rfc9110.html#section-14).

Request the identity representation. Check for status 206, the expected
`Content-Range`, total object size, and returned byte count. A 200 response
may contain the whole archive. A client can cancel that response before
downloading the body and report missing range support.

For the archive in Appendix A, a client with no cached metadata can use
the following ranges on the same object version. Header and footer reads
can run concurrently. The initial suffix response gives the total length.

| Purpose | HTTP Range value | Result |
| --- | --- | --- |
| Footer | `bytes=-64` | `A = 301`, `I = 266`, `R = 121` |
| Header | `bytes=0-31` | Archive UUID |
| Index root | `bytes=116-236` | Page starts at index offset 8, length 73 |
| Index magic and first page | `bytes=35-115` | Check `GAGINDEX`, then hash only the 73 page octets. File `a` starts at archive offset 32, length 3 |
| File | `bytes=32-34` | `abc` |

The index root and footer are adjacent. In this example a single suffix request
for the last 185 octets covers both. A client can choose a larger initial
suffix and fetch any missing part of the index root after reading the footer.

With a previously matched, cached index and a pinned archive version,
only the last request is needed. With just the external index and no
archive access, a reader can locate `a` and report its size.

## Appendix C. Unicode path interoperability tests

### C.1. Ordering and page selection

Use the hexadecimal octets as the authoritative input. The path column
is for display. Construct the entries in memory so the host filesystem
cannot change their spelling. Treat `Фото` as a directory and every other
entry as an empty regular file. Shuffle the input, sort it using Section 4.3,
and split it into pages of four entries each. Page numbers below start at 1.

| Page | Path | path_size | UTF-8 octets in expected sort order |
| ---: | --- | ---: | --- |
| 1 | `# %` | 3 | `23 20 25` |
| 1 | `A` | 1 | `41` |
| 1 | `a` | 1 | `61` |
| 1 | `café` | 6 | `63 61 66 65 cc 81` |
| 2 | `café` | 5 | `63 61 66 c3 a9` |
| 2 | `Ель` | 6 | `d0 95 d0 bb d1 8c` |
| 2 | `Фото` | 8 | `d0 a4 d0 be d1 82 d0 be` |
| 2 | `Фото/🪿` | 13 | `d0 a4 d0 be d1 82 d0 be 2f f0 9f aa bf` |
| 3 | `яблоко` | 12 | `d1 8f d0 b1 d0 bb d0 be d0 ba d0 be` |
| 3 | `ёлка` | 8 | `d1 91 d0 bb d0 ba d0 b0` |
| 3 | `Өрүк` | 8 | `d3 a8 d1 80 d2 af d0 ba` |
| 3 | `مرحبا` | 10 | `d9 85 d8 b1 d8 ad d8 a8 d8 a7` |
| 4 | `東京` | 6 | `e6 9d b1 e4 ba ac` |
| 4 | `Ａ` | 3 | `ef bc a1` |
| 4 | `👩` | 4 | `f0 9f 91 a9` |
| 4 | `👩‍💻` | 11 | `f0 9f 91 a9 e2 80 8d f0 9f 92 bb` |

The first row of each page supplies its descriptor's `first_path` and
`key_size`. An exact lookup of every row should select the indicated page
and return the original path bytes.

- The last key on page 1 ends in U+0065 U+0301. The first key on page 2
  ends in U+00E9. They are distinct even if the displayed names look alike.
- `A`, `a`, and fullwidth `Ａ` (U+FF21) are three distinct keys. U+FF21
  precedes U+1F469 (`👩`) in UTF-8 byte order. Sorting UTF-16 code units
  would reverse that pair.
- `Фото` precedes its child. The shorter emoji path `👩` precedes
  `👩‍💻`, which contains U+200D ZERO WIDTH JOINER.

| Absent lookup | Expected result |
| --- | --- |
| `!` | No candidate page |
| `cafe` | Page 1, no match |
| `ФОТО` | Page 2, no match |
| `🪿` | Page 4, no match |

### C.2. Invalid UTF-8

Each row is a complete candidate path. Reject each input before indexing.
Replacing malformed input with U+FFFD could merge distinct inputs.

| Octets | Reason |
| --- | --- |
| `80` | Isolated continuation octet |
| `c0 af` | Overlong encoding of slash |
| `ed a0 80` | Encoded surrogate U+D800 |
| `f0 9f aa` | Truncated four-octet sequence |
| `f4 90 80 80` | Code point above U+10FFFF |

### C.3. Initial U+FEFF

The `bom` vector places these keys on separate pages. The second
descriptor preserves all four octets of its key. A decoder that strips
an initial byte order mark would incorrectly merge the two paths.

| Page | Path code points | UTF-8 octets | File contents (hex) |
| ---: | --- | --- | --- |
| 1 | U+0061 | `61` | `31` |
| 2 | U+FEFF U+0061 | `ef bb bf 61` | `32` |

## Appendix D. Binary conformance tests

The [test vectors](../tests/vectors/) include archives, external indexes,
and a [JSON manifest](../tests/vectors/manifest.json). The manifest records
expected results for these particular byte sequences. Writers may choose
different UUIDs, page boundaries, or valid Zstandard encodings.

### D.1. Positive cases

For each name in `valid`, open `<name>.gga` alone, list `<name>.ggi` alone,
then read every file using the pair. Compare the listing with `entries`
in order. Verify each lookup, the decoded bytes, and the byte-for-byte
identity of the external index and the archive suffix.

| Vector | Behavior exercised |
| --- | --- |
| `empty` | No pages, minimum sizes, empty root listing |
| `single` | Exact bytes of Appendix A and ranges of Appendix B |
| `directories` | Nested and empty directories, permission bits, negative timestamp, and `d/c:x` |
| `empty-files` | Shared offsets for zero-length entries and a final empty file at `B` |
| `multipage` | The first page ends at `p-`. The first descendant of `p` is `p/x` on the second page. |
| `unicode` | The four pages and absent lookups in Appendix C.1 |
| `bom` | The two distinct keys in Appendix C.3 |
| `zstd` | A frame with a checksum and a frame with an 8 MiB window and no content size |
| `mixed` | Store and Zstandard payloads in one archive |

In the manifest, `path_hex` contains the exact UTF-8 octets. `data_hex`
is the decoded file in hexadecimal, an empty string for an empty file,
or `null` for a directory. Page numbers start at 1. The `mtime_ns` and
virtual index length fields use decimal strings to preserve precision.
The optional `subtrees` object maps directories to their expected recursive
listings, with the empty string denoting the root. Each key in `absent`
should miss.

### D.2. Negative cases

- Full validation of every `invalid/<name>.gga` in `invalid` should fail.
  The `reject` text describes the fault. It does not prescribe API errors.
  In particular, `checksum` has the correct decoded SHA-256 but a wrong
  frame checksum. `window` declares 16 MiB for a one-octet result.
- Each pair in `reject_pairs` should fail Section 6.3 independently of
  any fallback to the embedded index. The two names identify the archive
  and external index, respectively.
- For `reject_lookup`, the requested first record is valid. The second
  overlaps it. A reader should reject the page before returning the file.
  In `cross-page` the same defect spans pages and requires a cursor check
  across page boundaries during full validation.
- For `oversized_root`, simulate an external index of the specified
  `index_size` and supply `footer_hex` as its last 64 octets. Reject
  `R = 2^61` from the footer alone. No large file or allocation is needed.
