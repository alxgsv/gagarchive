"""Reproduce the Gagarchive v1 test vectors with Python 3.10+ and no dependencies."""

import argparse
import json
from dataclasses import dataclass
from hashlib import sha256
from pathlib import Path
from struct import pack
from uuid import UUID

OUT = Path(__file__).resolve().parent / "vectors"
UNKNOWN_TIME = -(1 << 63)
ZERO_DIGEST = bytes(32)

# Fixed frame bytes avoid compressor-version dependencies. The checksummed
# frame has one raw byte. The second uses a single run-length encoded block.
CHECKSUM = bytes.fromhex("28 b5 2f fd 24 01 09 00 00 61 5b 6e 8c a9")
REPEATED = bytes.fromhex("28 b5 2f fd 20 40 03 02 00 61")
WINDOW_8 = bytes.fromhex("28 b5 2f fd 00 68 09 00 00 61")
WINDOW_16 = bytes.fromhex("28 b5 2f fd 00 70 09 00 00 61")


@dataclass(frozen=True)
class Entry:
    name: str | bytes
    data: bytes | None = b""  # None denotes a directory.
    frame: bytes | None = None
    mode: int = 0xFFFF
    mtime: int = UNKNOWN_TIME
    offset: int | None = None  # Overrides for malformed cursor examples only.

    @property
    def path(self):
        return self.name if isinstance(self.name, bytes) else self.name.encode()


def digest(data):
    return sha256(data).digest()


def fixture_id(name):
    if name == "single":
        return UUID("00112233-4455-4677-8899-aabbccddeeff")
    # Stable UUIDv4-shaped values for test fixtures only.
    return UUID(bytes=digest(name.encode())[:16], version=4)


def footer(index_size, root_size, root_digest):
    return pack("<8sIIQQ32s", b"GAGFOOT", 1, 0, index_size, root_size, root_digest)


def build(name, pages):
    uid = fixture_id(name)
    body = bytearray(pack("<8sII16s", b"GAGARCH", 1, 0, uid.bytes))
    index = bytearray(b"GAGINDEX")
    descriptors = bytearray()
    entries = []
    for number, group in enumerate(pages, 1):
        page = bytearray()
        for item in group:
            raw = item.data or b""
            stored = item.frame if item.frame is not None else raw
            offset = len(body) if item.offset is None else item.offset
            directory = item.data is None
            codec = int(item.frame is not None)
            checksum = ZERO_DIGEST if directory else digest(raw)
            page += pack("<IBBHqQQQ32s", len(item.path), directory, codec,
                         item.mode, item.mtime, offset, len(stored), len(raw), checksum)
            page += item.path
            body += stored
            entries.append(dict(
                path_hex=item.path.hex(), page=number, kind=int(directory),
                codec=codec, mode=item.mode, mtime_ns=str(item.mtime),
                data_offset=offset, stored_size=len(stored), original_size=len(raw),
                content_digest=checksum.hex(), data_hex=None if directory else raw.hex(),
            ))
        key = group[0].path
        descriptors += pack("<QQII32s", len(index), len(page), len(group),
                            len(key), digest(page)) + key
        index += page

    size = len(index) + 64 + len(descriptors) + 64
    root = pack("<8sII16sQQQQ", b"GAGROOT", 1, 0, uid.bytes, len(body) + size,
                size, len(entries), len(pages)) + descriptors
    index += root + footer(size, len(root), digest(root))
    archive = bytes(body + index)
    expected = dict(archive_id=str(uid), archive_size=len(archive), index_size=size,
                    root_size=len(root), archive_sha256=digest(archive).hex(),
                    index_sha256=digest(index).hex(), entries=entries)
    return archive, bytes(index), expected


def valid_inputs():
    yield "empty", []
    yield "single", [[Entry("a", b"abc")]]
    yield "directories", [[Entry("d", None, mode=0o755), Entry("d/c:x", b"1"),
                           Entry("d/empty", None), Entry("d/sub", None),
                           Entry("d/sub/a", b"abc", mode=0o640, mtime=-1)]]
    yield "empty-files", [[Entry("a"), Entry("b"), Entry("c", b"x"), Entry("d")]]
    yield "multipage", [[Entry("p", None), Entry("p-", b"-")],
                        [Entry("p/x", b"x")], [Entry("p/y", b"y"), Entry("q")]]
    names = ["# %", "A", "a", "cafe\u0301", "café", "Ель", "Фото", "Фото/🪿",
             "яблоко", "ёлка", "Өрүк", "مرحبا", "東京", "Ａ", "👩", "👩\u200d💻"]
    rows = [Entry(path, None if path == "Фото" else b"") for path in names]
    yield "unicode", [rows[i:i + 4] for i in range(0, len(rows), 4)]
    yield "bom", [[Entry("a", b"1")], [Entry("\ufeffa", b"2")]]
    yield "zstd", [[Entry("a", b"a", CHECKSUM), Entry("b", b"a", WINDOW_8)]]
    yield "mixed", [[Entry("a", b"abc"), Entry("b", b"a" * 64, REPEATED)]]


def flip(data, position):
    changed = bytearray(data)
    changed[position] ^= 1
    return bytes(changed)


def invalid_inputs(single):
    # Each corruption in Appendix A changes exactly one octet.
    for name, pos, reason in [
        ("reserved", 12, "archive header reserved field"),
        ("uuid", 16, "archive UUID mismatch"),
        ("content", 32, "content digest mismatch"),
        ("marker", 35, "index magic"),
        ("page", 115, "page digest mismatch"),
        ("root", 236, "root digest mismatch"),
    ]:
        yield name, flip(single, pos), reason
    yield "footer", flip(single, -1), "root digest mismatch"
    yield "length", single[:32] + b"x" + single[32:], "archive length mismatch"

    # Malformed records are encoded before hashing so page and root digests match.
    a, b, c = Entry("a", b"x"), Entry("b", b"x", offset=32), Entry("c", b"x")
    cases = [
        ("overlap", [[a, b, c]], "noncontiguous payloads within a page"),
        ("cross-page", [[a], [b], [c]], "noncontiguous payloads between pages"),
        ("first-offset", [[Entry("a", b"x", offset=33)], [Entry("b", b"x")]],
         "first payload offset differs from 32"),
        ("last-offset", [[a], [b]], "last payload ends before the index"),
        ("drive", [[Entry("c:file")]], "initial ASCII drive prefix"),
        ("missing-parent", [[Entry("p/x")]], "missing parent directory"),
        ("checksum", [[Entry("a", b"a", flip(CHECKSUM, -1))]], "Zstandard Content_Checksum"),
        ("window", [[Entry("a", b"a", WINDOW_16)]], "declared window exceeds 8 MiB"),
    ]
    for i, path in enumerate(["80", "c0af", "eda080", "f09faa", "f4908080"], 1):
        cases.append((f"utf8-{i}", [[Entry(bytes.fromhex(path))]], "invalid UTF-8"))
    for name, pages, reason in cases:
        yield name, build(name, pages)[0], reason


def vectors():
    files = {}
    valid, invalid = {}, {}
    for name, pages in valid_inputs():
        archive, index, expected = build(name, pages)
        files[name + ".gga"] = archive
        files[name + ".ggi"] = index
        valid[name] = expected
    valid["multipage"]["subtrees"] = {"": ["p", "p-", "p/x", "p/y", "q"],
                                     "p": ["p/x", "p/y"]}
    valid["unicode"]["absent"] = ["!", "cafe", "ФОТО", "🪿"]
    for name, data, reason in invalid_inputs(files["single.gga"]):
        files["invalid/" + name + ".gga"] = data
        invalid[name] = dict(archive_sha256=digest(data).hex(), reject=reason)

    # Only the footer exists. A test source should reject any further read.
    r = 1 << 61
    manifest = dict(
        version=1, valid=valid, invalid=invalid,
        reject_pairs=[["invalid/reserved.gga", "single.ggi"],
                      ["invalid/uuid.gga", "single.ggi"],
                      ["invalid/length.gga", "single.ggi"],
                      ["invalid/footer.gga", "single.ggi"]],
        reject_lookup=dict(archive="invalid/overlap.gga", path="a"),
        oversized_root=dict(index_size=str(r + 136),
                            footer_hex=footer(r + 136, r, ZERO_DIGEST).hex()),
    )
    files["manifest.json"] = (json.dumps(manifest, indent=2, ensure_ascii=False) + "\n").encode()
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="compare without writing")
    args = parser.parse_args()
    files = vectors()
    for name, data in files.items():
        path = OUT / name
        if args.check:
            if not path.is_file() or path.read_bytes() != data:
                raise SystemExit(f"Missing or inconsistent vector: {path}")
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
    print(f"{'Verified' if args.check else 'Generated'} {len(files)} files")


if __name__ == "__main__":
    main()
