from __future__ import annotations

import json
import os
import shutil
import subprocess
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest

import gagarchive

ROOT = Path(__file__).resolve().parents[2]
VECTORS = ROOT / "tests/vectors"
MANIFEST: dict[str, Any] = json.loads((VECTORS / "manifest.json").read_text())


def pytest_configure() -> None:
    """Test the installed wheel, with no CLI and no real AWS settings."""
    source = ROOT / "python/gagarchive"
    if Path(gagarchive.__file__).resolve().parent == source:
        pytest.exit("install the wheel and run pytest, not python -m pytest", 2)
    if shutil.which("gaga"):
        pytest.exit("remove gaga from PATH to test the package on its own", 2)
    for name in list(os.environ):
        if name.startswith("AWS_"):
            del os.environ[name]
    missing = str(ROOT / "python/missing")
    os.environ["AWS_CONFIG_FILE"] = missing
    os.environ["AWS_SHARED_CREDENTIALS_FILE"] = missing
    os.environ["AWS_EC2_METADATA_DISABLED"] = "true"


class Interop:
    """The Rust helper built from python/interop."""

    def __init__(self) -> None:
        default = ROOT / "python/target/debug/gaga-python-interop"
        self.path = Path(os.environ.get("GAGA_INTEROP", default))
        if not self.path.is_file():
            pytest.exit("run cargo build -p gaga-python-interop first", 2)

    def run(self, *args: object) -> str:
        command = [str(self.path), *map(str, args)]
        result = subprocess.run(command, capture_output=True, text=True)
        assert result.returncode == 0, result.stderr
        return result.stdout

    def check(self, *paths: object) -> list[dict[str, Any]]:
        return [json.loads(line) for line in self.run("check", *paths).splitlines()]


class Server:
    """A loopback fixture controlled through the helper's standard input."""

    def __init__(self, interop: Interop, *args: object) -> None:
        self.process = subprocess.Popen(
            [str(interop.path), *map(str, args)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        )
        self.url = self.read()

    def read(self) -> str:
        assert self.process.stdout
        line = self.process.stdout.readline()
        assert line, "fixture server stopped"
        return line.rstrip("\n")

    def __call__(self, *words: object) -> str:
        assert self.process.stdin
        print(*words, file=self.process.stdin, flush=True)
        return self.read()

    def environ(self, key: str = "TEST") -> dict[str, str]:
        return {
            "AWS_ENDPOINT_URL": self.url,
            "AWS_ACCESS_KEY_ID": key,
            "AWS_SECRET_ACCESS_KEY": "fixture-only",
            "AWS_MAX_ATTEMPTS": "1",
        }

    def stop(self) -> None:
        self.process.kill()
        self.process.communicate()


@pytest.fixture(scope="session")
def interop() -> Interop:
    return Interop()


@pytest.fixture
def tree(tmp_path: Path) -> Path:
    """Match tests/support/local.rs and add compressible data."""
    root = tmp_path / "photos"
    (root / "2024/empty").mkdir(parents=True)
    (root / "2024/birthday.jpg").write_bytes(b"*" * 150_000)
    (root / "2024/[a]*").write_bytes(b"literal")
    (root / "2024-").write_bytes(b"abc")
    (root / "🐣").write_bytes(b"")
    (root / "2024-").chmod(0o640)
    os.utime(root / "2024-", ns=(0, 1_700_000_000_123_456_789))
    return root


def snapshot(root: Path) -> dict[str, tuple[bytes | None, int, int]]:
    """Contents, permission bits and exact modification times."""
    result = {}
    for path in root.rglob("*"):
        stat = path.stat()
        data = path.read_bytes() if path.is_file() else None
        name = path.relative_to(root).as_posix()
        result[name] = (data, stat.st_mode & 0o777, stat.st_mtime_ns)
    return result


@pytest.fixture
def upload_server(interop: Interop, monkeypatch: pytest.MonkeyPatch) -> Iterator[Server]:
    server = Server(interop, "serve-upload")
    for name, value in server.environ().items():
        monkeypatch.setenv(name, value)
    yield server
    server.stop()
