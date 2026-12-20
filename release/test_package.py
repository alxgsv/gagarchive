"""Exercise the release gates with fake Apple tools, including on Linux."""

import contextlib
import hashlib
import io
import json
import os
import shlex
import subprocess
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

from release import package

HOST = "aarch64-apple-darwin"
FINGERPRINT = "A" * 40
IDENTITIES = f'''  1) {"B" * 40} "Apple Development: Test"
  2) {FINGERPRINT} "Developer ID Application: Test (TEST)"
'''
SIGNED = b"signed executable"


class PackageTests(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        stack.enter_context(patch.dict(os.environ))
        stack.enter_context(patch.object(package, "ROOT", root))
        stack.enter_context(patch.object(package.sys, "platform", "darwin"))
        self.target = root / "target"
        self.dist = self.target / "dist" / "1" / HOST
        self.executable = self.target / HOST / "release/gaga"
        self.executable.parent.mkdir(parents=True)
        self.executable.write_bytes(b"original")
        stack.enter_context(patch.object(package, "metadata", return_value={
            "target_directory": str(self.target), "packages": [{"version": "1"}],
        }))
        files = {}
        for name in ["LICENSE", "README.md", "docs/release.md"]:
            path = root / name
            path.parent.mkdir(exist_ok=True)
            path.touch()
            files[name] = path
        stack.enter_context(patch.object(package, "sources", return_value=files))
        stack.enter_context(patch.object(package, "notices", lambda src, host, path: path.touch()))
        self.qualify = stack.enter_context(patch.object(package, "qualify"))
        stack.enter_context(patch.object(subprocess, "run", side_effect=self.command))
        self.events = []
        self.status = "Accepted"
        self.submit_response = None
        self.fail = None

    def command(self, args, **kwargs):
        tool = Path(args[0]).name
        text = ""
        if tool == "rustc":
            text = f"host: {HOST}"
        elif tool == "security":
            text = IDENTITIES
        elif tool == "codesign":
            path = args[-1]
            if "--sign" in args:
                tool = "sign"
                self.assertEqual(args[args.index("--sign") + 1], FINGERPRINT)
                self.assertIn("--timestamp", args)
                self.assertEqual(args[args.index("--options") + 1], "runtime")
                self.assertNotEqual(path, self.executable)
                path.write_bytes(SIGNED)
            else:
                tool = "ticket" if "--check-notarization" in args else "verify"
                self.assertEqual(path.read_bytes(), SIGNED)
        elif tool == "xcrun":
            self.assertEqual(args[1], "notarytool")
            self.assertEqual(args[args.index("--keychain-profile") + 1], "test")
            tool = args[2]
            if tool == "submit":
                self.qualify.assert_called_once()
                self.qualify.reset_mock()
                self.assertIn("--wait", args)
                with zipfile.ZipFile(args[3]) as upload:
                    self.assertEqual(upload.namelist(), ["gaga"])
                    self.assertEqual(upload.read("gaga"), SIGNED)
                text = json.dumps({"id": "job", "status": self.status})
                if self.submit_response is not None:
                    text = self.submit_response
            elif tool == "log":
                self.assertEqual(args[3], "job")
                text = '{"issues": null}'
        elif tool == "gaga":
            text = "gaga 1"
        else:
            self.assertEqual(tool, "cargo")
        self.events.append(tool)
        result = subprocess.CompletedProcess(args, int(self.fail == tool), stdout=text)
        if kwargs.get("check"):
            result.check_returncode()
        return result

    def test_signed_release(self):
        package.main(["--notary-profile", "test"])
        self.assertEqual(self.events[-6:], ["sign", "verify", "gaga", "submit", "log", "ticket"])
        self.assertEqual(self.executable.read_bytes(), b"original")
        archive = self.dist / f"gaga-cli-1-{HOST}.tar.gz"
        with tarfile.open(archive) as tar:
            self.assertEqual(tar.extractfile(f"gaga-cli-1-{HOST}/gaga").read(), SIGNED)
        checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
        self.assertIn(checksum, (self.dist / "SHA256SUMS").read_text())
        self.assertEqual(len(list(self.dist.iterdir())), 3)

    def test_failures_leave_existing_release_untouched(self):
        self.dist.mkdir(parents=True)
        previous = self.dist / "SHA256SUMS"
        previous.write_text("old")
        for failure in ("sign", "verify", "submit", "log", "ticket"):
            with self.subTest(failure=failure):
                self.fail = failure
                with self.assertRaises(subprocess.CalledProcessError):
                    package.main(["--notary-profile", "test"])
                self.assertEqual(list(self.dist.iterdir()), [previous])
                self.assertEqual(previous.read_text(), "old")

    def test_non_accepted_response_even_with_zero_exit(self):
        for self.status in ("Invalid", "In Progress", None):
            with self.assertRaises(RuntimeError):
                package.main(["--notary-profile", "test"])
        self.assertNotIn("ticket", self.events)
        self.assertFalse(self.dist.exists())

    def test_early_submission_error_preserves_output_and_exit_code(self):
        self.fail = "submit"
        for response in ("Unknown Keychain profile", '{"error":"Unauthorized"}', '["offline"]', ""):
            with self.subTest(response=response), contextlib.redirect_stderr(io.StringIO()) as err:
                self.submit_response = response
                with self.assertRaises(subprocess.CalledProcessError) as error:
                    package.main(["--notary-profile", "test"])
                self.assertEqual(error.exception.returncode, 1)
                self.assertEqual(err.getvalue().strip(), response)
                self.assertEqual(self.events[-1], "submit")
                self.assertFalse(self.dist.exists())

    def test_malformed_success_never_reaches_ticket_check(self):
        for response in ("not JSON", "null", "{}", '{"status":"Accepted","id":" "}'):
            with self.subTest(response=response), contextlib.redirect_stderr(io.StringIO()) as err:
                self.submit_response = response
                with self.assertRaisesRegex(RuntimeError, "Unexpected notarization response"):
                    package.main(["--notary-profile", "test"])
                self.assertIn(response, err.getvalue())
                self.assertEqual(self.events[-1], "submit")
                self.assertFalse(self.dist.exists())

    def test_external_cargo_home_and_encoded_flags(self):
        cache = self.target / "external cargo"
        home = self.target / "user"
        with patch.dict(os.environ, HOME=str(home), CARGO_HOME=str(cache),
                        RUSTFLAGS="--ignored", CARGO_ENCODED_RUSTFLAGS="--cfg\x1frelease_test",
                        CFLAGS="-O2"):
            env = package.build_environment()
        rust = env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
        cflags = shlex.split(env["CFLAGS"])
        self.assertEqual(rust[:2], ["--cfg", "release_test"])
        self.assertNotIn("--ignored", rust)
        self.assertIn("-O2", cflags)
        for path in (home, cache):
            self.assertIn(f"--remap-path-prefix={path}=/build", rust)
            self.assertIn(f"-ffile-prefix-map={path}=/build", cflags)

    def test_plain_rustflags_survive_remapping(self):
        os.environ.pop("CARGO_ENCODED_RUSTFLAGS", None)
        os.environ["RUSTFLAGS"] = "--cfg release_test"
        rust = package.build_environment()["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
        self.assertEqual(rust[:2], ["--cfg", "release_test"])
        self.assertIn(f"--remap-path-prefix={Path.home()}=/build", rust)

    def test_no_upload_before_qualification(self):
        self.qualify.side_effect = RuntimeError("recovery failed")
        with self.assertRaises(RuntimeError):
            package.main(["--notary-profile", "test"])
        self.assertNotIn("submit", self.events)
        self.assertFalse(self.dist.exists())

    def test_mac_preview(self):
        package.main([])
        self.assertTrue((self.target / "preview" / "1" / HOST / f"gaga-cli-1-{HOST}-preview.tar.gz").is_file())
        self.assertFalse(self.dist.exists())
        self.assertEqual(self.events, ["rustc", "cargo", "gaga"])

    def test_linux_never_uses_apple_tools(self):
        with patch.object(package.sys, "platform", "linux"):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                package.main(["--notary-profile", "test"])
            package.main([])
        self.assertTrue((self.dist / "SHA256SUMS").is_file())
        self.assertEqual(self.events, ["rustc", "cargo", "gaga"])

    def test_no_ambiguous_or_development_identity(self):
        more = f'  3) {"C" * 40} "Developer ID Application: Other"'
        with patch.object(package, "output", return_value=IDENTITIES + more):
            with self.assertRaises(SystemExit):
                package.mac_identity(None)
            with self.assertRaises(SystemExit):
                package.mac_identity("B" * 40)
            self.assertEqual(package.mac_identity(FINGERPRINT.lower()), FINGERPRINT)
