"""Ctrl+C and cancellation while a server does not answer."""

from __future__ import annotations

import re
import signal
import socket
import subprocess
import sys
import threading
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from datetime import timedelta
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

import gagarchive as ga
from gagarchive import _native, app

pytestmark = [
    pytest.mark.skipif(not _native.HTTP, reason="built without HTTP support"),
    pytest.mark.skipif(not hasattr(signal, "setitimer"), reason="needs interval timers"),
]

#: Far longer than any test may take.
TIMEOUT = timedelta(seconds=30)


class Origin(ThreadingHTTPServer):
    """Serve one file by range until told to stop answering."""

    daemon_threads = True

    def __init__(self, path: Path) -> None:
        super().__init__(("127.0.0.1", 0), Ranges)
        self.data = path.read_bytes()
        self.silent = threading.Event()
        self.answers = sys.maxsize
        self.waiting = threading.Event()
        self.closing = threading.Event()
        self.url = f"http://127.0.0.1:{self.server_port}/a.gga"


class Ranges(BaseHTTPRequestHandler):
    def do_GET(self) -> None:
        origin = self.server
        assert isinstance(origin, Origin)
        origin.answers -= 1
        if origin.silent.is_set() or origin.answers < 0:
            origin.waiting.set()
            origin.closing.wait()
            return
        match = re.fullmatch(r"bytes=(\d*)-(\d+)", self.headers["Range"])
        assert match
        size = len(origin.data)
        if match[1]:
            start, end = int(match[1]), int(match[2]) + 1
        else:
            start, end = max(0, size - int(match[2])), size
        self.send_response(206)
        self.send_header("ETag", '"v1"')
        self.send_header("Content-Range", f"bytes {start}-{end - 1}/{size}")
        self.send_header("Content-Length", str(end - start))
        self.end_headers()
        self.wfile.write(origin.data[start:end])

    def log_message(self, *_: object) -> None:
        pass


@pytest.fixture
def origin(tmp_path: Path) -> Iterator[Origin]:
    source = tmp_path / "source"
    source.mkdir()
    for name in range(3):
        (source / str(name)).write_bytes(bytes([name]) * 1000)
    app.pack(source, tmp_path / "a.gga")
    with Origin(tmp_path / "a.gga") as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        yield server
        server.closing.set()
        server.shutdown()


def opened(origin: Origin, timeout: timedelta = TIMEOUT) -> app.Source:
    """Pin the archive, then make every other read of it hang."""
    source = app.Source.http(origin.url, suffix_bytes=64, timeout=timeout, retries=0)
    origin.silent.set()
    return source


@contextmanager
def alarm() -> Iterator[None]:
    """Raise KeyboardInterrupt from a signal handler, as Ctrl+C does."""

    def interrupt(*_: object) -> None:
        raise KeyboardInterrupt

    previous = signal.signal(signal.SIGALRM, interrupt)
    try:
        signal.setitimer(signal.ITIMER_REAL, 0.3)
        yield
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)


def stops(call: Callable[[], object]) -> None:
    start = time.monotonic()
    with alarm(), pytest.raises(KeyboardInterrupt):
        call()
    assert time.monotonic() - start < 5


def cancels(call: Callable[[app.CancellationToken], object]) -> None:
    token = app.CancellationToken()
    timer = threading.Timer(0.3, token.cancel)
    timer.start()
    start = time.monotonic()
    with pytest.raises(ga.CancelledError):
        call(token)
    assert time.monotonic() - start < 5
    timer.join()


def test_connecting(origin: Origin) -> None:
    origin.silent.set()
    stops(lambda: app.Source.http(origin.url, timeout=TIMEOUT))


def test_verification(origin: Origin) -> None:
    source = opened(origin)
    stops(lambda: app.verify(source))
    cancels(lambda token: app.verify(source, cancel=token))


def test_a_failing_callback_does_not_wait_for_the_server(origin: Origin) -> None:
    source = app.Source.http(origin.url, suffix_bytes=64, timeout=TIMEOUT, retries=0)
    # Stop in the middle of the files, after the first progress.
    origin.answers = 4

    def progress(value: app.Progress) -> None:
        assert value.completed_entries < 3
        raise LookupError("stop here")

    start = time.monotonic()
    with pytest.raises(LookupError, match="stop here"):
        app.verify(source, progress=progress)
    assert origin.waiting.is_set() and time.monotonic() - start < 5


def test_listing(origin: Origin) -> None:
    source = opened(origin)

    def listing(token: app.CancellationToken | None = None) -> None:
        # Leaving the block closes the iterator.
        with app.list_entries(source, cancel=token) as entries:
            list(entries)

    stops(listing)
    cancels(listing)
    entries = app.list_entries(source)
    start = time.monotonic()
    entries.close()
    assert time.monotonic() - start < 5
    assert list(entries) == []


def test_extraction_cleans_up_first(origin: Origin, tmp_path: Path) -> None:
    """An operation that writes returns only after it has stopped."""
    source = opened(origin, timedelta(seconds=2))
    output = tmp_path / "out"
    start = time.monotonic()
    with alarm(), pytest.raises(KeyboardInterrupt):
        app.extract(source, output)
    assert time.monotonic() - start > 1.5
    assert not output.exists() or not any(output.iterdir())


def test_process_exits_after_ctrl_c(origin: Origin) -> None:
    code = """
import sys
from datetime import timedelta
from gagarchive import app
source = app.Source.http(sys.argv[1], suffix_bytes=64, timeout=timedelta(seconds=30), retries=0)
print("ready", flush=True)
sys.stdin.readline()
app.verify(source)
"""
    process = subprocess.Popen(
        [sys.executable, "-I", "-c", code, origin.url],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    assert process.stdin and process.stdout
    assert process.stdout.readline() == "ready\n"
    origin.silent.set()
    process.stdin.write("\n")
    process.stdin.flush()
    assert origin.waiting.wait(10)
    process.send_signal(signal.SIGINT)
    _, stderr = process.communicate(timeout=5)
    assert process.returncode == -signal.SIGINT
    assert stderr.rstrip().endswith("KeyboardInterrupt")


@pytest.mark.skipif(not _native.S3, reason="gagarchive-s3 is not installed")
def test_s3_reads(monkeypatch: pytest.MonkeyPatch) -> None:
    from gagarchive import s3

    # The system accepts connections that nobody ever answers.
    with socket.create_server(("127.0.0.1", 0)) as server:
        monkeypatch.setenv("AWS_ENDPOINT_URL", f"http://127.0.0.1:{server.getsockname()[1]}")
        monkeypatch.setenv("AWS_ACCESS_KEY_ID", "TEST")
        monkeypatch.setenv("AWS_SECRET_ACCESS_KEY", "fixture-only")
        client = s3.S3Client(region="eu-west-1")
        uri = "s3://photos/a.gga"
        stops(client.identity)
        stops(lambda: client.head(uri))
        stops(lambda: client.open(uri))
        stops(lambda: client.restore_status(uri))
        stops(lambda: client.plan_restore(uri))
        cancels(lambda token: client.open(uri, cancel=token))

        def listing(token: app.CancellationToken | None = None) -> None:
            with client.list_objects("s3://photos/", cancel=token) as objects:
                list(objects)

        stops(listing)
        cancels(listing)
