"""Cloud operations against loopback fixtures. Nothing here contacts AWS."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import threading
from collections.abc import Iterator
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, HTTPServer, ThreadingHTTPServer
from pathlib import Path

import pytest
from conftest import VECTORS, Interop, Server, snapshot

import gagarchive as ga
from gagarchive import _native, app

if not _native.S3:
    pytest.skip("gagarchive-s3 is not installed", allow_module_level=True)

from gagarchive import s3  # noqa: E402

PART = 5 << 20
TARGET = "s3://photos/archives/photos.gga"


@pytest.fixture
def big(tree: Path) -> Path:
    """Three parts of incompressible data next to the usual small files."""
    (tree / "2025").mkdir()
    for name in range(3):
        (tree / f"2025/{name}.raw").write_bytes(os.urandom(4 << 20))
    return tree


@pytest.fixture
def restore_server(interop: Interop, monkeypatch: pytest.MonkeyPatch) -> Iterator[Server]:
    server = Server(interop, "serve-restore")
    for name, value in server.environ().items():
        monkeypatch.setenv(name, value)
    yield server
    server.stop()


def client() -> s3.S3Client:
    return s3.S3Client(region="eu-west-1")


def check_upload(server: Server, tree: Path, work: Path) -> None:
    """Both published objects must restore exactly the original tree."""
    server("save", "archives/photos.gga", work / "saved.gga")
    server("save", "archives/photos.ggi", work / "saved.ggi")
    with ga.open_archive(work / "saved.gga", work / "saved.ggi") as reader:
        reader.verify()
    app.extract(work / "saved.gga", work / "restored")
    assert snapshot(work / "restored") == snapshot(tree)


def test_pack_upload_and_remote_extraction(
    big: Path, tmp_path: Path, upload_server: Server
) -> None:
    seen: list[app.Progress] = []
    with client().pack(big, TARGET, part_bytes=PART, work_dir=tmp_path) as transfer:
        plan = transfer.plan
        assert json.loads(upload_server("state"))["requests"] == 0
        report = transfer.execute(progress=seen.append)
    assert (plan.archive, plan.index) == (TARGET, TARGET[:-1] + "i")
    assert plan.archive_id == report.archive.archive_id
    assert plan.storage_class == "DEEP_ARCHIVE" and plan.part_bytes == PART
    assert report.parts == 3 and report.peak_part_bytes <= PART
    assert seen[-1].completed_entries == report.archive.entries
    assert not plan.job_dir.exists()
    for use in (transfer.execute, lambda: transfer.plan):
        with pytest.raises(ValueError):
            use()

    head = client().head(TARGET)
    assert head.size == report.archive.archive_size
    assert head.archive_id == str(plan.archive_id)
    assert client().head(plan.index).index_sha256 == report.index_sha256
    objects = list(client().list_objects("s3://photos/archives/"))
    assert sorted(item.uri for item in objects) == [plan.archive, plan.index]

    check_upload(upload_server, big, tmp_path)
    source = client().open(TARGET)
    selection = app.Selection(["2024"])
    assert "2024/empty" in [entry.path for entry in app.list_entries(source, selection)]
    app.extract(source, tmp_path / "remote")
    assert snapshot(tmp_path / "remote") == snapshot(big)

    # Publication never replaces an object.
    with pytest.raises(ga.AlreadyExistsError):
        with client().pack(big, TARGET, part_bytes=PART, work_dir=tmp_path) as transfer:
            transfer.execute()
    with pytest.raises(ValueError):
        transfer.__enter__()


def test_closing_an_unused_transfer_removes_scratch(
    tree: Path, tmp_path: Path, upload_server: Server
) -> None:
    transfer = client().pack(tree, TARGET, work_dir=tmp_path)
    job_dir = transfer.plan.job_dir
    assert job_dir.is_dir()
    transfer.close()
    assert not job_dir.exists()
    archive = tmp_path / "local.gga"
    app.pack(tree, archive)
    with client().upload(archive, "s3://photos/archives/", work_dir=tmp_path) as upload:
        assert upload.plan.archive == "s3://photos/archives/local.gga"
        upload.execute()
    upload_server("save", "archives/local.gga", tmp_path / "saved.gga")
    assert (tmp_path / "saved.gga").read_bytes() == archive.read_bytes()


CREATE = """
import sys
from gagarchive.s3 import ExpiredSessionError, S3Client, UploadJobs
root, source, target, part = sys.argv[1:]
client = S3Client(region="eu-west-1")
job = UploadJobs(root).create_pack(client, source, target, part_bytes=int(part))
try:
    job.resume(client)
except ExpiredSessionError:
    print(job.id, flush=True)
sys.stdin.readline()
job.resume(S3Client(region="eu-west-1"))
"""
RESUME = """
import json, sys
from gagarchive.s3 import S3Client, UploadJobs
root, id = sys.argv[1:]
job = UploadJobs(root).open(id)
status = job.status()
report = job.resume(S3Client(region=status.region))
print(json.dumps([report.sent_bytes, report.reused_bytes, job.status().phase]))
"""


def spawn(code: str, *args: object, env: dict[str, str]) -> subprocess.Popen[str]:
    return subprocess.Popen(
        [sys.executable, "-I", "-c", code, *map(str, args)],
        env=os.environ | env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )


def test_killed_upload_resumes_in_a_new_process(
    big: Path, tmp_path: Path, upload_server: Server
) -> None:
    root = tmp_path / "jobs"
    upload_server("expire", 2)
    first = spawn(CREATE, root, big, TARGET, PART, env={})
    assert first.stdin and first.stdout
    id = first.stdout.readline().strip()
    # S3 stores part 2, but the process dies before it learns that.
    upload_server("block")
    print(file=first.stdin, flush=True)
    upload_server("wait")
    first.kill()
    first.communicate()
    upload_server("release")

    [status] = s3.UploadJobs(root).list()
    assert status.id == id and not status.running and status.direct_pack
    assert status.region == "eu-west-1"
    assert status.confirmed_bytes == PART
    state = json.loads(upload_server("state"))
    accepted = [["archives/photos.gga", 1], ["archives/photos.gga", 2]]
    assert state["accepted"] == accepted and state["objects"] == []

    rotated = upload_server.environ("ROTATED")
    second = spawn(RESUME, root, id, env=rotated)
    output, errors = second.communicate()
    assert second.returncode == 0, errors
    sent, reused, phase = json.loads(output)
    assert reused == PART and sent > 0 and phase == "completed"
    state = json.loads(upload_server("state"))
    # Only the part without a recorded confirmation was sent again.
    assert [state["accepted"].count(["archives/photos.gga", n]) for n in (1, 2)] == [1, 2]
    assert state["signers"][0] == "TEST" and state["signers"][-1] == "ROTATED"
    check_upload(upload_server, big, tmp_path)


def test_interrupted_upload_resumes_by_id(big: Path, tmp_path: Path, upload_server: Server) -> None:
    root = tmp_path / "jobs"
    job = s3.UploadJobs(root).create_pack(client(), big, TARGET, part_bytes=PART)
    token = app.CancellationToken()

    def progress(value: app.Progress) -> None:
        if job.status().confirmed_bytes and not token.cancelled:
            upload_server("wait")
            token.cancel()

    # Interrupt it while S3 holds part 2, not at a moment that depends on speed.
    upload_server("hold", 2)
    with pytest.raises(ga.CancelledError):
        job.resume(client(), progress=progress, cancel=token)
    upload_server("release")
    confirmed = job.status().confirmed_bytes
    assert confirmed and not job.status().running
    second = spawn(RESUME, root, job.id, env={})
    output, errors = second.communicate()
    assert second.returncode == 0, errors
    _, reused, phase = json.loads(output)
    assert reused >= confirmed and phase == "completed"
    check_upload(upload_server, big, tmp_path)


def test_paused_upload(big: Path, tmp_path: Path, upload_server: Server) -> None:
    jobs = s3.UploadJobs(tmp_path / "jobs")
    archive = tmp_path / "photos.gga"
    app.pack(big, archive)
    job = jobs.create_upload(client(), archive, TARGET, part_bytes=PART)

    def progress(value: app.Progress) -> None:
        if not job.status().pause_requested:
            job.pause()
            upload_server("release")

    # A pause takes effect after the part in flight.
    upload_server("hold", 2)
    with pytest.raises(ga.CancelledError):
        job.resume(client(), progress=progress)
    assert not job.status().running and job.status().phase != "completed"
    assert json.loads(upload_server("state"))["objects"] == []
    job.resume(client())
    assert job.status().phase == "completed"
    check_upload(upload_server, big, tmp_path)


def test_cancelling_a_job_aborts_its_upload(
    big: Path, tmp_path: Path, upload_server: Server
) -> None:
    jobs = s3.UploadJobs(tmp_path / "jobs")
    job = jobs.create_pack(client(), big, TARGET, part_bytes=PART)
    upload_server("expire", 2)
    with pytest.raises(s3.ExpiredSessionError):
        job.resume(client())
    state = json.loads(upload_server("state"))
    assert state["accepted"] and not state["deleted"]
    job.cancel(client())
    with pytest.raises(ga.GagaError) as caught:
        job.resume(client())
    assert caught.value.reason == "cancelled"
    state = json.loads(upload_server("state"))
    assert "archives/photos.gga" in state["deleted"] and state["objects"] == []


def test_expired_session_is_actionable(
    big: Path, tmp_path: Path, upload_server: Server, monkeypatch: pytest.MonkeyPatch
) -> None:
    jobs = s3.UploadJobs(tmp_path / "jobs")
    job = jobs.create_pack(client(), big, TARGET, part_bytes=PART)
    upload_server("expire", 2)
    with pytest.raises(s3.ExpiredSessionError, match="create a new S3Client") as caught:
        job.resume(client())
    assert isinstance(caught.value, ga.UnavailableError)
    assert "--" not in str(caught.value)
    assert job.status().confirmed_bytes == PART
    for name, value in upload_server.environ("RENEWED").items():
        monkeypatch.setenv(name, value)
    assert job.resume(client()).reused_bytes == PART
    assert json.loads(upload_server("state"))["signers"][-1] == "RENEWED"
    check_upload(upload_server, big, tmp_path)


def test_recover_the_index_of_a_published_archive(
    tree: Path, tmp_path: Path, upload_server: Server
) -> None:
    upload_server("conflict", "archives/photos.ggi")
    with client().pack(tree, TARGET, work_dir=tmp_path) as transfer:
        plan = transfer.plan
        with pytest.raises(ga.AlreadyExistsError):
            transfer.execute()
    upload_server("conflict")
    report = client().recover_index(plan.stage, work_dir=tmp_path)
    assert (report.archive, report.index) == (plan.archive, plan.index)
    assert report.archive_id == plan.archive_id and not report.already_published
    check_upload(upload_server, tree, tmp_path)


def test_restore_by_archive_and_version(restore_server: Server) -> None:
    """No selection or local job is involved, and planning is read-only."""
    aws = client()
    uri = "s3://photos/lifecycle.gga"
    plan = aws.plan_restore(uri, tier="standard", days=7)
    assert (plan.action, plan.tier, plan.days) == ("would_request", "standard", 7)
    assert plan.restore_bytes == 301
    assert (plan.before.state, plan.before.available) == ("cold", False)
    version = plan.before.object.version_id
    assert version == "original"
    assert [row[0] for row in json.loads(restore_server("trace"))] == ["HEAD"]

    token = app.CancellationToken()
    token.cancel()
    with pytest.raises(ga.CancelledError):
        aws.restore(uri, version_id=version, cancel=token)
    with pytest.raises(s3.RestoreRequiredError):
        app.verify(aws.open(uri))

    accepted = aws.restore(uri, version_id=version, tier="standard", days=7)
    assert accepted.action == "accepted"
    # Another client, such as one in a later process, sees the same state.
    assert client().restore_status(uri, version_id=version).state == "restoring"
    again = client().restore(uri, version_id=version)
    assert (again.action, again.restore_bytes) == ("already_in_progress", 0)
    restore_server("restored")
    status = client().restore_status(uri, version_id=version)
    assert status.available and status.state == "restored"
    assert status.expires_at == datetime(2099, 1, 1, tzinfo=timezone.utc)
    assert client().restore(uri, version_id=version).action == "already_available"
    with pytest.raises(ga.SourceChangedError):
        aws.restore_status(uri, version_id="other")

    trace = json.loads(restore_server("trace"))
    [post] = [row for row in trace if row[0] == "POST"]
    assert "versionId=original" in post[1]
    assert "<Days>7</Days>" in post[4] and "<Tier>Standard</Tier>" in post[4]
    with pytest.raises(s3.AccessDeniedError, match="identity"):
        aws.restore("s3://photos/denied.gga")


def test_pinned_remote_reads(restore_server: Server) -> None:
    source = client().open(
        "s3://photos/album.gga", version_id="original", index_uri="s3://photos/album.ggi"
    )
    report = app.verify(source)
    with ga.open_archive(VECTORS / "single.gga") as reader:
        assert report.info == reader.info
        assert list(app.list_entries(source)) == list(reader.entries())
    with pytest.raises(ga.SourceChangedError):
        client().open("s3://photos/album.gga", version_id="other")


def test_objects_are_paged_and_closable(restore_server: Server) -> None:
    items = list(client().list_objects("s3://photos/photos/"))
    assert [item.uri for item in items] == [
        "s3://photos/photos/one.gga",
        "s3://photos/photos/nested/two.ggi",
    ]
    assert items[0].size == 301 and items[0].storage_class == "STANDARD"
    objects = client().list_objects("s3://photos/photos/", batch_size=1)
    next(objects)
    objects.close()
    assert list(objects) == []
    token = app.CancellationToken()
    with client().list_objects("s3://photos/photos/", cancel=token) as objects:
        assert list(objects) == items
    assert not token.cancelled


def test_open_checks_cancellation_before_any_request(restore_server: Server) -> None:
    token = app.CancellationToken()
    token.cancel()
    with pytest.raises(ga.CancelledError):
        client().open("s3://photos/denied.gga", cancel=token)
    assert json.loads(restore_server("trace")) == []


FORKED = """
import os, signal, sys
import gagarchive as ga
from gagarchive import app, s3

URI = "s3://photos/single.gga"


def use(client):
    source = client.open(URI)
    assert app.verify(source).info.archive_size == client.head(URI).size
    return client, source


def refused(call, *args):
    try:
        call(*args)
    except ga.UnsupportedError as error:
        assert "new S3Client" in str(error), error
    else:
        raise AssertionError("used the S3 client of another process")


# Alarms stop even native code but are not inherited, so every process sets one.
signal.alarm(30)
# The child of a child inherits two unusable runtimes.
for generation in range(3):
    client, source = use(s3.S3Client(region="eu-west-1"))
    child = os.fork()
    if child:
        _, status = os.waitpid(child, 0)
        use(client)
        sys.exit(os.waitstatus_to_exitcode(status) and f"child {generation}: {status}")
    signal.alarm(10)
    refused(client.head, URI)
    refused(app.verify, source)
"""


def test_forked_children_need_their_own_client() -> None:
    data = (VECTORS / "single.gga").read_bytes()

    class KeepAlive(BaseHTTPRequestHandler):
        """Leave connections open, as S3 does, for the client to pool."""

        protocol_version = "HTTP/1.1"

        def do_HEAD(self) -> None:
            self.reply(200, data)

        def do_GET(self) -> None:
            first, last = self.headers["Range"].removeprefix("bytes=").split("-")
            start = int(first) if first else len(data) - int(last)
            body = data[start : int(last) + 1 if first else None]
            end = start + len(body) - 1
            self.reply(206, body, f"bytes {start}-{end}/{len(data)}")
            self.wfile.write(body)

        def reply(self, status: int, body: bytes, content_range: str = "") -> None:
            self.send_response(status)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("ETag", '"fixture"')
            if content_range:
                self.send_header("Content-Range", content_range)
            self.end_headers()

        def log_message(self, *_: object) -> None:
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), KeepAlive) as server:
        server.daemon_threads = True
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = {
            "AWS_ENDPOINT_URL": f"http://127.0.0.1:{server.server_port}",
            "AWS_ACCESS_KEY_ID": "TEST",
            "AWS_SECRET_ACCESS_KEY": "fixture-only",
            # Loading system certificates in a child would otherwise abort it.
            "OBJC_DISABLE_INITIALIZE_FORK_SAFETY": "YES",
        }
        process = spawn(FORKED, env=env)
        _, errors = process.communicate(timeout=60)
        server.shutdown()
    assert process.returncode == 0, errors


def test_hints_name_the_python_api(monkeypatch: pytest.MonkeyPatch) -> None:
    class UnknownClass(BaseHTTPRequestHandler):
        def do_HEAD(self) -> None:
            self.send_response(200)
            self.send_header("Content-Length", "1")
            self.send_header("ETag", '"fixture"')
            self.send_header("x-amz-storage-class", "FUTURE")
            self.end_headers()

        def log_message(self, *_: object) -> None:
            pass

    with HTTPServer(("127.0.0.1", 0), UnknownClass) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        monkeypatch.setenv("AWS_ENDPOINT_URL", f"http://127.0.0.1:{server.server_port}")
        monkeypatch.setenv("AWS_ACCESS_KEY_ID", "TEST")
        monkeypatch.setenv("AWS_SECRET_ACCESS_KEY", "fixture-only")
        with pytest.raises(ga.UnavailableError, match=r"S3Client\.head\(\)") as caught:
            client().restore_status("s3://photos/a.gga")
        server.shutdown()
    assert "gaga " not in str(caught.value)


def test_each_client_has_its_own_credentials(
    restore_server: Server, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    config = tmp_path / "config"
    config.write_text(
        "\n".join(
            f"[profile {name}]\nregion = {region}\naws_access_key_id = {name.upper()}\n"
            "aws_secret_access_key = fixture-only"
            for name, region in (("one", "eu-west-1"), ("two", "us-east-2"))
        )
    )
    monkeypatch.setenv("AWS_CONFIG_FILE", str(config))
    monkeypatch.delenv("AWS_ACCESS_KEY_ID")
    monkeypatch.delenv("AWS_SECRET_ACCESS_KEY")
    clients = [s3.S3Client(profile=name) for name in ("one", "two")]
    for _ in range(2):
        for item in clients:
            item.head("s3://photos/online.gga")
    trace = json.loads(restore_server("trace"))
    assert [row[2:4] for row in trace] == [["ONE", "eu-west-1"], ["TWO", "us-east-2"]] * 2
    assert clients[0].identity().account == "123456789012"


def test_missing_configuration(restore_server: Server, monkeypatch: pytest.MonkeyPatch) -> None:
    with pytest.raises(s3.MissingRegionError, match="region to S3Client"):
        s3.S3Client()
    monkeypatch.delenv("AWS_ACCESS_KEY_ID")
    monkeypatch.delenv("AWS_SECRET_ACCESS_KEY")
    with pytest.raises(s3.CredentialsError):
        client().identity()
    assert json.loads(restore_server("trace")) == []


def test_invalid_arguments(tree: Path) -> None:
    aws = client()
    for uri in ("photos/a.gga", "https://photos/a.gga", "s3://photos/"):
        with pytest.raises(ga.GagaError):
            aws.head(uri)
    with pytest.raises(ValueError, match="storage_class"):
        aws.pack(tree, TARGET, storage_class="GLACIER")  # type: ignore[arg-type]
    with pytest.raises(ValueError, match="tier"):
        aws.plan_restore(TARGET, tier="expedited")  # type: ignore[arg-type]
