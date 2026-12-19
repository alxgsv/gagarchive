"""Run the documented examples as written."""

from __future__ import annotations

import re
import runpy
from pathlib import Path

import pytest
from conftest import ROOT, Server, snapshot

from gagarchive import _native

BLOCKS = re.findall(r"^```python\n(.*?)^```$", (ROOT / "python/README.md").read_text(), re.M | re.S)
CLOUD = next(i for i, block in enumerate(BLOCKS) if "S3Client" in block)


def photos(root: Path) -> None:
    (root / "photos/2024/summer").mkdir(parents=True)
    (root / "photos/2024/summer/sea.jpg").write_bytes(b"sea")
    (root / "photos/cover.jpg").write_bytes(b"cover")
    (root / "photos/notes.txt").write_bytes(b"skip me")


def run(blocks: list[str], names: dict[str, object]) -> None:
    for block in blocks:
        exec(compile(block, "README.md", "exec"), names)


def test_example(capsys: pytest.CaptureFixture[str]) -> None:
    runpy.run_path(str(ROOT / "python/examples/write.py"))
    assert "data/hello file 12" in capsys.readouterr().out


def test_local_readme(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    photos(tmp_path)
    monkeypatch.chdir(tmp_path)
    names: dict[str, object] = {}
    run(BLOCKS[:CLOUD], names)
    assert names["data"] == b"abc" and names["first"] == b"from"
    assert set(snapshot(tmp_path / "restored")) == {
        "2024",
        "2024/summer",
        "2024/summer/sea.jpg",
        "cover.jpg",
    }
    assert "5 entries" in capsys.readouterr().out
    assert (tmp_path / "large.gga").exists()


@pytest.mark.skipif(not _native.S3, reason="gagarchive-s3 is not installed")
def test_cloud_readme(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    upload_server: Server,
    capsys: pytest.CaptureFixture[str],
) -> None:
    photos(tmp_path)
    monkeypatch.chdir(tmp_path)
    config = tmp_path / "config"
    config.write_text(
        "[profile backup]\naws_access_key_id = BACKUP\naws_secret_access_key = fixture-only\n"
    )
    monkeypatch.setenv("AWS_CONFIG_FILE", str(config))
    from gagarchive import app

    names: dict[str, object] = {"app": app, "selection": app.Selection(["2024", "cover.jpg"])}
    run([block.replace("s3://my-archive/", "s3://photos/") for block in BLOCKS[CLOUD:]], names)
    restored = snapshot(tmp_path / "restored-from-s3")
    original = snapshot(tmp_path / "photos")
    del original["notes.txt"]
    assert restored == original
    assert "would_request" in capsys.readouterr().out
    assert '"BACKUP"' in upload_server("state")
