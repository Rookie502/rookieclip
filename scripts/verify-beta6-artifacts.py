import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import sys
from zipfile import ZipFile

root = Path(sys.argv[1])
destination = root / "assets"
destination.mkdir(exist_ok=True)
tag = os.environ["RELEASE_TAG"]
mac_only = "--mac-only" in sys.argv[2:]

def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()

def check_pe(stream, arch=None):
    header = stream.read(64)
    assert header[:2] == b"MZ"
    stream.seek(struct.unpack_from("<I", header, 60)[0])
    signature, machine = struct.unpack("<4sH", stream.read(6))
    assert signature == b"PE\0\0" and (arch is None or machine == arch)

def stage(path):
    target = destination / path.name
    shutil.copy2(path, target)

for platform, cpu in [("windows-x64", None), ("macos-arm64", 0x100000C), ("macos-x86_64", 0x1000007)]:
    if mac_only and cpu is None:
        continue
    directory = root / f"rookieclip-{platform}-portable"
    archive = directory / f"rookieclip-{tag}-{platform}.zip"
    checksum = archive.with_suffix(".zip.sha256")
    expected = checksum.read_text().split()
    assert expected == [digest(archive), archive.name], archive
    with ZipFile(archive) as package:
        assert package.testzip() is None, archive
        assert {"LICENSE", "README.md", "RELEASE-NOTES.md", "THIRD-PARTY-NOTICES.txt"} <= set(package.namelist())
        assert tag.encode() in package.read("RELEASE-NOTES.md")
        if cpu is None:
            for name in ("rookieclip-daemon.exe", "RookieClip.exe"):
                with package.open(name) as executable:
                    check_pe(executable, 0x8664)
        else:
            with package.open("rookieclip-daemon") as executable:
                assert struct.unpack("<II", executable.read(8)) == (0xFEEDFACF, cpu)
            assert package.getinfo("rookieclip-daemon").external_attr >> 16 & 0o111
    stage(archive)
    stage(checksum)

for arch in ("arm64", "x86_64"):
    directory = root / f"rookieclip-macos-{arch}-installer"
    image = directory / f"rookieclip-{tag}-macos-{arch}.dmg"
    checksum = image.with_suffix(".dmg.sha256")
    assert checksum.read_text().split() == [digest(image), image.name], image
    with image.open("rb") as disk_image:
        disk_image.seek(-512, 2)
        assert disk_image.read(4) == b"koly", image
    stage(image)
    stage(checksum)

if mac_only:
    for artifact in sorted(destination.iterdir()):
        print(digest(artifact), artifact.name)
    sys.exit(0)

installer_dir = root / "rookieclip-windows-x64-installer"
installers = list(installer_dir.glob("*Setup.exe"))
assert len(installers) == 1, list(installer_dir.iterdir())
with installers[0].open("rb") as executable:
    check_pe(executable)
stage(installers[0])
feed = installer_dir / "releases.win-preview.json"
releases = json.loads(feed.read_text(encoding="utf-8-sig"))["Assets"]
assert releases and any(asset["Type"].lower() == "full" for asset in releases)
for asset in releases:
    name = asset["FileName"]
    assert name == Path(name).name and name.endswith(".nupkg"), name
    package = installer_dir / name
    assert digest(package) == asset["SHA256"].lower(), name
    assert package.stat().st_size == asset["Size"], name
    assert asset["Version"] == tag.removeprefix('v'), asset["Version"]
    assert asset["PackageId"] == "RookieClip.Program", asset["PackageId"]
    stage(package)
stage(feed)
for artifact in sorted(destination.iterdir()):
    print(digest(artifact), artifact.name)
