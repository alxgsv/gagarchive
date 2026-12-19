"""Application API on local archives, without the gaga executable or AWS."""

from __future__ import annotations

import os
import shutil
import signal
import subprocess
import sys
import threading
import time
from datetime import timedelta
from pathlib import Path
from typing import Any

import pytest
from conftest import Interop, Server, snapshot

import gagarchive as ga
from gagarchive import _native, app

#: Number of 1 MiB files in the big fixture.
BIG = 200
PATHS = ["2024", "2024-", "2024/[a]*", "2024/birthday.jpg", "2024/empty", "🐣"]


@pytest.fixture
def archive(tree: Path, tmp_path: Path) -> Path:
    path = tmp_path / "photos.gga"
    app.pack(tree, path, index=True)
    return path


@pytest.fixture
def big(tmp_path: Path) -> Path:
    """Enough incompressible input to interrupt."""
    root = tmp_path / "big"
    root.mkdir()
    block = os.urandom(1 << 20)
    for name in range(BIG):
        (root / f"{name:03}").write_bytes(block)
    return root


def listed(archive: Path, selection: app.Selection | None = None) -> list[str]:
    return [entry.path for entry in app.list_entries(archive, selection)]


def python(code: str, *args: object) -> subprocess.Popen[str]:
    """Start a separate interpreter that uses the same installed wheel."""
    return subprocess.Popen(
        [sys.executable, "-I", "-c", code, *map(str, args)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )


def test_round_trip(tree: Path, tmp_path: Path, interop: Interop) -> None:
    archive = tmp_path / "photos.gga"
    report = app.pack(tree, archive, index=True)
    assert report.entries == 6
    assert report.archive_size == archive.stat().st_size
    assert report.index_size == (tmp_path / "photos.ggi").stat().st_size
    assert listed(archive) == PATHS
    assert [e.path for e in app.list_entries(archive, batch_size=1)] == PATHS
    result = app.verify(archive)
    assert result.info.archive_id == report.archive_id
    assert result.progress.completed_entries == 6

    app.extract(archive, tmp_path / "out")
    assert snapshot(tmp_path / "out") == snapshot(tree)

    # The Format API and the Rust library read the same archive.
    with ga.open_archive(archive, tmp_path / "photos.ggi") as reader:
        assert [entry.path for entry in reader.entries()] == PATHS
        assert reader.read("2024/birthday.jpg") == b"*" * 150_000
    rows = interop.check(archive, tmp_path / "photos.ggi")
    assert [bytes.fromhex(row["path_hex"]).decode() for row in rows] == PATHS


def test_compression(tree: Path, tmp_path: Path) -> None:
    sizes = {}
    for name in ("auto", "store", "zstd"):
        path = tmp_path / f"{name}.gga"
        app.pack(tree, path, compression=name)
        sizes[name] = path.stat().st_size
        assert not path.with_suffix(".ggi").exists()
    assert sizes["zstd"] < sizes["store"]
    with pytest.raises(ValueError):
        app.pack(tree, tmp_path / "x.gga", compression="gzip")  # type: ignore[arg-type]


def test_build_index(archive: Path, tmp_path: Path) -> None:
    original = archive.with_suffix(".ggi")
    with pytest.raises(ga.AlreadyExistsError):
        app.build_index(archive)
    report = app.build_index(archive, tmp_path / "copy.ggi")
    assert report.destination == tmp_path / "copy.ggi"
    assert report.destination.read_bytes() == original.read_bytes()
    original.unlink()
    assert app.build_index(archive).destination == original


@pytest.mark.parametrize(
    ("selection", "expected"),
    [
        (app.Selection(["2024"]), ["2024", *PATHS[2:5]]),
        (app.Selection(["2024/[[]a]*"]), ["2024/[a]*"]),
        (app.Selection(["2024/*.jpg", "🐣"]), ["2024/birthday.jpg", "🐣"]),
        (app.Selection.literal(["2024/[a]*"]), ["2024/[a]*"]),
        (app.Selection.literal(iter(["2024-"])), ["2024-"]),
    ],
)
def test_listing_and_extraction_share_selections(
    selection: app.Selection, expected: list[str], archive: Path, tree: Path, tmp_path: Path
) -> None:
    assert listed(archive, selection) == expected
    app.extract(archive, tmp_path / "out", selection)
    extracted, original = snapshot(tmp_path / "out"), snapshot(tree)
    parents = {"2024"} if any(path.startswith("2024/") for path in expected) else set()
    assert set(extracted) == set(expected) | parents
    for path in expected:
        assert extracted[path] == original[path]


def test_selection_errors(archive: Path, tmp_path: Path) -> None:
    for make in (app.Selection, app.Selection.literal):
        with pytest.raises(TypeError):
            make("2024")
        with pytest.raises(TypeError):
            make([b"2024"])  # type: ignore[list-item]
        with pytest.raises(ga.GagaError):
            make(["../escape"])
    for selection in (app.Selection(["*.png"]), app.Selection.literal(["missing"])):
        with pytest.raises(ga.NotFoundError):
            listed(archive, selection)
        with pytest.raises(ga.NotFoundError):
            app.extract(archive, tmp_path / "out", selection)
    assert not (tmp_path / "out").exists()


def test_existing_files_and_damage(archive: Path, tree: Path, tmp_path: Path) -> None:
    before = archive.read_bytes()
    with pytest.raises(ga.AlreadyExistsError):
        app.pack(tree, archive)
    assert archive.read_bytes() == before
    (tmp_path / "out").mkdir()
    (tmp_path / "out/2024-").write_bytes(b"keep")
    with pytest.raises(ga.AlreadyExistsError):
        app.extract(archive, tmp_path / "out")
    assert (tmp_path / "out/2024-").read_bytes() == b"keep"

    with ga.open_archive(archive) as reader:
        offset = reader.lookup("2024/[a]*").data_offset
    damaged = bytearray(before)
    damaged[offset] ^= 1
    archive.write_bytes(damaged)
    with pytest.raises(ga.IntegrityError) as caught:
        app.verify(archive)
    assert caught.value.kind == "integrity"
    with pytest.raises(ga.IntegrityError):
        app.extract(archive, tmp_path / "damaged")
    with pytest.raises(ga.UnavailableError) as missing:
        app.verify(tmp_path / "missing.gga")
    assert missing.value.errno == 2


def test_limits(archive: Path, tmp_path: Path) -> None:
    with pytest.raises(ga.ResourceLimitError):
        app.extract(archive, tmp_path / "out", limits=app.Limits(max_output_bytes=100))
    with pytest.raises(ga.ResourceLimitError):
        app.verify(archive, limits=app.Limits(max_entries=2))


def test_embedded_only(archive: Path) -> None:
    archive.with_suffix(".ggi").write_bytes(b"damaged")
    with pytest.raises(ga.GagaError):
        app.verify(archive)
    app.verify(app.Source.local(archive, embedded_only=True))


def test_progress_is_batched(big: Path, tmp_path: Path) -> None:
    seen: list[app.Progress] = []
    caller = threading.get_ident()

    def progress(value: app.Progress) -> None:
        assert threading.get_ident() == caller
        seen.append(value)

    started = time.monotonic()
    app.pack(big, tmp_path / "big.gga", progress=progress)
    elapsed = time.monotonic() - started
    assert seen[-1].completed_entries == BIG
    assert seen[-1].input_bytes >= BIG << 20
    assert [p.input_bytes for p in seen] == sorted(p.input_bytes for p in seen)
    # At most one call per 50 ms tick and a last one, however many files.
    assert len(seen) <= elapsed / 0.05 + 1


def test_cancellation(big: Path, tmp_path: Path) -> None:
    destination = tmp_path / "big.gga"
    token = app.CancellationToken()
    with pytest.raises(ga.CancelledError) as caught:
        app.pack(big, destination, cancel=token, progress=lambda _: token.cancel())
    assert caught.value.kind == "cancelled" and token.cancelled

    token = app.CancellationToken()
    timer = threading.Timer(0.02, token.cancel)
    timer.start()
    with pytest.raises(ga.CancelledError):
        app.pack(big, destination, cancel=token)
    timer.join()
    with pytest.raises(ga.CancelledError):
        app.pack(big, destination, cancel=token)
    assert sorted(path.name for path in tmp_path.iterdir()) == ["big"]


def test_callback_exceptions_and_interrupts(big: Path, tmp_path: Path) -> None:
    failure = LookupError("stop here")

    def progress(_: app.Progress) -> None:
        raise failure

    with pytest.raises(LookupError) as caught:
        app.pack(big, tmp_path / "big.gga", progress=progress)
    assert caught.value is failure

    def interrupt(*_: object) -> None:
        raise KeyboardInterrupt

    previous = signal.signal(signal.SIGALRM, interrupt)
    try:
        signal.setitimer(signal.ITIMER_REAL, 0.02)
        with pytest.raises(KeyboardInterrupt):
            app.pack(big, tmp_path / "big.gga")
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)
    # Both operations had stopped and cleaned up before raising.
    assert sorted(path.name for path in tmp_path.iterdir()) == ["big"]


def test_listing_can_be_abandoned_or_cancelled(archive: Path) -> None:
    with app.list_entries(archive, batch_size=1) as entries:
        assert next(entries).path == PATHS[0]
    assert list(entries) == []
    token = app.CancellationToken()
    token.cancel()
    with pytest.raises(ga.CancelledError):
        list(app.list_entries(archive, cancel=token))
    with pytest.raises(ValueError):
        app.list_entries(archive, batch_size=0)


def test_listings_leave_a_shared_token_alone(archive: Path, tmp_path: Path) -> None:
    token = app.CancellationToken()
    with app.list_entries(archive, batch_size=1, cancel=token) as entries:
        next(entries)
    entries = app.list_entries(archive, cancel=token)
    assert len(list(entries)) == len(PATHS)
    entries.close()
    entries = app.list_entries(archive, batch_size=1, cancel=token)
    next(entries)
    del entries
    assert not token.cancelled

    many = tmp_path / "many.gga"
    with ga.Writer(many) as writer:
        for name in range(100):
            writer.add_file(f"{name:02}", b"")
    entries = app.list_entries(many, batch_size=1, cancel=token)
    next(entries)
    token.cancel()
    with pytest.raises(ga.CancelledError):
        list(entries)


def test_progress_must_be_callable(archive: Path, tree: Path, tmp_path: Path) -> None:
    wrong: Any = 42
    for use in (
        lambda: app.pack(tree, tmp_path / "new.gga", progress=wrong),
        lambda: app.extract(archive, tmp_path / "new", progress=wrong),
        lambda: app.verify(archive, progress=wrong),
    ):
        with pytest.raises(TypeError, match="progress"):
            use()
    # Nothing ran before the error.
    assert not (tmp_path / "new.gga").exists() and not (tmp_path / "new").exists()


def test_job_pauses_and_resumes(big: Path, tmp_path: Path) -> None:
    jobs = app.PackJobs(tmp_path / "jobs")
    job = jobs.create(big, tmp_path / "big.gga", index=True)
    other = app.PackJobs(tmp_path / "jobs").open(job.id)
    assert other.status().total_entries == BIG

    with pytest.raises(ga.CancelledError):
        job.resume(progress=lambda _: other.pause())
    status = other.status()
    assert not status.running
    assert 0 < status.completed_entries < BIG and status.durable_bytes > 0
    assert status.destination == tmp_path / "big.gga"
    assert not status.destination.exists()
    assert [item.id for item in jobs.list()] == [job.id]

    report = other.resume()
    assert report.entries == BIG
    app.extract(status.destination, tmp_path / "out")
    assert snapshot(tmp_path / "out") == snapshot(big)
    app.pack(big, tmp_path / "direct.gga")
    assert (tmp_path / "direct.gga").stat().st_size == report.archive_size


def test_job_cancellation(tree: Path, tmp_path: Path) -> None:
    jobs = app.PackJobs(tmp_path / "jobs")
    job = jobs.create(tree, tmp_path / "a.gga")
    job.cancel()
    [status] = jobs.list()
    assert (status.id, status.phase) == (job.id, "cancelled")
    with pytest.raises(ga.GagaError) as caught:
        job.resume()
    assert caught.value.reason == "cancelled"
    assert not (tmp_path / "a.gga").exists()
    with pytest.raises(ga.GagaError):
        jobs.open("missing")


RESUME = """
import sys
from gagarchive import app
root, id = sys.argv[1:]
job = app.PackJobs(root).open(id)
print(job.status().completed_entries, job.resume().entries)
"""


def test_job_resumes_in_a_new_process_after_a_kill(big: Path, tmp_path: Path) -> None:
    create = """
import sys
from gagarchive import app
source, destination, root = sys.argv[1:]
job = app.PackJobs(root).create(source, destination)
print(job.id, flush=True)
job.resume(progress=lambda p: print(p.completed_entries, flush=True))
"""
    destination, root = tmp_path / "big.gga", tmp_path / "jobs"
    first = python(create, big, destination, root)
    assert first.stdout
    id = first.stdout.readline().strip()
    while int(first.stdout.readline()) == 0:
        pass
    first.kill()
    first.communicate()
    assert not destination.exists()
    [status] = app.PackJobs(root).list()
    assert status.id == id and not status.running

    second = python(RESUME, root, id)
    output, errors = second.communicate()
    assert second.returncode == 0, errors
    reused, entries = map(int, output.split())
    assert 0 < reused < entries == BIG
    app.extract(destination, tmp_path / "out")
    assert snapshot(tmp_path / "out") == snapshot(big)


def test_busy_job_has_a_reason(big: Path, tmp_path: Path) -> None:
    job = app.PackJobs(tmp_path / "jobs").create(big, tmp_path / "big.gga")
    reasons: list[str | None] = []

    def progress(_: app.Progress) -> None:
        if not reasons:
            with pytest.raises(ga.GagaError) as caught:
                job.resume()
            reasons.append(caught.value.reason)

    job.resume(progress=progress)
    assert reasons == ["busy"]


def test_changed_source_is_reported(tree: Path, tmp_path: Path) -> None:
    job = app.PackJobs(tmp_path / "jobs").create(tree, tmp_path / "a.gga")
    (tree / "2024-").write_bytes(b"changed")
    with pytest.raises(ga.SourceChangedError):
        job.resume()
    assert not (tmp_path / "a.gga").exists()


@pytest.mark.skipif(not _native.HTTP, reason="built without HTTP support")
def test_http_source(archive: Path, tree: Path, tmp_path: Path, interop: Interop) -> None:
    server = Server(interop, "serve-http", archive)
    try:
        source = app.Source.http(server.url, retries=0, timeout=timedelta(seconds=5))
        assert [entry.path for entry in app.list_entries(source)] == PATHS
        app.extract(source, tmp_path / "out")
        assert snapshot(tmp_path / "out") == snapshot(tree)
    finally:
        server.stop()
    with pytest.raises(ga.UnavailableError) as caught:
        app.verify(source)
    shown = f"{caught.value!r} {caught.value.__cause__!r} {caught.value.__context__!r}"
    assert "private123" not in shown and "127.0.0.1" not in shown


def test_local_use_needs_no_configuration(archive: Path, tmp_path: Path) -> None:
    """No CLI, home directory or AWS variables, in a bare environment."""
    assert shutil.which("gaga") is None
    code = "import sys; from gagarchive import app; print(app.verify(sys.argv[1]).info.entry_count)"
    result = subprocess.run(
        [sys.executable, "-I", "-c", code, str(archive)],
        env={"PATH": "/nonexistent", "HOME": str(tmp_path / "nowhere")},
        capture_output=True,
        text=True,
    )
    assert (result.stdout, result.stderr) == ("6\n", "")
