"""Compare release builds of the wheel and the Rust API on equal work.

Run it with the interpreter that has the release wheel installed:

    cargo build --release -p gaga-python-interop
    python tests/bench.py target/release/gaga-python-interop ~/some/empty/directory

Both sides read and write the same files and run in alternating order. Each
function matches the workload of the same name in interop/src/main.rs.
"""

from __future__ import annotations

import os
import statistics
import subprocess
import sys
import time
from collections.abc import Callable
from pathlib import Path

# Do not shadow the installed package with the source directory.
sys.path = [path for path in sys.path if Path(path or ".").resolve() != Path.cwd()]

import gagarchive as ga  # noqa: E402
from gagarchive import app  # noqa: E402

FILES = 100_000
LARGE = 1 << 30
RUNS = 7


def write_small(root: Path) -> None:
    data = bytes([42]) * 1024
    with ga.Writer(root / "python-output") as writer:
        for i in range(FILES):
            writer.add_file(f"{i:06}", data, codec="store")


def list_small(root: Path) -> None:
    with ga.open_archive(root / "small.gga") as reader:
        assert sum(entry.original_size for entry in reader.entries()) == FILES * 1024


def read_small(root: Path) -> None:
    with ga.open_archive(root / "small.gga") as reader:
        for i in range(0, FILES, 50):
            assert len(reader.read(f"{i:06}")) == 1024


def drain(reader: ga.Reader) -> None:
    size = 0
    with reader, reader.open("large") as stream:
        while block := stream.read(1 << 20):
            size += len(block)
    assert size == LARGE


def stream_large(root: Path) -> None:
    drain(ga.open_archive(root / "large.gga"))


def stream_large_file_object(root: Path) -> None:
    with open(root / "large.gga", "rb", buffering=0) as file:
        drain(ga.open_archive(file))


def verify_large(root: Path) -> None:
    with ga.open_archive(root / "large.gga") as reader:
        reader.verify()


def pack(root: Path) -> None:
    app.pack(root / "tree", root / "python-output")


WORKLOADS: dict[str, Callable[[Path], None]] = {
    "write_small": write_small,
    "list": list_small,
    "read_small": read_small,
    "stream_large": stream_large,
    "stream_large_file_object": stream_large_file_object,
    "verify_large": verify_large,
    "pack": pack,
}


def prepare(root: Path) -> None:
    root.mkdir(parents=True, exist_ok=True)
    write_small(root)
    (root / "python-output").rename(root / "small.gga")
    block = os.urandom(1 << 20)
    with ga.Writer(root / "large.gga") as writer:
        with open(root / "large", "wb") as file:
            for _ in range(LARGE >> 20):
                file.write(block)
        with open(root / "large", "rb") as source:
            writer.add_file("large", source, codec="store")
    (root / "large").unlink()
    for i in range(10_000):
        path = root / "tree" / f"{i // 100:03}" / f"{i:06}"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(block[i : i + (16 << 10)])


def main() -> None:
    helper, root = sys.argv[1], Path(sys.argv[2])
    if not (root / "small.gga").exists():
        prepare(root)
    for name, workload in WORKLOADS.items():
        times: dict[str, list[float]] = {"rust": [], "python": []}
        # The first pair only warms the file cache.
        for run in range(RUNS + 1):
            command = [helper, "bench", name, str(root)]
            rust = float(subprocess.run(command, check=True, capture_output=True).stdout)
            start = time.perf_counter()
            workload(root)
            python = time.perf_counter() - start
            (root / "python-output").unlink(missing_ok=True)
            if run:
                times["rust"].append(rust)
                times["python"].append(python)
        rust, python = (statistics.median(times[key]) * 1000 for key in ("rust", "python"))
        print(f"{name:26}{rust:10.1f} ms{python:10.1f} ms{python / rust:8.2f}x", flush=True)


if __name__ == "__main__":
    main()
