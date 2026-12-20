"""Build Gagarchive.app and its disk image. Sign and notarize both for a release."""

import argparse
import hashlib
import json
import os
import plistlib
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from package import ROOT, build_environment, mac_identity, metadata, output, run

DESKTOP = ROOT / "desktop"
NAME = "Gagarchive"
IDENTIFIER = "io.github.alxgsv.gagarchive"
HOST = "aarch64-apple-darwin"
MINIMUM_MACOS = "12.0"
PREFIXES = ("LICENSE", "NOTICE", "COPYING", "UNLICENSE")


def licenses_in(directory):
    return sorted(f for f in directory.rglob("*") if f.is_file() and
                  (f.parent.name == "LICENSES" or f.name.upper().startswith(PREFIXES)))


def notices(packages, path):
    """Some crates omit their license text. Supply it, or fail the build."""
    directories = {p["name"]: Path(p["manifest_path"]).parent for p in packages}
    apache = directories["serde"] / "LICENSE-APACHE"
    supplied = ROOT / "release/licenses"
    with path.open("wb") as out:
        for p in sorted(packages, key=lambda p: p["id"]):
            if not p["source"]:
                continue
            files = licenses_in(Path(p["manifest_path"]).parent)
            if not files:
                if p["repository"] == "https://github.com/madsmtm/objc2":
                    files = [supplied / "objc2.txt"]
                elif p["repository"] == "https://github.com/Nugine/simd":
                    files = [supplied / "simd.txt"]
                elif p["name"] in ("seahash", "taffy"):
                    files = [supplied / f"{p['name']}.txt"]
                elif p["repository"] == "https://github.com/longbridge/rust-i18n":
                    files = licenses_in(directories["rust-i18n"])
                elif "Apache-2.0" in p["license"]:
                    files = [apache]
            if not files:
                raise ValueError(f"Missing license for {p['id']}")
            out.write(f"\n--- {p['name']} {p['version']} ({p['license']}) ---\n".encode())
            out.write((", ".join(p["authors"]) + "\n").encode())
            for f in files:
                out.write(f"\n{f.name}\n".encode() + f.read_bytes() + b"\n")


def icon(work, path):
    iconset = work / "icon.iconset"
    iconset.mkdir()
    for size in (16, 32, 128, 256, 512):
        for scale, suffix in ((1, ""), (2, "@2x")):
            pixels = str(size * scale)
            subprocess.run(["/usr/bin/sips", "-z", pixels, pixels, DESKTOP / "icons/icon.png",
                            "--out", iconset / f"icon_{size}x{size}{suffix}.png"],
                           check=True, stdout=subprocess.DEVNULL)
    run("/usr/bin/iconutil", "-c", "icns", iconset, "-o", path, cwd=work)


def assemble(work, executable, version, packages):
    app = work / "image" / f"{NAME}.app"
    resources = app / "Contents/Resources"
    resources.mkdir(parents=True)
    (app / "Contents/MacOS").mkdir()
    shutil.copy(executable, app / "Contents/MacOS" / NAME)
    shutil.copy(ROOT / "LICENSE", resources)
    notices(packages, resources / "THIRD-PARTY.txt")
    icon(work, resources / f"{NAME}.icns")
    with (app / "Contents/Info.plist").open("wb") as out:
        plistlib.dump({
            "CFBundleDevelopmentRegion": "en",
            "CFBundleExecutable": NAME,
            "CFBundleIconFile": NAME,
            "CFBundleIdentifier": IDENTIFIER,
            "CFBundleInfoDictionaryVersion": "6.0",
            "CFBundleName": NAME,
            "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": version,
            "CFBundleVersion": version,
            "LSApplicationCategoryType": "public.app-category.utilities",
            "LSMinimumSystemVersion": MINIMUM_MACOS,
            "NSHighResolutionCapable": True,
        }, out)
    return app


def notarize(upload, staple, work, profile):
    """Submit a file to Apple and attach the ticket so it opens offline."""
    notary = ["/usr/bin/xcrun", "notarytool"]
    auth = ["--keychain-profile", profile]
    print(f"Submitting {upload.name} to Apple for notarization…", flush=True)
    submission = json.loads(output(*notary, "submit", upload, *auth, "--wait",
                                   "--output-format", "json", cwd=work))
    print(f"Apple notarization {submission['id']}: {submission['status']}", flush=True)
    log = json.loads(output(*notary, "log", submission["id"], *auth, cwd=work))
    for issue in log.get("issues") or []:
        print(issue, file=sys.stderr)
    if submission["status"] != "Accepted":
        raise RuntimeError(f"Notarization {submission['id']} did not succeed")
    run("/usr/bin/xcrun", "stapler", "staple", "-q", staple, cwd=work)
    run("/usr/bin/xcrun", "stapler", "validate", "-q", staple, cwd=work)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--notary-profile", metavar="NAME",
                        help="sign and submit to Apple using this Keychain profile "
                             "(defaults to a local preview with an ad hoc signature)")
    parser.add_argument("--sign-identity", metavar="SHA1",
                        help="select one Developer ID Application identity when several are valid")
    args = parser.parse_args(argv)
    if args.sign_identity and not args.notary_profile:
        parser.error("--sign-identity requires --notary-profile")
    if output("git", "status", "--porcelain", "--", "desktop", "crates", "LICENSE"):
        raise SystemExit("Commit or set aside changes to desktop and crates first.")
    identity = mac_identity(args.sign_identity) if args.notary_profile else "-"
    signing = ["--options", "runtime", "--timestamp"] if args.notary_profile else []

    workspace = metadata(DESKTOP, "--filter-platform", HOST)
    version, = {p["version"] for p in workspace["packages"] if p["name"] == "gaga-desktop"}
    env = dict(build_environment(), MACOSX_DEPLOYMENT_TARGET=MINIMUM_MACOS)
    subprocess.run(["cargo", "build", "--frozen", "--release", "--target", HOST],
                   cwd=DESKTOP, env=env, check=True)
    executable = Path(workspace["target_directory"]) / HOST / "release" / NAME

    with tempfile.TemporaryDirectory(prefix="gaga-desktop-") as directory:
        work = Path(directory)
        app = assemble(work, executable, version, workspace["packages"])
        run("/usr/bin/codesign", "--force", "--sign", identity, *signing, app, cwd=work)
        run("/usr/bin/codesign", "--verify", "--strict", "--deep", app, cwd=work)
        if args.notary_profile:
            upload = work / f"{NAME}.zip"
            run("/usr/bin/ditto", "-c", "-k", "--keepParent", app, upload, cwd=work)
            notarize(upload, app, work, args.notary_profile)

        suffix = "" if args.notary_profile else "-preview"
        image = work / f"gaga-desktop-{version}-{HOST}{suffix}.dmg"
        os.symlink("/Applications", app.parent / "Applications")
        run("/usr/bin/hdiutil", "create", "-quiet", "-volname", NAME, "-srcfolder", app.parent,
            "-fs", "HFS+", "-format", "UDZO", image, cwd=work)
        if args.notary_profile:
            run("/usr/bin/codesign", "--sign", identity, "--timestamp", image, cwd=work)
            notarize(image, image, work, args.notary_profile)

        dist = ROOT / "target" / ("dist" if args.notary_profile else "preview") / version / "desktop"
        dist.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(image, dist / image.name)
        checksum = hashlib.sha256(image.read_bytes()).hexdigest()
        (dist / "SHA256SUMS").write_text(f"{checksum}  {image.name}\n")
        print(dist / image.name)


if __name__ == "__main__":
    main()
