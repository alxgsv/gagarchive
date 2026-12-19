"""Use the library on both sides of fork(), as preforking servers do."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

from gagarchive import app

pytestmark = pytest.mark.skipif(not hasattr(os, "fork"), reason="needs fork")

#: Run by a fresh interpreter, because pytest has threads and state of its own.
#: Every call below waits for a native thread on the thread that forks.
SCRIPT = """
import os, sys
import gagarchive as ga
from gagarchive import app

archive, work = sys.argv[1:]

def use(name):
    app.verify(archive)
    assert [entry.path for entry in app.list_entries(archive, batch_size=1)] == ["a", "b", "large"]
    with ga.open_archive(archive) as reader, reader.open("large") as stream:
        assert len(stream.read()) == 8 << 20
    app.extract(archive, os.path.join(work, name))
    app.PackJobs(os.path.join(work, "jobs")).create(os.path.join(work, name), name + ".gga")

def refused(call):
    try:
        call()
    except RuntimeError as error:
        assert "before fork" in str(error), error
    else:
        raise AssertionError("used a thread of the parent")

def inherited():
    refused(lambda: next(entries))
    refused(lambda: stream.read())
    entries.close()
    stream.close()

def child(*calls):
    pid = os.fork()
    if pid == 0:
        status = 1
        try:
            for call in calls:
                call()
            status = 0
        except BaseException:
            sys.excepthook(*sys.exc_info())
        finally:
            sys.stderr.flush()
            os._exit(status)
    return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])

use("parent")
print(child(lambda: use("child")))
# Iterators and streams have a thread that exists only in the parent.
entries = app.list_entries(archive, batch_size=1)
reader = ga.open_archive(archive)
stream = reader.open("large")
assert next(entries).path == "a" and len(stream.read(1)) == 1
print(child(inherited, lambda: use("second")))
assert next(entries).path == "b" and len(stream.read()) == (8 << 20) - 1
"""


def test_operations_after_fork(tmp_path: Path) -> None:
    source = tmp_path / "source"
    source.mkdir()
    (source / "a").write_bytes(b"a")
    (source / "b").write_bytes(b"b")
    (source / "large").write_bytes(os.urandom(8 << 20))
    app.pack(source, tmp_path / "a.gga")
    work = tmp_path / "work"
    work.mkdir()
    result = subprocess.run(
        [sys.executable, "-I", "-W", "ignore", "-c", SCRIPT, str(tmp_path / "a.gga"), str(work)],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert (result.returncode, result.stdout, result.stderr) == (0, "0\n0\n", "")
