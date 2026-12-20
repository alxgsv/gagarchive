"""Run install.sh against a loopback server with stand-ins for the system tools."""

import functools
import hashlib
import http.server
import io
import os
import pty
import re
import shutil
import signal
import subprocess
import tarfile
import tempfile
import threading
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "install.sh"
MAC = "aarch64-apple-darwin"
LINUX = "x86_64-unknown-linux-gnu"


class Quiet(http.server.SimpleHTTPRequestHandler):
    stalled = None  # Set by a test to hold a download halfway.

    def log_message(self, *args):
        pass

    def copyfile(self, source, outputfile):
        if not (self.stalled and self.path.endswith(".tar.gz")):
            return super().copyfile(source, outputfile)
        started, closed = self.stalled
        outputfile.write(source.read(50))
        outputfile.flush()
        started.set()
        self.connection.settimeout(20)
        if self.connection.recv(1) == b"":
            closed.set()


class InstallTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name).resolve()
        self.home, self.tools, self.www, self.tmp = (root / n for n in ("home dir", "tools", "www", "tmp"))
        for directory in (self.home, self.tools, self.www, self.tmp):
            directory.mkdir()
        self.bin = self.home / ".local/bin"
        self.system("Linux", "x86_64")
        self.tool("getconf", "echo 'glibc 2.36'")
        self.tool("codesign", 'echo "$@" >> "$TMPDIR/../codesign"')
        self.codesign = root / "codesign"
        self.publish("1.0.0")
        server = http.server.ThreadingHTTPServer(
            ("127.0.0.1", 0), functools.partial(Quiet, directory=str(self.www)))
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{server.server_port}"

    def tool(self, name, body):
        path = self.tools / name
        path.write_text(f"#!/bin/sh\n{body}\n")
        path.chmod(0o755)

    def system(self, name, machine, translated=0):
        self.tool("uname", f'case "$1" in -s) echo {name} ;; -m) echo {machine} ;; esac')
        self.tool("sysctl", f"echo {translated}")

    def publish(self, version, targets=(MAC, LINUX), program=None):
        release = self.www / f"download/v{version}"
        release.mkdir(parents=True)
        data = (program or f"#!/bin/sh\necho gaga {version}\n").encode()
        lines = [f"{'0' * 64}  gaga-desktop-{version}-{MAC}.dmg\n"]
        for target in targets:
            name = f"gaga-cli-{version}-{target}"
            with tarfile.open(release / f"{name}.tar.gz", "w:gz") as tar:
                info = tarfile.TarInfo(f"{name}/gaga")
                info.mode, info.size = 0o755, len(data)
                tar.addfile(info, io.BytesIO(data))
            digest = hashlib.sha256((release / f"{name}.tar.gz").read_bytes()).hexdigest()
            lines.append(f"{digest}  {name}.tar.gz\n")
        (release / "SHA256SUMS").write_text("".join(lines))
        shutil.rmtree(self.www / "latest", ignore_errors=True)
        shutil.copytree(release, self.www / "latest/download")

    def environment(self, **env):
        env = {"HOME": str(self.home), "TMPDIR": str(self.tmp), "SHELL": "/bin/bash",
               "PATH": f"{self.tools}:{os.environ['PATH']}", "GAGA_RELEASES_URL": self.url, **env}
        return {name: value for name, value in env.items() if value is not None}

    def install(self, *args, script=None, cwd=None, **env):
        # Feed the script through a pipe, like curl does.
        result = subprocess.run(["sh", "-s", "--", *args], input=script or SCRIPT.read_text(),
                                env=self.environment(**env), cwd=cwd, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.assertEqual(list(self.tmp.iterdir()), [], "temporary files are left")
        return result.returncode, result.stdout

    def on_terminal(self, interrupt=None, **env):
        master, slave = pty.openpty()
        with SCRIPT.open() as script:
            process = subprocess.Popen(
                ["sh"], stdin=script, stdout=slave, stderr=slave, start_new_session=True,
                env=self.environment(TERM="xterm", LC_ALL="en_US.UTF-8", **env))
        os.close(slave)
        chunks = []

        def read():
            while True:
                try:
                    data = os.read(master, 4096)
                except OSError:  # Linux reports a closed terminal as an error.
                    return
                if not data:
                    return
                chunks.append(data)

        reader = threading.Thread(target=read, daemon=True)
        reader.start()
        if interrupt:
            self.assertTrue(interrupt.wait(20))
            os.killpg(process.pid, signal.SIGINT)
        code = process.wait(30)
        reader.join(5)
        os.close(master)
        self.assertEqual(list(self.tmp.iterdir()), [], "temporary files are left")
        return code, b"".join(chunks).decode()

    def installs(self, *args, **env):
        code, output = self.install(*args, **env)
        self.assertEqual(code, 0, output)
        return output

    def refuses(self, message, *args, **env):
        code, output = self.install(*args, **env)
        self.assertNotEqual(code, 0, output)
        self.assertIn(message, output)
        if self.bin.exists():
            self.assertFalse(list(self.bin.glob(".gaga-*")), "a staged binary is left")
        return output

    def version(self):
        return subprocess.check_output([self.bin / "gaga"], text=True).strip()

    def test_install_and_upgrade_keep_old_versions(self):
        self.installs()
        self.assertEqual(self.version(), "gaga 1.0.0")
        self.assertFalse(self.codesign.exists())
        self.publish("1.1.0-rc.1")
        self.installs()
        self.assertEqual(self.version(), "gaga 1.1.0-rc.1")
        self.installs("--version", "v1.0.0")
        self.assertEqual(self.version(), "gaga 1.0.0")
        self.assertEqual(sorted(p.name for p in self.bin.iterdir()),
                         ["gaga", "gaga-1.0.0", "gaga-1.1.0-rc.1"])

    def test_path_is_added_once_and_works(self):
        for shell, system, name in (("bash", "Linux", ".bashrc"), ("bash", "Darwin", ".bash_profile"),
                                    ("zsh", "Linux", ".zshrc"),
                                    ("fish", "Linux", ".config/fish/conf.d/gaga.fish")):
            with self.subTest(shell=shell, system=system):
                self.system(system, "arm64" if system == "Darwin" else "x86_64")
                self.installs(SHELL=f"/bin/{shell}")
                self.installs(SHELL=f"/bin/{shell}")
                text = (self.home / name).read_text()
                self.assertEqual(text.count("$HOME/.local/bin"), 1)
        found = subprocess.check_output(["sh", "-c", '. "$HOME/.bashrc"; command -v gaga'],
                                        env={**os.environ, "HOME": str(self.home)}, text=True)
        self.assertEqual(found.strip(), str(self.bin / "gaga"))

    def test_path_can_be_left_alone(self):
        self.installs("--no-modify-path")
        self.assertEqual([p.name for p in self.home.iterdir()], [".local"])

    def test_reports_another_gaga_first_on_path(self):
        self.tool("gaga", "echo old")
        output = self.installs(PATH=f"{self.tools}:{self.bin}:{os.environ['PATH']}")
        self.assertIn(f"finds {self.tools}/gaga first", output)
        self.assertFalse((self.home / ".bashrc").exists())

    def test_custom_directory(self):
        self.installs("--dir", str(self.home / "my tools"))
        self.assertTrue((self.home / "my tools/gaga").is_symlink())
        self.assertFalse(self.bin.exists())
        self.installs("--dir", "bin", cwd=self.home, CDPATH=f".:{self.home}")
        self.assertIn('export PATH="$HOME/bin:$PATH"', (self.home / ".bashrc").read_text())

    def test_special_characters_stay_out_of_the_configuration(self):
        for name in ('a"b', "a$b", "a`b", "a\\b", "a:b", "a\nb"):
            with self.subTest(name=name):
                output = self.installs("--dir", str(self.home / name))
                self.assertFalse((self.home / ".bashrc").exists())
                self.assertNotIn("export PATH", output)

    def test_unknown_shell_gets_instructions(self):
        output = self.installs(SHELL="/bin/sh")
        self.assertIn('export PATH="$HOME/.local/bin:$PATH"', output)
        self.assertNotIn("new terminal", output)
        self.installs(SHELL=None)  # bash fills it in, dash leaves it unset.
        self.assertNotIn("new terminal", self.installs("--no-modify-path"))

    def test_path_with_a_trailing_slash(self):
        self.installs(PATH=f"{self.tools}:{os.environ['PATH']}:{self.bin}/")
        self.assertFalse((self.home / ".bashrc").exists())

    def test_terminal_progress(self):
        code, output = self.on_terminal(NO_COLOR="1")
        self.assertEqual(code, 0, output)
        self.assertRegex(output, r"\d+% ")
        self.assertIn("\u28c0", output)
        self.assertIsNone(re.search(r"\x1b\[\d*m", output))
        self.assertGreater(output.rfind("\x1b[?25h"), output.rfind("\x1b[?25l"))

    def test_interrupted_download(self):
        started, closed = threading.Event(), threading.Event()
        Quiet.stalled = started, closed
        self.addCleanup(setattr, Quiet, "stalled", None)
        code, output = self.on_terminal(interrupt=started)
        self.assertEqual(code, 130, output)
        self.assertTrue(closed.wait(5), "the download is still running")
        self.assertTrue(output.endswith("\x1b[?25h"), repr(output[-40:]))
        self.assertFalse((self.bin / "gaga").exists())

    @unittest.skipUnless(shutil.which("wget"), "wget is not installed")
    def test_wget(self):
        only = self.tools.parent / "only"
        only.mkdir()
        for name in ("sh", "id", "tar", "gzip", "sed", "awk", "grep", "cut", "mkdir", "mktemp", "cp", "chmod",
                     "mv", "ln", "rm", "cat", "readlink", "tr", "wget", "sha256sum", "shasum"):
            if found := shutil.which(name):
                (only / name).symlink_to(found)
        self.installs(PATH=f"{self.tools}:{only}")
        self.refuses("Could not download", "--version", "9.9.9", PATH=f"{self.tools}:{only}")

    def test_mac_signature(self):
        self.system("Darwin", "x86_64", translated=1)
        self.installs()
        self.assertIn('certificate leaf[subject.OU] = "5YNM364C95"', self.codesign.read_text())
        self.tool("codesign", "exit 3")
        self.publish("1.1.0")
        self.refuses("signature or notarization check failed")
        self.assertEqual(self.version(), "gaga 1.0.0")

    def test_unsupported_systems(self):
        self.tool("getconf", "echo 'glibc 2.31'")
        self.refuses("This system has 2.31")
        self.tool("getconf", "exit 1")
        self.refuses("this system has none")
        for system, machine, message in (("Linux", "aarch64", "Linux on aarch64"),
                                         ("Darwin", "x86_64", "Intel Macs"), ("FreeBSD", "amd64", "FreeBSD")):
            with self.subTest(system=system):
                self.system(system, machine)
                self.tool("sysctl", "exit 1")
                self.refuses(message)
        self.assertFalse(self.bin.exists())

    def test_bad_releases_keep_the_current_version(self):
        self.installs()
        self.publish("1.1.0")
        (self.www / f"download/v1.1.0/gaga-cli-1.1.0-{LINUX}.tar.gz").write_bytes(b"damaged")
        self.refuses("checksum")
        self.publish("1.2.0", targets=(MAC,))
        self.refuses("no gaga build for Linux")
        self.publish("1.3.0", program="#!/bin/sh\nexit 1\n")
        self.refuses("does not run")
        self.refuses("Could not download", "--version", "9.9.9")
        self.assertEqual(self.version(), "gaga 1.0.0")

    def test_foreign_gaga_is_not_replaced(self):
        self.bin.mkdir(parents=True)
        (self.bin / "gaga").write_text("mine")
        self.refuses("not installed by this script")
        self.assertEqual((self.bin / "gaga").read_text(), "mine")

    def test_sudo_needs_a_directory(self):
        self.tool("id", "echo 0")
        self.refuses("without sudo", SUDO_USER="someone")
        self.installs("--dir", str(self.home / "system"), SUDO_USER="someone")
        self.assertFalse((self.home / ".bashrc").exists())

    def test_invalid_versions(self):
        for version in ("v", "latest", "../1.0.0"):
            with self.subTest(version=version):
                self.refuses("Invalid version", "--version", version)

    def test_truncated_script_does_nothing(self):
        text = SCRIPT.read_text()
        for size in (len(text) // 2, text.rindex("main ")):
            self.install(script=text[:size])
            self.assertEqual(list(self.home.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
