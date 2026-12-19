"""Build an archive from ordered in-memory entries, then read it back."""

import io

import gagarchive as ga

notes = {
    "data/hello": "Привет".encode(),
    "data/report.json": b'{"ok": true}',
    "data/zeros": bytes(200_000),
}

archive, index = io.BytesIO(), io.BytesIO()
with ga.Writer(archive, index) as writer:
    writer.add_directory("data")
    # Python orders str by code point, which equals UTF-8 byte order.
    for path in sorted(notes):
        writer.add_file(path, notes[path])

with ga.open_archive(archive, index) as reader:
    reader.verify()
    assert reader.read("data/hello") == notes["data/hello"]
    for entry in reader.entries():
        print(entry.path, entry.kind, entry.original_size)
    print(reader.info.archive_size, "archive bytes")
