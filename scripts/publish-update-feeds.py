#!/usr/bin/env python3
"""Verify a published release before advancing the Apple silicon Sparkle feed."""

import argparse
import base64
import hashlib
import json
from pathlib import Path
import plistlib
import re
import subprocess
import tempfile
import xml.etree.ElementTree as XML
import zipfile

NS = "http://www.andymatuschak.org/xml-namespaces/sparkle"
# Trust the key installed by beta.9, never a key supplied by the candidate.
PUBLIC_KEY = "6SEFyB+f8k4zyERLG9isysN6biTa8TEjCkdipNwDXIQ="
ARCHES = ("arm64",)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def verify_signature(message, signature):
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        key = bytes.fromhex("302a300506032b6570032100") + base64.b64decode(PUBLIC_KEY, validate=True)
        (work / "public.der").write_bytes(key)
        (work / "signature").write_bytes(base64.b64decode(signature, validate=True))
        (work / "message").write_bytes(message)
        subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                        "-inkey", "public.der", "-sigfile", "signature", "-in", "message"],
                       cwd=work, check=True, stdout=subprocess.DEVNULL)


def parse_feed(data):
    trailer = re.search(rb"<!-- sparkle-signatures:\s+edSignature: ([A-Za-z0-9+/=]+)\s+length: (\d+)\s+-->\s*$", data)
    require(trailer and int(trailer[2]) == trailer.start(), "Invalid Sparkle signature trailer")
    verify_signature(data[:trailer.start()], trailer[1])
    items = XML.fromstring(data).findall("channel/item")
    require(len(items) == 1, "Expected one signed update")
    return items[0]


def validate_mac(assets, repo, tag, arch, stable):
    name = f"appcast-{arch}.xml"
    data = (assets / name).read_bytes()
    item = parse_feed(data)
    build = item.findtext(f"{{{NS}}}version")
    require(build and build.isdecimal(), "Invalid Sparkle build")
    require(item.findtext(f"{{{NS}}}shortVersionString") == tag[1:], "Appcast version mismatch")
    package = assets / f"rookieclip-{tag}-macos-{arch}.app.zip"
    enclosure = item.find("enclosure")
    expected = f"https://github.com/{repo}/releases/download/{tag}/{package.name}"
    require(enclosure.get("url") == expected, "Unexpected download URL")
    require(int(enclosure.get("length")) == package.stat().st_size, "Unexpected archive length")
    verify_signature(package.read_bytes(), enclosure.attrib[f"{{{NS}}}edSignature"])
    with zipfile.ZipFile(package) as archive:
        info = plistlib.loads(archive.read("RookieClip.app/Contents/Info.plist"))
    url = (f"https://github.com/{repo}/releases/latest/download/{name}" if stable else
           f"https://raw.githubusercontent.com/{repo}/macos-preview/{name}")
    require(info["CFBundleVersion"] == build and info["SUPublicEDKey"] == PUBLIC_KEY
            and info["SUFeedURL"] == url and info["SURequireSignedFeed"], "Installed feed mismatch")
    return int(build), data


def validate_windows(assets, tag):
    manifest = json.loads((assets / "releases.win-preview.json").read_text(encoding="utf-8-sig"))
    full = []
    for entry in manifest["Assets"]:
        name = entry["FileName"]
        require(entry["PackageId"] == "RookieClip.Program" and
                re.fullmatch(r"RookieClip\.Program-[0-9A-Za-z.-]+\.nupkg", name), "Invalid Windows package")
        path = assets / name
        require(path.stat().st_size == entry["Size"], f"Wrong size for {name}")
        with path.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        require(digest == entry["SHA256"].lower(), f"Wrong digest for {name}")
        if entry["Type"].lower() == "full" and entry["Version"] == tag[1:]:
            full.append(name)
    require(len(full) == 1, "Missing or ambiguous target full package")


def verify_preserved_feed(assets, feeds, tag):
    data = (assets / "appcast-arm64.xml").read_bytes()
    item = parse_feed(data)
    previous = item.findtext(f"{{{NS}}}shortVersionString")
    require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", previous or "")
            and "-" not in tag and tuple(map(int, previous.split("."))) < tuple(map(int, tag[1:].split("."))),
            "Expected an earlier stable Mac version")
    require(data == (feeds / "appcast-arm64.xml").read_bytes(), "Mac feed must remain byte-identical")
    print(f"Verified Windows-only {tag}, preserving signed macOS {previous} feed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("release", type=Path)
    parser.add_argument("assets", type=Path)
    parser.add_argument("feeds", type=Path)
    parser.add_argument("--repository", required=True)
    args = parser.parse_args()
    release = json.loads(args.release.read_text())
    tag = release["tag_name"]
    require(not release["draft"] and release["published_at"], "Release is not published")
    require(re.fullmatch(r"v\d+\.\d+\.\d+(?:-(?:alpha|beta|rc)\.\d+)?", tag), "Unexpected release tag")
    stable = "-" not in tag
    require(stable != release["prerelease"], "Release type disagrees with version")
    validate_windows(args.assets, tag)
    if stable and not any(args.assets.glob("*.app.zip")):
        verify_preserved_feed(args.assets, args.feeds, tag)
        return
    build, data = validate_mac(args.assets, args.repository, tag, "arm64", stable)
    path = args.feeds / "appcast-arm64.xml"
    if path.exists():
        old = path.read_bytes()
        old_build = int(parse_feed(old).findtext(f"{{{NS}}}version"))
        require(build > old_build or old == data, "Refusing a stale or conflicting arm64 appcast")
    path.write_bytes(data)
    print(f"Verified {tag} Windows packages and signed macOS arm64 feed")


if __name__ == "__main__":
    main()
