#!/usr/bin/env python3
"""Package a native RookieClip release binary and its distribution notices."""

import argparse
import hashlib
import json
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import tempfile
from zipfile import ZIP_DEFLATED, ZipFile


REPO = Path(__file__).resolve().parent.parent
PACKAGE = "rookieclip-daemon"
MAC_TARGETS = {
    "aarch64-apple-darwin": "arm64",
    "x86_64-apple-darwin": "x86_64",
}
LICENSE_NAME = re.compile(r"^(LICENSES?|LICENCE|COPYING|NOTICE)(?:[-_.].*)?$", re.I)
APP_NAME = "RookieClip"
DEFAULT_BUNDLE_ID = "io.github.rookie502.rookieclip"
BRAND_RESOURCES = REPO / "crates" / "daemon" / "resources"


def run(*command):
    return subprocess.check_output(command, cwd=REPO, text=True).strip()


def notices(metadata, package_id):
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    pending = [package_id]
    included = set()
    while pending:
        package_id = pending.pop()
        if package_id in included:
            continue
        included.add(package_id)
        pending.extend(
            dependency["pkg"]
            for dependency in nodes[package_id]["deps"]
            if any(kind["kind"] is None for kind in dependency["dep_kinds"])
        )

    external = sorted(
        (packages[package_id] for package_id in included if packages[package_id]["source"]),
        key=lambda package: (package["name"], package["version"]),
    )
    sections = []
    for package in external:
        directory = Path(package["manifest_path"]).parent
        documents = {
            path for path in directory.iterdir()
            if path.is_file() and LICENSE_NAME.fullmatch(path.name)
        }
        if (directory / "LICENSES").is_dir():
            documents.update(path for path in (directory / "LICENSES").iterdir() if path.is_file())
        if package["license_file"]:
            declared = (directory / package["license_file"]).resolve()
            if declared.is_relative_to(directory.resolve()) and declared.is_file():
                documents.add(declared)
        sections.extend([f'{package["name"]} {package["version"]} — {package["license"] or ""}'])
        for path in sorted(documents):
            sections.extend([f"-- {path.relative_to(directory)} --",
                             path.read_text(encoding="utf-8", errors="replace").rstrip()])
        sections.append("")
    return "\n".join(sections) + "\n"


def write_checksum(path):
    with path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    checksum = path.with_suffix(path.suffix + ".sha256")
    checksum.write_text(f"{digest}  {path.name}\n", encoding="ascii")
    return checksum


def create_app(volume, executable, launcher, version, identifier, documents, notices_text):
    app = volume / f"{APP_NAME}.app"
    contents = app / "Contents"
    binaries = contents / "MacOS"
    binaries.mkdir(parents=True)
    daemon = binaries / PACKAGE
    shutil.copy2(executable, daemon)
    shutil.copy2(launcher, binaries / APP_NAME)
    resources = contents / "Resources"
    resources.mkdir()
    for filename, source in documents.items():
        shutil.copy2(source, resources / filename)
    icon_license = (BRAND_RESOURCES / "vendor" / "lucide" / "LICENSE").read_text(encoding="utf-8")
    (resources / "THIRD-PARTY-NOTICES.txt").write_text(
        "Lucide Static 0.468.0 — clipboard-check icon\n" + icon_license + "\n" + notices_text,
        encoding="utf-8",
    )

    iconset = volume.parent / f"{APP_NAME}.iconset"
    iconset.mkdir()
    icon = BRAND_RESOURCES / "rookieclip.png"
    for size in (16, 32, 128, 256, 512):
        for scale in (1, 2):
            pixels = str(size * scale)
            suffix = "@2x" if scale == 2 else ""
            run("sips", "-z", pixels, pixels, str(icon), "--out",
                str(iconset / f"icon_{size}x{size}{suffix}.png"))
    run("iconutil", "-c", "icns", str(iconset), "-o", str(resources / f"{APP_NAME}.icns"))
    bundle_version = version.split("+", 1)[0].split("-", 1)[0]
    with (contents / "Info.plist").open("wb") as stream:
        plistlib.dump({
            "CFBundleName": APP_NAME,
            "CFBundleDisplayName": APP_NAME,
            "CFBundleExecutable": APP_NAME,
            "CFBundleIdentifier": identifier,
            "CFBundleIconFile": f"{APP_NAME}.icns",
            "CFBundleInfoDictionaryVersion": "6.0",
            "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": bundle_version,
            "CFBundleVersion": bundle_version,
            "LSUIElement": True,
        }, stream)
    for code in (daemon, app):
        run("codesign", "--force", "--sign", "-", str(code))
    (volume / "Applications").symlink_to("/Applications")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=MAC_TARGETS, help="Rust target (defaults to rustc host)")
    parser.add_argument("--executable", type=Path, help="override the Cargo release binary path")
    parser.add_argument("--output-directory", type=Path, help="defaults to Cargo's dist directory")
    parser.add_argument("--installer", action="store_true", help="also build a drag-to-Applications DMG")
    parser.add_argument("--launcher", type=Path, help="override the Finder launcher binary path")
    parser.add_argument("--bundle-id", default=DEFAULT_BUNDLE_ID)
    args = parser.parse_args()
    target = args.target
    if target is None:
        target = dict(line.split(": ", 1) for line in run("rustc", "-vV").splitlines()[1:])["host"]
    if target not in MAC_TARGETS:
        parser.error(f"unsupported macOS target: {target}")
    if args.installer and not re.fullmatch(r"[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+", args.bundle_id):
        parser.error("bundle ID must be a reverse-DNS identifier")

    metadata = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1",
                              "--filter-platform", target))
    package = next(package for package in metadata["packages"]
                   if package["id"] in metadata["workspace_members"] and package["name"] == PACKAGE)
    version = package["version"]
    target_dir = Path(metadata["target_directory"])
    executable = (args.executable or target_dir / target / "release" / PACKAGE).resolve()
    output = (args.output_directory or target_dir / "dist").resolve()
    architecture = MAC_TARGETS[target]
    if not executable.is_file() or not executable.stat().st_mode & 0o111:
        parser.error(f"missing or non-executable release binary: {executable}")
    if run("lipo", "-archs", str(executable)) != architecture:
        parser.error(f"{executable} is not a {architecture} Mach-O executable")
    if run(str(executable), "--version") != f"{PACKAGE} {version}":
        parser.error(f"executable version does not match Cargo metadata ({version})")
    launcher = (args.launcher or executable.with_name(APP_NAME)).resolve()
    if args.installer:
        if not launcher.is_file() or not launcher.stat().st_mode & 0o111:
            parser.error(f"missing or non-executable app launcher: {launcher}")
        if run("lipo", "-archs", str(launcher)) != architecture:
            parser.error(f"{launcher} is not a {architecture} Mach-O executable")
        if run(str(launcher), "--version") != f"{APP_NAME} {version}":
            parser.error(f"launcher version does not match Cargo metadata ({version})")

    name = f"rookieclip-v{version}-macos-{architecture}"
    documents = {name: REPO / name for name in ("LICENSE", "README.md")}
    notes = REPO / "docs" / "releases" / f"v{version}.md"
    if notes.is_file():
        documents["RELEASE-NOTES.md"] = notes
    notices_text = notices(metadata, package["id"])
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".macos-", dir=output) as staging:
        staging = Path(staging)
        archive = staging / f"{name}.zip"
        with ZipFile(archive, "w", compression=ZIP_DEFLATED) as package_zip:
            package_zip.write(executable, PACKAGE)
            for filename, source in documents.items():
                package_zip.write(source, filename)
            package_zip.writestr("THIRD-PARTY-NOTICES.txt", notices_text)
        artifacts = [archive]
        if args.installer:
            volume = staging / "volume"
            volume.mkdir()
            create_app(volume, executable, launcher, version, args.bundle_id, documents, notices_text)
            disk_image = staging / f"{name}.dmg"
            run("hdiutil", "create", "-srcfolder", str(volume), "-volname", APP_NAME,
                "-format", "UDZO", str(disk_image))
            artifacts.append(disk_image)
        for artifact in artifacts:
            checksum = write_checksum(artifact)
            artifact.replace(output / artifact.name)
            checksum.replace(output / checksum.name)
    print(output / archive.name)


if __name__ == "__main__":
    main()
