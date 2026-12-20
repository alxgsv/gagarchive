"""Exercise a packaged gaga in a new directory. No AWS credentials or network beyond loopback."""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

CLI, SERVER = sys.argv[1:]
ROOT = Path.cwd()
ENV = {"HOME": str(ROOT), "TMPDIR": str(ROOT)}
RSS = []
PREFIX = "s3://photos/archives/"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(*args, code=0, env=ENV):
    # wait4 accounts for this CLI process alone, excluding the in-memory S3 server.
    with tempfile.TemporaryFile(dir=ROOT) as out, tempfile.TemporaryFile(dir=ROOT) as err:
        with subprocess.Popen([CLI, *args], env=env, stdout=out, stderr=err) as worker:
            _, status, usage = os.wait4(worker.pid, 0)
            worker.returncode = os.waitstatus_to_exitcode(status)
            RSS.append(usage.ru_maxrss)
            err.seek(0)
            require(worker.returncode == code, f"{args}: exit {worker.returncode} {err.read()!r}")
        out.seek(0)
        return out.read().decode()


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def manifest(tree):
    return {p.relative_to(tree).as_posix(): digest(p) if p.is_file() else None
            for p in sorted(tree.rglob("*"))}


def recover(expected):
    # Hide the archive completely during offline browsing.
    Path("tree.gga").rename("offline")
    rows = [json.loads(line) for line in run("ls", "tree.ggi", "--json").splitlines()]
    require({r["path"] for r in rows} == expected.keys(), "offline listing changed")
    require({r["codec"] for r in rows if r["kind"] == "file"} == {"store", "zstd"},
            "expected both codecs")
    Path("offline").rename("tree.gga")
    for kind in ("paired", "embedded"):
        if kind == "embedded":
            Path("tree.ggi").unlink()
        run("verify", "tree.gga")
        run("extract", "tree.gga", "-o", kind)
        require(manifest(Path(kind)) == expected, f"{kind} recovery changed the tree")
        run("extract", "tree.gga", "large", "-o", kind, code=7)
        shutil.rmtree(kind)
    run("index", "tree.gga")
    require(digest(Path("tree.ggi")) == digest(ROOT / "tree.ggi"), "index mismatch")


def transfer(mode):
    jobs = Path.cwd() / "jobs"
    env = dict(ENV, AWS_REGION="us-east-1", AWS_EC2_METADATA_DISABLED="true",
               AWS_ACCESS_KEY_ID="TEST", AWS_SECRET_ACCESS_KEY="fixture",
               AWS_MAX_ATTEMPTS="1", GAGA_JOBS_DIR=str(jobs))
    with subprocess.Popen([SERVER, mode], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          text=True, env=ENV) as server:
        try:
            endpoint = server.stdout.readline().strip()
            require(endpoint.startswith("http://127.0.0.1:"), "fixture failed to start")
            env["AWS_ENDPOINT_URL"] = endpoint
            args = ["upload", "--resumable", "--storage-class", "STANDARD", "../tree.gga", PREFIX]
            if mode == "kill":
                with subprocess.Popen([CLI, *args], env=env) as worker:
                    try:
                        require(server.stdout.readline().strip() == "accepted", "part not received")
                    finally:
                        worker.kill()
                        worker.wait()
                print("release", file=server.stdin, flush=True)
            else:
                run(*args, code=1 if mode == "disconnect" else 0, env=env)
            if mode != "normal":
                job = json.loads(run("jobs", "--json", env=env))
                require(not job["running"] and job["confirmed_bytes"] == 0, "wrong checkpoint")
                scratch = sum(f.stat().st_size for f in jobs.rglob("*") if f.is_file())
                print(f"{mode}: job files at interruption={scratch} bytes")
                run("resume", job["id"], env=dict(env, AWS_ACCESS_KEY_ID="ROTATED"))
            found = run("objects", PREFIX, "--indexes-only", env=env).strip()
            require(found == PREFIX + "tree.ggi", "index discovery failed")
            run("extract", PREFIX + "tree.gga", "large", "--index-url", found, "-o", "remote", env=env)
            require(digest(Path("remote/large")) == digest(ROOT / "input/large"), "range read failed")
            print("finish", file=server.stdin, flush=True)
            counts = server.stdout.readline().split()
            require(server.wait(timeout=15) == 0 and len(counts) == 2, "fixture failed")
            print(f"{mode}: requests={counts[0]} replayed archive bytes={counts[1]}")
        finally:
            if server.poll() is None:
                server.kill()


def main():
    tree = Path("input")
    (tree / "empty").mkdir(parents=True)
    big = tree / "large"
    with big.open("wb") as stream:
        for i in range(64):
            stream.write(hashlib.shake_256(bytes([i])).digest(1 << 20))
    for i in range(4096):
        path = tree / str(i // 128) / f"{i}.txt"
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(f"entry {i}\n".encode() * 256)

    expected = manifest(tree)
    run("pack", big, "-o", "single.gga")
    run("extract", "single.gga", "-o", "single")
    require(digest(Path("single/large")) == expected["large"], "single file changed")
    run("pack", tree, "-o", "tree.gga", "--index")
    print("large SHA-256", expected["large"])
    print("manifest SHA-256", hashlib.sha256(json.dumps(expected, sort_keys=True).encode()).hexdigest())
    for mode in ("normal", "disconnect", "kill"):
        (ROOT / mode).mkdir()
        os.chdir(ROOT / mode)
        transfer(mode)
        require(digest(Path("tree.gga")) == digest(ROOT / "tree.gga"), "uploaded bytes changed")
        require(digest(Path("tree.ggi")) == digest(ROOT / "tree.ggi"), "uploaded index changed")
        recover(expected)
        os.chdir(ROOT)
        shutil.rmtree(mode)
    print("peak CLI RSS (completed commands), bytes", max(RSS) * (1 if sys.platform == "darwin" else 1024))


if __name__ == "__main__":
    main()
