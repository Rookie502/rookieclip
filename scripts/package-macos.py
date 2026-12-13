#!/usr/bin/env python3
"""Package a native RookieClip release binary and its distribution notices."""

import argparse
import base64
import binascii
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import tempfile
from typing import NamedTuple
from urllib.parse import urlsplit
from zipfile import ZIP_DEFLATED, ZipFile


REPO = Path(__file__).resolve().parent.parent
PACKAGE = "rookieclip-daemon"
MAC_TARGETS = {
    "aarch64-apple-darwin": "arm64",
}
LICENSE_NAME = re.compile(r"^(LICENSES?|LICENCE|COPYING|NOTICE)(?:[-_.].*)?$", re.I)
APP_NAME = "RookieClip"
DEFAULT_BUNDLE_ID = "io.github.rookie502.rookieclip"
PASTE_HOST_NAME = "RookieClip Paste Host"
PASTE_SOCKET = "rookieclip-paste-v1"
IDENTITY_HOST_NAME = "RookieClip Identity Host"
IDENTITY_BINARY = "rookieclip-identity-host"
IDENTITY_PROOF = "io.github.rookie502.rookieclip.identity-proof"
IDENTITY_DOMAIN = b"RookieClip macOS identity IPC v1\0"
IDENTITY_SEED = "ROOKIECLIP_MACOS_UPDATE_SEED"
BRAND_RESOURCES = REPO / "crates" / "daemon" / "resources"
PASTE_HOST_SOURCE = REPO / "crates/daemon/src/desktop/macos/paste_host.m"


class IdentityTemplate(NamedTuple):
    executable: Path
    architecture: str
    socket_name: str
    seed: str
    name: str = IDENTITY_HOST_NAME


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


def create_launcher(destination, executable, desktop, identifier, display_name, paste_name, seed=None, *, revision="2"):
    """Seal a fixed launcher. Only the initial DMG needs the desktop seed."""
    contents = destination / "Contents"
    binary = contents / "MacOS" / "rookieclip-launcher"
    binary.parent.mkdir(parents=True)
    shutil.copy2(executable, binary)
    resources = contents / "Resources"
    resources.mkdir()
    for name in (f"{APP_NAME}.icns", "THIRD-PARTY-NOTICES.txt", "LICENSE"):
        source = desktop / "Contents/Resources" / name
        if source.is_file():
            shutil.copy2(source, resources / name)
    if seed:
        run("ditto", str(seed), str(contents / "Helpers" / f"{display_name}.app"))
    (contents / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleIdentifier": f"{identifier}.launcher",
        "CFBundleDisplayName": display_name,
        "CFBundleName": display_name,
        "CFBundleExecutable": binary.name,
        "CFBundleIconFile": f"{APP_NAME}.icns",
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundlePackageType": "APPL",
        "CFBundleVersion": revision,
        "CFBundleShortVersionString": "1.0",
        "LSMinimumSystemVersion": "13.0",
        "LSUIElement": True,
        "RookieClipRuntime": display_name,
        "RookieClipDesktopBundleID": identifier,
        "RookieClipLauncher": True,
        "RookieClipPasteHost": paste_name,
    }))
    run("codesign", "--force", "--sign", "-", "--options", "runtime", str(destination))
    run("codesign", "--verify", "--deep", "--strict", str(destination))


def create_app(volume, executable, version, identifier, documents, notices_text, sparkle=None,
               *, app_name=APP_NAME, plist_overrides=None, identity=None, paste_arch=None, legacy_launcher=None):
    app = volume / f"{app_name}.app"
    contents = app / "Contents"
    binaries = contents / "MacOS"
    binaries.mkdir(parents=True)
    daemon = binaries / PACKAGE
    shutil.copy2(executable, daemon)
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
    update_settings = {}
    if sparkle:
        framework, feed_url, public_key, build_number = sparkle
        frameworks = contents / "Frameworks"
        frameworks.mkdir()
        bundled_framework = frameworks / "Sparkle.framework"
        run("ditto", str(framework), str(bundled_framework))
        shutil.copy2(framework.parent / "LICENSE", resources / "SPARKLE-LICENSE.txt")
        update_settings = {
            "CFBundleVersion": build_number,
            "SUFeedURL": feed_url,
            "SUPublicEDKey": public_key,
            "SUEnableAutomaticChecks": True,
            "SUAutomaticallyUpdate": True,
            "SUScheduledCheckInterval": 6 * 60 * 60,
            "SUVerifyUpdateBeforeExtraction": True,
            "SURequireSignedFeed": True,
            "SUSignedFeedFailureExpirationInterval": 0,
        }
    if paste_arch:
        update_settings.update(RookieClipRuntime=app_name, RookieClipDesktopBundleID=identifier)
        create_launcher(contents / "Helpers/RookieClip Launcher.app", legacy_launcher or executable,
                        app, identifier, app_name, plist_overrides["RookieClipPasteHost"],
                        revision="1" if legacy_launcher else "2")
    if identity:
        identity_id = f"{identifier}.identity-host"
        update_settings.update(identity_settings(identity.name, identity_id, identity.socket_name, public_key))
        template = create_identity_host(
            contents / "Helpers", identity.executable, app, identity_id,
            identity_settings(app_name, identifier, identity.socket_name, public_key),
            name=identity.name)
        attest_identity_bundle(identity.architecture, identity.seed, public_key, template, b"H")
    with (contents / "Info.plist").open("wb") as stream:
        plistlib.dump({
            "CFBundleName": app_name,
            "CFBundleDisplayName": app_name,
            "CFBundleExecutable": PACKAGE,
            "CFBundleIdentifier": identifier,
            "CFBundleIconFile": f"{APP_NAME}.icns",
            "CFBundleInfoDictionaryVersion": "6.0",
            "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": bundle_version,
            "CFBundleVersion": bundle_version,
            "LSUIElement": True,
            **update_settings,
            **(plist_overrides or {}),
        }, stream)
    if paste_arch:
        create_paste_host(contents / "Helpers", paste_arch, Path(plist_overrides["RookieClipPasteHost"]).stem,
                          f"{identifier}.paste-host", plist_overrides["RookieClipPasteSocket"],
                          app, identifier, embedded=True)
    run("codesign", "--force", "--sign", "-", str(daemon))
    flags = ()
    if identity:
        # Sparkle is loaded from the sealed bundle. Keep hardened runtime's
        # protections against executable changes and injected DYLD variables.
        entitlements = volume.parent / "desktop.entitlements"
        entitlements.write_bytes(plistlib.dumps({"com.apple.security.cs.disable-library-validation": True}))
        flags = ("--options", "runtime", "--entitlements", str(entitlements))
    run("codesign", "--force", "--sign", "-", *flags, str(app))
    if identity:
        attest_identity_bundle(identity.architecture, identity.seed, public_key, app, b"D")
    (volume / "Applications").symlink_to("/Applications")
    return app


def create_paste_host(volume, architecture, name, identifier, socket_name, desktop, desktop_id,
                      *, executable=None, embedded=False):
    app = volume / f"{name}.app"
    contents = app / "Contents"
    binaries = contents / "MacOS"
    binaries.mkdir(parents=True)
    binary = binaries / "rookieclip-paste-host"
    if executable is None:
        run("xcrun", "clang", "-arch", architecture, "-mmacosx-version-min=13.0",
            "-fobjc-arc", "-O2",
            "-framework", "AppKit", "-framework", "ApplicationServices", "-framework", "Carbon",
            "-framework", "Security", str(PASTE_HOST_SOURCE), "-o", str(binary))
    else:
        shutil.copy2(executable, binary)
    resources = contents / "Resources"
    resources.mkdir()
    shutil.copy2(REPO / "LICENSE", resources / "LICENSE")
    icon = desktop / "Contents/Resources" / f"{APP_NAME}.icns"
    shutil.copy2(icon, resources / icon.name)
    with (contents / "Info.plist").open("wb") as stream:
        plistlib.dump({
            "CFBundleName": name,
            "CFBundleDisplayName": name,
            "CFBundleExecutable": binary.name,
            "CFBundleIdentifier": identifier,
            "CFBundleIconFile": icon.name,
            "CFBundleInfoDictionaryVersion": "6.0",
            "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": "1.0",
            "CFBundleVersion": "1",
            "LSMinimumSystemVersion": "13.0",
            "LSUIElement": True,
            "RookieClipPasteSocket": socket_name,
            "RookieClipDesktopApp": desktop.name,
            "RookieClipDesktopBundleID": desktop_id,
            **({"RookieClipInstalledHelper": True} if embedded else {}),
        }, stream)
    run("codesign", "--force", "--sign", "-", str(app))
    run("codesign", "--verify", "--deep", "--strict", str(app))
    return app


def paste_client_settings(host_name, socket_name):
    return {
        "RookieClipPasteHost": f"{host_name}.app",
        "RookieClipPasteSocket": socket_name,
    }


def identity_settings(peer, identifier, socket_name, public_key):
    return {
        "RookieClipIdentityPeer": f"{peer}.app",
        "RookieClipIdentityPeerID": identifier,
        "RookieClipIdentitySocket": socket_name,
        "RookieClipIdentityPublicKey": base64.b64decode(public_key, validate=True).hex(),
    }


def create_identity_host(volume, executable, desktop, identifier, peer_settings, *, name=IDENTITY_HOST_NAME):
    app = volume / f"{name}.app"
    contents = app / "Contents"
    binary = contents / "MacOS" / IDENTITY_BINARY
    binary.parent.mkdir(parents=True)
    shutil.copy2(executable, binary)
    resources = contents / "Resources"
    resources.mkdir()
    shutil.copy2(REPO / "LICENSE", resources / "LICENSE")
    icon = next((desktop / "Contents/Resources").glob("*.icns"))
    shutil.copy2(icon, resources)
    (contents / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleName": name,
        "CFBundleDisplayName": name,
        "CFBundleExecutable": IDENTITY_BINARY,
        "CFBundleIdentifier": identifier,
        "CFBundleIconFile": icon.name,
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": "1.0",
        "CFBundleVersion": "1",
        "LSMinimumSystemVersion": "13.0",
        "LSUIElement": True,
        "RookieClipIdentityIsHost": True,
        **peer_settings,
    }))
    run("codesign", "--force", "--sign", "-", "--options", "runtime", str(app))
    return app


def attest_identity_bundle(architecture, seed, public_key, app, role):
    result = subprocess.run(
        ["codesign", "--display", "--arch", architecture, "--verbose=4", str(app)],
        check=True, text=True, stderr=subprocess.PIPE)
    match = re.search(r"^CDHash=([0-9a-f]{40})$", result.stderr, re.MULTILINE)
    if not match:
        raise RuntimeError(f"could not find the signed code hash for {app.name}")
    message = base64.b64encode(IDENTITY_DOMAIN + role + bytes.fromhex(match[1])).decode()
    swift = """
import Foundation
import CryptoKit
let env = ProcessInfo.processInfo.environment
let key = try Curve25519.Signing.PrivateKey(rawRepresentation: Data(base64Encoded: env["ROOKIECLIP_MACOS_UPDATE_SEED"]!)!)
guard key.publicKey.rawRepresentation.base64EncodedString() == env["RC_IDENTITY_PUBLIC_KEY"]! else { exit(1) }
print(try key.signature(for: Data(base64Encoded: env["RC_IDENTITY_MESSAGE"]!)!).base64EncodedString())
"""
    result = subprocess.run(
        ["xcrun", "swift", "-"], cwd=REPO, input=swift, text=True, check=True, stdout=subprocess.PIPE,
        env=dict(os.environ, **{IDENTITY_SEED: seed}, RC_IDENTITY_PUBLIC_KEY=public_key,
                 RC_IDENTITY_MESSAGE=message))
    proof = base64.b64decode(result.stdout.strip(), validate=True)
    if len(proof) != 64:
        raise RuntimeError(f"invalid identity proof for {app.name}")
    # ditto can drop attributes on the archive root. Attach the detached
    # signature to a regular file so it travels in the AppleDouble metadata.
    run("xattr", "-wx", IDENTITY_PROOF, proof.hex(), str(app / "Contents/Info.plist"))
    run("codesign", "--verify", "--deep", "--strict", str(app))


def identity_proof(app):
    return bytes.fromhex(run("xattr", "-px", IDENTITY_PROOF, str(app / "Contents/Info.plist")))


def verify_identity_archive(archive, app, helper_name, extracted):
    run("ditto", "-x", "-k", str(archive), str(extracted))
    nested = Path("Contents/Helpers") / f"{helper_name}.app"
    for location in (Path("."), nested):
        if identity_proof(extracted / app.name / location) != identity_proof(app / location):
            raise RuntimeError(f"identity proof did not survive packaging {location}")



def sparkle_settings(args, parser):
    values = (args.sparkle_framework, args.update_feed_url, args.update_public_key, args.build_number)
    if all(value is None for value in values):
        return None
    if not args.installer or not all(values):
        parser.error("Sparkle requires --installer, --sparkle-framework, --update-feed-url, "
                     "--update-public-key and --build-number")
    framework, feed_url, public_key, build_number = values
    framework = framework.resolve()
    if framework.name != "Sparkle.framework" or not (framework / "Sparkle").is_file():
        parser.error("--sparkle-framework must point to a Sparkle.framework bundle")
    if not (framework.parent / "LICENSE").is_file():
        parser.error("keep the Sparkle distribution LICENSE beside Sparkle.framework")
    with (framework / "Resources" / "Info.plist").open("rb") as stream:
        sparkle_version = plistlib.load(stream)["CFBundleShortVersionString"]
    version_parts = re.fullmatch(r"2\.(\d+)\.(\d+)", sparkle_version)
    if not version_parts or tuple(map(int, version_parts.groups())) < (9, 6):
        parser.error("use a stable Sparkle 2 release, version 2.9.6 or newer")
    feed = urlsplit(feed_url)
    if feed.scheme != "https" or not feed.hostname or feed.username or feed.password:
        parser.error("--update-feed-url must be an HTTPS URL without credentials")
    try:
        if len(base64.b64decode(public_key, validate=True)) != 32:
            raise ValueError("unexpected key length")
    except (binascii.Error, ValueError):
        parser.error("--update-public-key must be the base64-encoded Sparkle Ed25519 public key")
    if not re.fullmatch(r"[1-9][0-9]*", build_number):
        parser.error("--build-number must be a positive integer and increase with each release")
    return framework, feed_url, public_key, build_number


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=MAC_TARGETS, help="Rust target (defaults to rustc host)")
    parser.add_argument("--executable", type=Path, help="override the Cargo release binary path")
    parser.add_argument("--output-directory", type=Path, help="defaults to Cargo's dist directory")
    parser.add_argument("--installer", action="store_true", help="also build a drag-to-Applications DMG")
    parser.add_argument("--bundle-id", default=DEFAULT_BUNDLE_ID)
    parser.add_argument("--sparkle-framework", type=Path)
    parser.add_argument("--update-feed-url")
    parser.add_argument("--update-public-key")
    parser.add_argument("--build-number")
    parser.add_argument("--identity-host", action="store_true",
                        help="include the separately installed TLS identity host")
    args = parser.parse_args()
    target = args.target
    if target is None:
        target = dict(line.split(": ", 1) for line in run("rustc", "-vV").splitlines()[1:])["host"]
    if target not in MAC_TARGETS:
        parser.error(f"unsupported macOS target: {target}")
    if args.installer and not re.fullmatch(r"[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+", args.bundle_id):
        parser.error("bundle ID must be a reverse-DNS identifier")
    sparkle = sparkle_settings(args, parser)
    seed = os.environ.pop(IDENTITY_SEED, "")
    if args.identity_host and (not sparkle or not seed):
        parser.error(f"--identity-host requires a signed Sparkle build using {IDENTITY_SEED}")

    metadata = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1",
                              "--filter-platform", target))
    package = next(package for package in metadata["packages"]
                   if package["id"] in metadata["workspace_members"] and package["name"] == PACKAGE)
    version = package["version"]
    target_dir = Path(metadata["target_directory"])
    executable = (args.executable or target_dir / target / "release" / PACKAGE).resolve()
    output = (args.output_directory or target_dir / "dist").resolve()
    architecture = MAC_TARGETS[target]
    identity_executable = target_dir / target / "release" / IDENTITY_BINARY
    if args.identity_host and (not identity_executable.is_file() or
                               run("lipo", "-archs", str(identity_executable)) != architecture):
        parser.error(f"build {IDENTITY_BINARY} for {target} first")
    if not executable.is_file() or not executable.stat().st_mode & 0o111:
        parser.error(f"missing or non-executable release binary: {executable}")
    if run("lipo", "-archs", str(executable)) != architecture:
        parser.error(f"{executable} is not a {architecture} Mach-O executable")
    if run(str(executable), "--version") != f"{PACKAGE} {version}":
        parser.error(f"executable version does not match Cargo metadata ({version})")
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
            # Seal the helper template inside the desktop before signing it.
            socket_name = PASTE_SOCKET
            if args.bundle_id != DEFAULT_BUNDLE_ID:
                bundle_hash = hashlib.sha256(args.bundle_id.encode()).hexdigest()[:12]
                socket_name = f"rc-paste-{bundle_hash}"
            host_settings = paste_client_settings(PASTE_HOST_NAME, socket_name)
            identity = None
            if args.identity_host:
                bundle_hash = hashlib.sha256(args.bundle_id.encode()).hexdigest()[:12]
                identity = IdentityTemplate(identity_executable, architecture, f"rc-id-{bundle_hash}", seed)
            payload = staging / "payload"
            payload.mkdir()
            app = create_app(payload, executable, version, args.bundle_id, documents, notices_text,
                             sparkle, plist_overrides=host_settings, identity=identity,
                             paste_arch=architecture)
            create_launcher(volume / f"{APP_NAME}.app", executable, app, args.bundle_id, APP_NAME,
                            host_settings["RookieClipPasteHost"], seed=app)
            (volume / "Applications").symlink_to("/Applications")
            disk_image = staging / f"{name}.dmg"
            run("hdiutil", "create", "-srcfolder", str(volume), "-volname", APP_NAME,
                "-format", "UDZO", str(disk_image))
            artifacts.append(disk_image)
            if sparkle:
                update_archive = staging / f"{name}.app.zip"
                run("ditto", "-c", "-k", "--sequesterRsrc", "--keepParent",
                    str(app), str(update_archive))
                if identity:
                    verify_identity_archive(update_archive, app, identity.name, staging / "extracted")
                artifacts.append(update_archive)
        for artifact in artifacts:
            checksum = write_checksum(artifact)
            artifact.replace(output / artifact.name)
            checksum.replace(output / checksum.name)
    print(output / archive.name)


if __name__ == "__main__":
    main()
