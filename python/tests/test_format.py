"""The Format API against the shared vectors and the Rust implementation."""

from __future__ import annotations

import hashlib
import io
import pickle
import signal
import sys
import threading
import time
from pathlib import Path
from typing import Any
from uuid import UUID

import pytest
from conftest import MANIFEST, VECTORS, Interop

import gagarchive as ga

VALID = sorted(MANIFEST["valid"])


def data(name: str) -> bytes:
    return (VECTORS / name).read_bytes()


class ShortReads(io.BytesIO):
    """Return at most seven bytes per call, as a raw file may do."""

    def read(self, size: int | None = -1, /) -> bytes:
        return super().read(7 if size is None or size < 0 else min(size, 7))


SOURCES: dict[str, Any] = {
    "path": lambda name: VECTORS / name,
    "str": lambda name: str(VECTORS / name),
    "bytes": data,
    "bytearray": lambda name: bytearray(data(name)),
    "memoryview": lambda name: memoryview(data(name)),
    "file": lambda name: io.BytesIO(data(name)),
    "short": lambda name: ShortReads(data(name)),
}


def expected(item: dict[str, Any]) -> dict[str, Any]:
    time = int(item["mtime_ns"])
    return {
        "path": bytes.fromhex(item["path_hex"]).decode(),
        "kind": "directory" if item["kind"] else "file",
        "codec": "zstd" if item["codec"] else "store",
        "mode": None if item["mode"] == 0xFFFF else item["mode"],
        "mtime_ns": None if time == -(2**63) else time,
        "data_offset": item["data_offset"],
        "stored_size": item["stored_size"],
        "original_size": item["original_size"],
        "content_digest": bytes.fromhex(item["content_digest"]),
    }


@pytest.mark.parametrize("source", SOURCES)
@pytest.mark.parametrize("name", VALID)
def test_valid_vectors(name: str, source: str) -> None:
    case = MANIFEST["valid"][name]
    archive, index = f"{name}.gga", f"{name}.ggi"
    make = SOURCES[source]
    readers = {
        "embedded": ga.open_archive(make(archive)),
        "matched": ga.open_archive(make(archive), make(index)),
        "unchecked": ga.open_index(make(index)),
    }
    for pairing, reader in readers.items():
        with reader:
            assert reader.pairing == pairing
            info = reader.info
            assert info.archive_id == UUID(case["archive_id"])
            assert info.archive_size == case["archive_size"]
            assert info.index_size == case["index_size"]
            assert info.entry_count == len(case["entries"])
            reader.verify_index()
            entries = list(reader.entries(batch_size=2))
            for entry, item in zip(entries, case["entries"], strict=True):
                fields = expected(item)
                assert {key: getattr(entry, key) for key in fields} == fields
                assert reader.lookup(entry.path) == entry
                if pairing == "unchecked" or item["data_hex"] is None:
                    kind = ga.UnavailableError if pairing == "unchecked" else ga.UnsupportedError
                    for read in (reader.read, reader.open):
                        with pytest.raises(kind):
                            read(entry.path)
                    continue
                content = bytes.fromhex(item["data_hex"])
                assert reader.read(entry.path) == content
                sink = io.BytesIO()
                assert reader.read_to(entry.path, sink) == entry
                assert sink.getvalue() == content
                with reader.open(entry.path) as stream:
                    assert stream.read() == content
            for directory, paths in case.get("subtrees", {}).items():
                assert [e.path for e in reader.entries(directory)] == paths
            for path in case.get("absent", []):
                with pytest.raises(ga.NotFoundError) as caught:
                    reader.lookup(path)
                assert caught.value.kind == "not_found"
            if pairing == "unchecked":
                with pytest.raises(ga.UnavailableError):
                    reader.verify()
            else:
                reader.verify()


INTEGRITY = {"uuid", "content", "page", "root", "footer", "checksum"}


@pytest.mark.parametrize("source", ["path", "bytes", "short"])
@pytest.mark.parametrize("name", sorted(MANIFEST["invalid"]))
def test_invalid_vectors(name: str, source: str) -> None:
    kind = ga.IntegrityError if name in INTEGRITY else ga.MalformedError
    with pytest.raises(kind):
        ga.open_archive(SOURCES[source](f"invalid/{name}.gga")).verify()


def test_rejected_pairs_lookup_and_oversized_root() -> None:
    for archive, index in MANIFEST["reject_pairs"]:
        integrity = archive in ("invalid/uuid.gga", "invalid/footer.gga")
        with pytest.raises(ga.IntegrityError if integrity else ga.MalformedError):
            ga.open_archive(VECTORS / archive, VECTORS / index)
    case = MANIFEST["reject_lookup"]
    with ga.open_archive(VECTORS / case["archive"]) as reader:
        with pytest.raises(ga.MalformedError):
            reader.lookup(case["path"])

    # A virtual object far larger than memory, with only a footer.
    size = int(MANIFEST["oversized_root"]["index_size"])
    footer = bytes.fromhex(MANIFEST["oversized_root"]["footer_hex"])
    requests: list[tuple[int, int]] = []

    class Virtual:
        position = 0

        def seek(self, offset: int, whence: int = 0) -> int:
            self.position = size + offset if whence == 2 else offset
            return self.position

        def tell(self) -> int:
            return self.position

        def read(self, count: int) -> bytes:
            requests.append((self.position, count))
            return footer

    with pytest.raises(ga.MalformedError):
        ga.open_index(Virtual())
    assert size == 2**61 + 136
    assert requests == [(size - 64, 64)]


@pytest.mark.parametrize("name", ["content", "checksum"])
def test_digest_failure_reaches_every_kind_of_consumer(name: str) -> None:
    reader = ga.open_archive(ShortReads(data(f"invalid/{name}.gga")))
    path = next(e.path for e in reader.entries() if e.is_file())
    with pytest.raises(ga.IntegrityError):
        reader.read(path)
    with pytest.raises(ga.IntegrityError):
        reader.read_to(path, io.BytesIO())
    with reader.open(path) as stream:
        with pytest.raises(ga.IntegrityError):
            stream.read(reader.lookup(path).original_size)
        with pytest.raises(ga.IntegrityError):
            stream.read()


def test_a_small_stream_can_be_read_again_after_an_interruption() -> None:
    class Interrupted(io.BytesIO):
        failure: BaseException | None = None

        def read(self, size: int | None = -1, /) -> bytes:
            if self.failure:
                failure, self.failure = self.failure, None
                raise failure
            return super().read(size)

    source = Interrupted(data("single.gga"))
    reader = ga.open_archive(source)
    path = next(e.path for e in reader.entries() if e.is_file() and e.original_size)
    expected = reader.read(path)
    with reader.open(path) as stream:
        source.failure = KeyboardInterrupt()
        with pytest.raises(KeyboardInterrupt):
            stream.read()
        assert stream.read() == expected


def large_archive(corrupt: bool = False) -> tuple[bytes, bytes]:
    content = b"".join(
        hashlib.sha256(bytes([i % 251, i >> 8 & 255])).digest() for i in range(99999)
    )
    output = io.BytesIO()
    with ga.Writer(output) as writer:
        entry = writer.add_file("large", io.BytesIO(content), codec="store")
    archive = bytearray(output.getvalue())
    if corrupt:
        archive[entry.data_offset + entry.stored_size - 1] ^= 1
    return bytes(archive), content


@pytest.mark.parametrize("source", [bytes, io.BytesIO])
def test_streams_withhold_the_last_block_until_the_digest_matches(source: Any) -> None:
    archive, content = large_archive()
    with ga.open_archive(source(archive)).open("large") as stream:
        assert stream.readable() and not stream.seekable()
        assert b"".join(iter(lambda: stream.read(70_001), b"")) == content

    archive, content = large_archive(corrupt=True)
    stream = ga.open_archive(source(archive)).open("large")
    received = b""
    with pytest.raises(ga.IntegrityError):
        while block := stream.read(1 << 16):
            received += block
    # The caller never holds a complete but unverified file.
    assert 0 < len(received) < len(content)
    assert content.startswith(received)
    # A caller that carries on cannot mistake the failure for the end.
    for _ in range(2):
        with pytest.raises(ga.IntegrityError):
            stream.read(1)


def test_stream_close_stops_reading_the_source() -> None:
    archive, _ = large_archive()
    source = io.BytesIO(archive)
    stream = ga.open_archive(source).open("large")
    assert len(stream.read(100)) == 100
    stream.close()
    stream.close()
    source.seek(12345)
    time.sleep(0.05)
    assert source.tell() == 12345
    with pytest.raises(ValueError):
        stream.read(1)


def test_short_source_is_unavailable_and_callback_errors_are_unchanged() -> None:
    class Truncated(io.BytesIO):
        stop = False

        def read(self, size: int | None = -1, /) -> bytes:
            return b"" if self.stop else super().read(size)

    source = Truncated(data("single.gga"))
    reader = ga.open_archive(source)
    source.stop = True
    with pytest.raises(ga.UnavailableError) as caught:
        reader.read("a")
    assert caught.value.kind == "unavailable"
    with pytest.raises(ga.UnavailableError):
        next(reader.entries())

    failure = ConnectionResetError("from the caller")

    class Broken(io.BytesIO):
        armed = False

        def read(self, size: int | None = -1, /) -> bytes:
            if self.armed:
                raise failure
            return super().read(size)

        def write(self, data: Any, /) -> int:
            raise failure

    broken = Broken(data("single.gga"))
    reader = ga.open_archive(broken)
    with pytest.raises(ConnectionResetError) as raised:
        reader.read_to("a", broken)
    assert raised.value is failure
    broken.armed = True
    for use in (lambda: reader.read("a"), lambda: list(reader.entries()), reader.verify):
        with pytest.raises(ConnectionResetError) as raised:
            use()
        assert raised.value is failure
    # No stale exception is attached to a later, unrelated failure.
    broken.armed = False
    with pytest.raises(ga.NotFoundError):
        reader.lookup("missing")


def test_unsuitable_file_objects_fail_closed(tmp_path: Path) -> None:
    for value in (object(), 5, None, io.StringIO("text" * 99)):
        with pytest.raises(TypeError):
            ga.open_archive(value)  # type: ignore[arg-type]

    class TooMuch(io.BytesIO):
        def read(self, size: int | None = -1, /) -> bytes:
            return super().read((size or 0) + 1)

    with pytest.raises(ValueError):
        ga.open_archive(TooMuch(data("single.gga")))

    class NoCount(io.BytesIO):
        def write(self, data: Any, /) -> int:
            super().write(data)
            return None  # type: ignore[return-value]

    with pytest.raises(TypeError, match="number of bytes"):
        with ga.Writer(NoCount()) as writer:
            writer.add_file("a", b"abc")
    with pytest.raises(ga.UnavailableError) as caught:
        ga.open_archive(tmp_path / "missing.gga")
    assert caught.value.errno == 2
    assert str(tmp_path) not in str(caught.value)
    with pytest.raises(ga.UnsupportedError):
        ga.open_archive(tmp_path)
    assert pickle.loads(pickle.dumps(caught.value)).errno == 2


def test_entries_deliver_earlier_batches_before_a_late_failure() -> None:
    archive = bytearray(data("multipage.gga"))
    with ga.open_archive(bytes(archive)) as reader:
        paths = [entry.path for entry in reader.entries()]
    # The last record of the last page ends just before the 64 + n byte root.
    offset = bytes(archive).rindex(b"GAGROOT\0") - 1
    archive[offset] ^= 1
    reader = ga.open_archive(bytes(archive))
    entries = reader.entries(batch_size=100)
    batch = entries.next_batch()
    assert 0 < len(batch) < len(paths)
    with pytest.raises(ga.IntegrityError):
        next(entries)
    assert entries.next_batch() == []
    with pytest.raises(StopIteration):
        next(entries)


def test_reader_ownership() -> None:
    source = io.BytesIO(data("multipage.gga"))
    with ga.open_archive(source) as reader:
        entries = reader.entries(batch_size=1)
        first = next(entries)
    assert reader.closed and not source.closed
    for use in (lambda: reader.lookup("a"), lambda: reader.info, reader.entries, reader.verify):
        with pytest.raises(ValueError):
            use()
    with pytest.raises(ValueError):
        reader.__enter__()
    # An iterator keeps its own reference to the source.
    rest = list(entries)
    assert first.path < rest[0].path
    assert hash(first) == hash(ga.open_archive(source).lookup(first.path))
    assert repr(first).startswith("Entry(path='")


def test_threads_share_one_file_object() -> None:
    contents = {f"{i:04}": bytes([i % 256]) * (i * 37) for i in range(300)}
    output = io.BytesIO()
    with ga.Writer(output) as writer:
        for path, content in contents.items():
            writer.add_file(path, content)
    reader = ga.open_archive(output)
    failures: list[object] = []

    def work(step: int) -> None:
        for path in list(contents)[::step]:
            if reader.read(path) != contents[path]:
                failures.append(path)
        if [e.path for e in reader.entries(batch_size=3)] != list(contents):
            failures.append("listing")

    threads = [threading.Thread(target=work, args=(n,)) for n in range(1, 7)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(60)
        assert not thread.is_alive()
    assert not failures


def test_a_source_cannot_use_its_own_reader() -> None:
    class Reentrant(io.BytesIO):
        reader: ga.Reader | None = None

        def read(self, size: int | None = -1, /) -> bytes:
            if self.reader:
                self.reader.verify()
            return super().read(size)

    source = Reentrant(data("single.gga"))
    source.reader = reader = ga.open_archive(source)
    caught: list[BaseException] = []

    def verify() -> None:
        try:
            reader.verify()
        except BaseException as error:
            caught.append(error)

    # Use a daemon thread, because the failure would be a deadlock.
    thread = threading.Thread(target=verify, daemon=True)
    thread.start()
    thread.join(10)
    assert not thread.is_alive()
    assert [type(error) for error in caught] == [RuntimeError]
    source.reader = None
    reader.verify()


def test_native_reads_release_the_gil() -> None:
    output = io.BytesIO()
    with ga.Writer(output) as writer:
        writer.add_file("zeros", bytes(400 << 20), codec="zstd")
    reader = ga.open_archive(output.getvalue())
    done = threading.Event()

    def verify() -> None:
        reader.verify()
        done.set()

    thread = threading.Thread(target=verify)
    interval = sys.getswitchinterval()
    sys.setswitchinterval(10)
    try:
        thread.start()
        ticks = 0
        while not done.is_set():
            ticks += 1
            time.sleep(0.001)
    finally:
        sys.setswitchinterval(interval)
    thread.join()
    assert ticks > 20


@pytest.mark.parametrize("name", VALID)
def test_writer_reproduces_store_vectors(name: str) -> None:
    case = MANIFEST["valid"][name]
    archive, index = io.BytesIO(), io.BytesIO()
    with ga.Writer(archive, index, archive_id=UUID(case["archive_id"])) as writer:
        page = 1
        for item in case["entries"]:
            if item["page"] != page:
                assert writer.checkpoint().page_count == page
                page = item["page"]
            fields = expected(item)
            metadata = {"mode": fields["mode"], "mtime_ns": fields["mtime_ns"]}
            if item["data_hex"] is None:
                entry = writer.add_directory(fields["path"], **metadata)
            else:
                content = bytes.fromhex(item["data_hex"])
                entry = writer.add_file(fields["path"], content, codec=fields["codec"], **metadata)
            assert entry.content_digest == fields["content_digest"]
    assert archive.getvalue().endswith(index.getvalue())
    if all(item["codec"] == 0 for item in case["entries"]):
        assert archive.getvalue() == data(f"{name}.gga")
        assert index.getvalue() == data(f"{name}.ggi")
    with ga.open_archive(archive, index) as reader:
        reader.verify()
        assert reader.info == writer.info


def test_python_archive_in_rust(tmp_path: Path, interop: Interop) -> None:
    contents: dict[str, bytes | None] = {
        "empty": b"",
        "фото": None,
        "фото/large": bytes(range(256)) * 9000,
        "фото/\ufeff🪿": "гусь".encode(),
    }
    archive, index = tmp_path / "a.gga", tmp_path / "a.ggi"
    with ga.Writer(archive, index, page_size=1) as writer:
        for path, content in contents.items():
            if content is None:
                writer.add_directory(path, mode=0o750, mtime_ns=-1)
            elif "large" in path:
                writer.add_file(path, ShortReads(content), mtime_ns=2**63 - 1)
            else:
                writer.add_file(path, memoryview(content), codec="store", mode=0)
        assert not archive.exists() and not index.exists()
    for paths in ([archive], [archive, index]):
        rows = interop.check(*paths)
        assert [bytes.fromhex(row["path_hex"]).decode() for row in rows] == list(contents)
        for row, content in zip(rows, contents.values(), strict=True):
            digest = None if content is None else hashlib.sha256(content).hexdigest()
            assert row["sha256"] == digest
        assert rows[1]["mode"] == 0o750 and rows[1]["mtime_ns"] == -1
        assert rows[2]["mode"] is None and rows[2]["mtime_ns"] == 2**63 - 1
    assert sorted(p.name for p in tmp_path.iterdir()) == ["a.gga", "a.ggi"]


def test_rust_archive_in_python(tmp_path: Path, interop: Interop) -> None:
    archive, index = tmp_path / "r.gga", tmp_path / "r.ggi"
    interop.run("write", archive, index)
    with ga.open_archive(archive, index) as reader:
        reader.verify()
        for row, entry in zip(interop.check(archive), reader.entries(), strict=True):
            assert entry.path.encode().hex() == row["path_hex"]
            assert [entry.kind, entry.codec, entry.mode, entry.mtime_ns] == [
                row[key] for key in ("kind", "codec", "mode", "mtime_ns")
            ]
            if entry.is_file():
                with reader.open(entry.path) as stream:
                    assert hashlib.sha256(stream.read()).hexdigest() == row["sha256"]


def test_failed_or_abandoned_writers_never_publish(tmp_path: Path) -> None:
    path = tmp_path / "a.gga"
    with pytest.raises(RuntimeError):
        with ga.Writer(path, tmp_path / "a.ggi") as writer:
            writer.add_file("a", b"abc")
            raise RuntimeError
    assert writer.closed and writer.info is None

    # Swallowing an error inside the block cannot produce a partial archive.
    with pytest.raises(ga.UnavailableError):
        with ga.Writer(path) as writer:
            writer.add_file("b", b"abc")
            with pytest.raises(ga.MalformedError):
                writer.add_file("a", b"out of order")
    output = io.BytesIO()
    with pytest.raises(KeyError):
        with ga.Writer(output) as writer:
            writer.add_file("a", b"abc")
            raise KeyError
    assert output.getvalue() == b""
    writer = ga.Writer(path)
    writer.close()
    with pytest.raises(ValueError):
        writer.finish()
    with pytest.raises(ValueError):
        writer.__enter__()
    del writer
    assert list(tmp_path.iterdir()) == []

    path.write_bytes(b"keep")
    with pytest.raises(ga.AlreadyExistsError):
        ga.Writer(path)
    other = tmp_path / "b.gga"
    with pytest.raises(ga.AlreadyExistsError):
        with ga.Writer(other):
            other.write_bytes(b"raced")
    assert path.read_bytes() == b"keep" and other.read_bytes() == b"raced"
    assert len(list(tmp_path.iterdir())) == 2


def test_writer_argument_and_reentrancy_errors() -> None:
    with ga.Writer(io.BytesIO()) as writer:
        with pytest.raises(ValueError):
            writer.add_file("a", b"", codec="gzip")  # type: ignore[arg-type]
        with pytest.raises(TypeError):
            writer.add_file("a", "text")  # type: ignore[arg-type]
        with pytest.raises(OverflowError):
            writer.add_file("a", b"", mtime_ns=2**63)
        # Argument errors precede any output, so the writer remains usable.
        writer.add_file("a", b"abc")
        info = writer.finish()
    assert writer.info == info and info.entry_count == 1

    class Reentrant(io.BytesIO):
        def read(self, size: int | None = -1, /) -> bytes:
            writer.add_file("nested", b"")
            return b""

    writer = ga.Writer(io.BytesIO())
    with pytest.raises(RuntimeError, match="borrowed"):
        writer.add_file("a", Reentrant())
    with pytest.raises(ga.MalformedError):
        ga.check_path("../a")
    ga.check_path("a/b")


@pytest.mark.skipif(not hasattr(signal, "setitimer"), reason="needs setitimer")
def test_signals_interrupt_native_reads_and_writes() -> None:
    def interrupt(*_: object) -> None:
        raise KeyboardInterrupt

    class Endless(io.RawIOBase):
        def read(self, size: int = -1, /) -> bytes:
            return bytes(size)

    class Discard(io.RawIOBase):
        def write(self, data: Any, /) -> int:
            return len(data)

    output = io.BytesIO()
    with ga.Writer(output) as small:
        small.add_directory("many")
        for name in range(512):
            small.add_file(f"many/{name:03}", bytes(1 << 20))
        small.add_file("zeros", bytes(1 << 30))
    reader = ga.open_archive(output.getvalue())
    started = time.perf_counter()
    reader.verify()
    complete = time.perf_counter() - started
    previous = signal.signal(signal.SIGALRM, interrupt)
    try:
        for use in (
            reader.verify,
            lambda: reader.read("zeros"),
            lambda: reader.read_to("zeros", Discard()),
            lambda: ga.Writer(Discard()).add_file("a", Endless(), codec="store"),
        ):
            started = time.perf_counter()
            signal.setitimer(signal.ITIMER_REAL, 0.02)
            with pytest.raises(KeyboardInterrupt):
                use()
            # Python would also raise after a call that ignored the signal.
            assert time.perf_counter() - started < complete / 2
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)


def test_manifest_is_exercised_completely() -> None:
    assert MANIFEST["version"] == 1
    assert len(VALID) == 9 and len(MANIFEST["invalid"]) == 21
    assert INTEGRITY <= set(MANIFEST["invalid"])
    assert any("subtrees" in case for case in MANIFEST["valid"].values())
    assert any("absent" in case for case in MANIFEST["valid"].values())
