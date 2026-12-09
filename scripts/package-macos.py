#!/usr/bin/env python3
"""Package a native RookieClip release binary and its distribution notices."""

import argparse
import hashlib
import json
from pathlib import Path
import re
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=MAC_TARGETS, help="Rust target (defaults to rustc host)")
    parser.add_argument("--executable", type=Path, help="override the Cargo release binary path")
    parser.add_argument("--output-directory", type=Path, help="defaults to Cargo's dist directory")
    args = parser.parse_args()
    target = args.target
    if target is None:
        target = dict(line.split(": ", 1) for line in run("rustc", "-vV").splitlines()[1:])["host"]
    if target not in MAC_TARGETS:
        parser.error(f"unsupported macOS target: {target}")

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

    archive_name = f"rookieclip-v{version}-macos-{architecture}.zip"
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".macos-", dir=output) as staging:
        archive = Path(staging) / archive_name
        checksum = archive.with_suffix(".zip.sha256")
        with ZipFile(archive, "w", compression=ZIP_DEFLATED) as package_zip:
            package_zip.write(executable, PACKAGE)
            for document in ("LICENSE", "README.md"):
                package_zip.write(REPO / document, document)
            notes = REPO / "docs" / "releases" / f"v{version}.md"
            if notes.is_file():
                package_zip.write(notes, "RELEASE-NOTES.md")
            package_zip.writestr("THIRD-PARTY-NOTICES.txt", notices(metadata, package["id"]))
        with archive.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        checksum.write_text(f"{digest}  {archive_name}\n", encoding="ascii")
        archive.replace(output / archive.name)
        checksum.replace(output / checksum.name)
    print(output / archive_name)


if __name__ == "__main__":
    main()
