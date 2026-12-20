"""Build, unpack and test a native CLI and the locked Rust workspace."""

import argparse
import gzip
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MAC_IDENTIFIER = "io.github.alxgsv.gagarchive.gaga"


def output(*args, cwd=ROOT):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def run(*args, cwd):
    subprocess.run(args, cwd=cwd, check=True)


def metadata(root, *flags):
    return json.loads(output("cargo", "metadata", "--format-version=1", "--frozen", *flags, cwd=root))


def sources():
    tracked = output("git", "ls-files", "-z", "--", "crates", "tests", "docs", "plan")
    names = set(tracked.rstrip("\0").split("\0"))
    names.update(("Cargo.lock", "Cargo.toml", "LICENSE", "release/README.md", "docs/release.md",
                  "release/check.py", "release/test_package.py", "release/consumer.rs", "release/consumer.toml",
                  "release/loopback.rs", "release/package.py", "release/licenses/objc2.txt",
                  "release/licenses/simd.txt"))
    files = {name: ROOT / name for name in names}
    files["README.md"] = ROOT / "release/README.md"
    return files


def bundle(staging, name, files):
    archive = staging / f"{name}.tar.gz"
    with gzip.GzipFile(str(archive), "wb", mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w|") as tar:
            for relative, path in sorted(files.items()):
                if path.is_symlink() or not path.is_file():
                    raise ValueError(f"Expected a regular file: {path}")
                info = tarfile.TarInfo(f"{name}/{relative}")
                info.mode = 0o755 if relative == "gaga" else 0o644
                info.size = path.stat().st_size
                with path.open("rb") as data:
                    tar.addfile(info, data)
    with tarfile.open(archive) as tar:
        tar.extractall(staging, filter="data")
    return staging / name


def notices(source, host, path):
    packages = metadata(source, "--filter-platform", host)["packages"]
    with path.open("wb") as out:
        for p in sorted(packages, key=lambda p: p["id"]):
            if not p["source"]:
                continue
            directory = Path(p["manifest_path"]).parent
            files = sorted(f for f in directory.rglob("*") if f.is_file() and
                           (f.parent.name == "LICENSES" or f.name.upper().startswith(
                               ("LICENSE", "NOTICE", "COPYING", "UNLICENSE"))))
            # These crates omit their repository-level license from the Cargo package.
            if p["repository"] == "https://github.com/Nugine/simd":
                files.append(source / "release/licenses/simd.txt")
            if p["repository"] == "https://github.com/madsmtm/objc2":
                files.append(source / "release/licenses/objc2.txt")
            if not files:
                raise ValueError(f"Missing license for {p['id']}")
            out.write(f"\n--- {p['name']} {p['version']} ({p['license']}) ---\n".encode())
            out.write((", ".join(p["authors"]) + "\n").encode())
            for f in files:
                out.write(f"\n{f.name}\n".encode())
                out.write(f.read_bytes() + b"\n")


def qualify(work, source, cli, build, target):
    run(sys.executable, "tests/generate_vectors.py", "--check", cwd=source)
    consumer = source / "release"
    shutil.copy(consumer / "consumer.toml", consumer / "Cargo.toml")
    shutil.copy(source / "Cargo.lock", consumer)
    for feature in ("core", "local", "cloud"):
        flags = [] if feature == "core" else ["--features", feature]
        run("cargo", "build", "--offline", *build, *flags, cwd=consumer)
        case = work / feature
        case.mkdir()
        (case / "note").write_bytes(b"hello")
        run(cli, "pack", "note", "-o", "from-cli.gga", cwd=case)
        run(target / "consumer", cwd=case)
        run(cli, "verify", "from-core.gga", cwd=case)
        if feature != "core":
            run(cli, "verify", "from-app.gga", cwd=case)
    case = work / "recovery"
    case.mkdir()
    run(sys.executable, "-u", consumer / "check.py", cli, target / "loopback", cwd=case)


def mac_identity(requested):
    identities = output("/usr/bin/security", "find-identity", "-v", "-p", "codesigning")
    valid = set(re.findall(r'\b([0-9A-Fa-f]{40}) "Developer ID Application:', identities))
    valid = {fingerprint.upper() for fingerprint in valid}
    if requested:
        valid &= {requested.upper()}
    if len(valid) != 1:
        raise SystemExit("Expected one valid Developer ID Application identity. "
                         "Select its SHA-1 with --sign-identity from "
                         "'security find-identity -v -p codesigning'.")
    return valid.pop()


def sign_mac(executable, work, identity):
    # Cargo may share the output with its cache through a hard link.
    staged = work / "gaga"
    shutil.copy(executable, staged)
    run("/usr/bin/codesign", "--force", "--sign", identity, "--identifier", MAC_IDENTIFIER,
        "--options", "runtime", "--timestamp", staged, cwd=work)
    run("/usr/bin/codesign", "--verify", "--strict", staged, cwd=work)
    return staged


def notarize_mac(cli, work, profile):
    # A standalone Mach-O has an embedded signature. Apple accepts ZIP as
    # transport and serves the ticket online for the identical CLI in the tarball.
    archive = work / "gaga.zip"
    # The reproducible tarball uses 1970, earlier than ZIP's 1980 minimum.
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED, strict_timestamps=False) as upload:
        upload.write(cli, "gaga")
    notary = ["/usr/bin/xcrun", "notarytool"]
    auth = ["--keychain-profile", profile]
    print("Submitting gaga to Apple for notarization…", flush=True)
    result = subprocess.run([*notary, "submit", archive, *auth, "--wait",
                             "--output-format", "json"], cwd=work, stdout=subprocess.PIPE, text=True)
    try:
        submission = json.loads(result.stdout)
    except json.JSONDecodeError:
        submission = None
    job_id = submission.get("id") if isinstance(submission, dict) else None
    if not isinstance(job_id, str) or not job_id.strip():
        # Authentication and transport errors can precede the submission ID.
        if result.stdout:
            print(result.stdout.rstrip(), file=sys.stderr)
        result.check_returncode()
        raise RuntimeError("Unexpected notarization response")
    status = submission.get("status")
    print(f"Apple notarization {job_id}: {status}", flush=True)
    if status in ("Accepted", "Invalid", "Rejected"):
        log = json.loads(output(*notary, "log", job_id, *auth, cwd=work))
        for issue in log.get("issues") or []:
            print(issue, file=sys.stderr)
    result.check_returncode()
    if status != "Accepted":
        raise RuntimeError(f"Notarization {job_id} did not succeed ({status})")
    run("/usr/bin/codesign", "--verify", "--strict", "--check-notarization", cli, cwd=work)


def build_environment():
    """Keep local paths out of diagnostics embedded in the distributed CLI."""
    env = dict(os.environ, CARGO_PROFILE_RELEASE_STRIP="symbols")
    paths = [Path.home()]
    if env.get("CARGO_HOME"):
        cargo_home = Path(env["CARGO_HOME"]).absolute()
        env["CARGO_HOME"] = str(cargo_home)
        paths.extend([cargo_home, cargo_home.resolve()])
    paths = list(dict.fromkeys(paths))

    # Cargo gives encoded flags precedence. Preserve the caller's effective
    # flags and keep each path (including spaces) in a single rustc argument.
    plain = env.pop("RUSTFLAGS", "")
    rust = env.get("CARGO_ENCODED_RUSTFLAGS", "\x1f".join(plain.split()))
    remaps = [f"--remap-path-prefix={path}=/build" for path in paths]
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(([rust] if rust else []) + remaps)
    env["CC_SHELL_ESCAPED_FLAGS"] = "1"
    cflags = shlex.join([f"-ffile-prefix-map={path}=/build" for path in paths])
    env["CFLAGS"] = f"{env.get('CFLAGS', '')} {cflags}".strip()
    return env


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--notary-profile", metavar="NAME",
                        help="sign and submit the CLI to Apple using this Keychain profile "
                             "(macOS defaults to a local preview)")
    parser.add_argument("--sign-identity", metavar="SHA1",
                        help="select one Developer ID Application identity when several are valid")
    args = parser.parse_args(argv)
    if any(value is not None and not value.strip() for value in vars(args).values()):
        parser.error("signing arguments cannot be blank")
    if args.sign_identity and not args.notary_profile:
        parser.error("--sign-identity requires --notary-profile")
    if args.notary_profile and sys.platform != "darwin":
        parser.error("Apple notarization requires macOS")
    preview = sys.platform == "darwin" and not args.notary_profile
    if preview:
        print("Local macOS preview only. Use --notary-profile NAME for a release.", flush=True)
    identity = mac_identity(args.sign_identity) if args.notary_profile else None
    workspace = metadata(ROOT, "--no-deps")
    version, = {p["version"] for p in workspace["packages"]}
    host, = [s.split()[1] for s in output("rustc", "-vV").splitlines() if s.startswith("host:")]
    target = Path(workspace["target_directory"])
    os.environ["CARGO_TARGET_DIR"] = str(target)
    build = ["--release", "--target", host]
    profile = target / host / "release"
    with tempfile.TemporaryDirectory(prefix="gaga-release-") as directory:
        work = Path(directory)
        os.environ["TMPDIR"] = directory
        source = bundle(work, f"gagarchive-{version}-source", sources())
        subprocess.run(["cargo", "build", "--frozen", *build, "-p", "gaga-cli"],
                       cwd=source, env=build_environment(), check=True)
        notices(source, host, work / "THIRD-PARTY.txt")
        executable = profile / "gaga"
        if identity:
            executable = sign_mac(executable, work, identity)
        suffix = "-preview" if preview else ""
        binary = bundle(work, f"gaga-cli-{version}-{host}{suffix}", {
            "gaga": executable, "LICENSE": source / "LICENSE",
            "THIRD-PARTY.txt": work / "THIRD-PARTY.txt", "README.md": source / "README.md",
            **{f"docs/{f.name}": f for f in (source / "docs").iterdir() if f.is_file()},
        })
        cli = binary / "gaga"
        if output(cli, "--version") != f"gaga {version}":
            raise ValueError("CLI and workspace versions differ")
        qualify(work, source, cli, build, profile)
        if args.notary_profile:
            if cli.read_bytes() != executable.read_bytes():
                raise RuntimeError("Packaged CLI differs from the signed executable")
            notarize_mac(cli, work, args.notary_profile)

        dist = ROOT / "target" / ("preview" if preview else "dist") / version / host
        dist.mkdir(parents=True, exist_ok=True)
        lines = []
        for archive in (work / f"{binary.name}.tar.gz", work / f"{source.name}.tar.gz"):
            checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
            lines.append(f"{checksum}  {archive.name}\n")
            shutil.copyfile(archive, dist / archive.name)
        (dist / "SHA256SUMS").write_text("".join(lines))
        print(dist)


if __name__ == "__main__":
    main()
