#!/usr/bin/env python3
"""Package one architecture and sign its Sparkle preview feed."""

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import tomllib
import urllib.request
import xml.etree.ElementTree as XML

REPO = Path(__file__).resolve().parent.parent
SPARKLE_VERSION = "2.10.1"
SPARKLE_SHA256 = "1a856d2a9edb8e628de88121d7be04cf0e2167f8641650b78fca00b14244cf27"
NS = "http://www.andymatuschak.org/xml-namespaces/sparkle"
SEED_NAME = "ROOKIECLIP_MACOS_UPDATE_SEED"
TARGETS = {"aarch64-apple-darwin": "arm64", "x86_64-apple-darwin": "x86_64"}


def run(*command, input_text=None, env=None):
    result = subprocess.run(command, cwd=REPO, input=input_text, env=env,
                            text=True, stdout=subprocess.PIPE, check=True)
    return result.stdout.strip()


def sparkle_tools(work):
    archive = work / "Sparkle.tar.xz"
    url = ("https://github.com/sparkle-project/Sparkle/releases/download/"
           f"{SPARKLE_VERSION}/Sparkle-{SPARKLE_VERSION}.tar.xz")
    with urllib.request.urlopen(url, timeout=60) as response, archive.open("wb") as out:
        while block := response.read(256 * 1024):
            out.write(block)
    with archive.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != SPARKLE_SHA256:
            raise RuntimeError("Sparkle release checksum mismatch")
    run("/usr/bin/tar", "-xf", str(archive), "-C", str(work),
        "./Sparkle.framework", "./bin/sign_update", "./LICENSE")
    return work / "Sparkle.framework", work / "bin/sign_update"


def public_key(seed):
    return run("/usr/bin/xcrun", "swift", "-", input_text="""
import Foundation
import CryptoKit
let seed = Data(base64Encoded: ProcessInfo.processInfo.environment["ROOKIECLIP_MACOS_UPDATE_SEED"]!)!
let key = try Curve25519.Signing.PrivateKey(rawRepresentation: seed)
print(key.publicKey.rawRepresentation.base64EncodedString())
""", env=dict(os.environ, **{SEED_NAME: seed}))


def appcast(path, repository, version, build_number, bundle, signature):
    XML.register_namespace("sparkle", NS)
    rss = XML.Element("rss", version="2.0")
    channel = XML.SubElement(rss, "channel")
    XML.SubElement(channel, "title").text = "RookieClip macOS Preview"
    XML.SubElement(channel, "link").text = f"https://github.com/{repository}/releases"
    XML.SubElement(channel, "description").text = "RookieClip macOS pre-releases"
    entry = XML.SubElement(channel, "item")
    XML.SubElement(entry, "title").text = f"RookieClip {version}"
    XML.SubElement(entry, f"{{{NS}}}version").text = build_number
    XML.SubElement(entry, f"{{{NS}}}shortVersionString").text = version
    XML.SubElement(entry, f"{{{NS}}}minimumSystemVersion").text = "13.0"
    XML.SubElement(entry, "enclosure", {
        "url": f"https://github.com/{repository}/releases/download/v{version}/{bundle.name}",
        f"{{{NS}}}edSignature": signature,
        "length": str(bundle.stat().st_size),
        "type": "application/octet-stream",
    })
    XML.ElementTree(rss).write(path, encoding="utf-8", xml_declaration=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=TARGETS, required=True)
    parser.add_argument("--repository", required=True)
    args = parser.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", args.repository):
        parser.error("expected the GitHub repository as owner/name")
    version = tomllib.loads((REPO / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    beta = re.fullmatch(r"0\.1\.0-beta\.([1-9][0-9]*)", version)
    if not beta:
        parser.error("set an increasing build number for the next release series")
    build_number = beta.group(1)
    seed = os.environ.pop(SEED_NAME, "").strip()
    try:
        if len(base64.b64decode(seed, validate=True)) != 32:
            raise ValueError
    except ValueError:
        parser.error(f"{SEED_NAME} must provide the 32-byte Sparkle Ed25519 seed")

    architecture = TARGETS[args.target]
    feed_name = f"appcast-{architecture}.xml"
    feed_url = f"https://raw.githubusercontent.com/{args.repository}/macos-preview/{feed_name}"
    with tempfile.TemporaryDirectory(prefix="rookieclip-sparkle-release-") as temporary:
        framework, signer = sparkle_tools(Path(temporary))
        archive = Path(run(
            "python3", str(REPO / "scripts/package-macos.py"), "--target", args.target, "--installer",
            "--sparkle-framework", str(framework), "--update-feed-url", feed_url,
            "--update-public-key", public_key(seed), "--build-number", build_number,
            "--identity-host",
            env=dict(os.environ, **{SEED_NAME: seed}),
        ))
        bundle = archive.with_suffix(".app.zip")
        signature = run(str(signer), "--ed-key-file", "-", "-p", str(bundle), input_text=seed + "\n")
        run(str(signer), "--ed-key-file", "-", "--verify", str(bundle), signature, input_text=seed + "\n")
        feed = archive.with_name(feed_name)
        appcast(feed, args.repository, version, build_number, bundle, signature)
        run(str(signer), "--ed-key-file", "-", str(feed), input_text=seed + "\n")
        run(str(signer), "--ed-key-file", "-", "--verify", str(feed), input_text=seed + "\n")
        print(archive)


if __name__ == "__main__":
    main()
