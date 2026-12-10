#!/usr/bin/env python3
"""Build and exercise three locally signed RookieClip bundles on a Mac."""

import argparse
import base64
from functools import partial
import hashlib
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import subprocess
import tempfile
import threading
import time
import tomllib
import urllib.request
import xml.etree.ElementTree as XML

REPO = Path(__file__).resolve().parent.parent
SPARKLE_VERSION = "2.10.1"
SPARKLE_URL = ("https://github.com/sparkle-project/Sparkle/releases/download/"
               f"{SPARKLE_VERSION}/Sparkle-{SPARKLE_VERSION}.tar.xz")
SPARKLE_SHA256 = "1a856d2a9edb8e628de88121d7be04cf0e2167f8641650b78fca00b14244cf27"
APP_NAME = "RookieClip Sparkle Trial"
BUNDLE_ID = "io.github.rookie502.rookieclip.sparkle-trial"
DATA_DIR = f"Library/Application Support/{APP_NAME}"
BUILDS = (1, 2, 3)
NAMESPACE = "http://www.andymatuschak.org/xml-namespaces/sparkle"
RESULTS = "permission-results.txt"

spec = importlib.util.spec_from_file_location("package_macos", REPO / "scripts/package-macos.py")
package = importlib.util.module_from_spec(spec)
spec.loader.exec_module(package)


def run(*command, cwd=None, capture=False, input_text=None, check=True, env=None):
    result = subprocess.run(command, cwd=cwd, check=check, text=True, input=input_text,
                            stdout=subprocess.PIPE if capture else None, env=env)
    return result.stdout.strip() if capture else result.returncode


def extract_sparkle(build_root):
    archive = REPO / "Sparkle.tar.xz"
    if not archive.is_file():
        archive = build_root / "Sparkle.tar.xz"
        with urllib.request.urlopen(SPARKLE_URL, timeout=60) as response, archive.open("wb") as out:
            shutil.copyfileobj(response, out)
    with archive.open("rb") as stream:
        checksum = hashlib.file_digest(stream, "sha256").hexdigest()
    if checksum != SPARKLE_SHA256:
        raise RuntimeError("Sparkle release checksum mismatch.")
    run("/usr/bin/tar", "-xf", str(archive), "-C", str(build_root),
        "./Sparkle.framework", "./bin/sign_update", "./LICENSE")
    return build_root / "Sparkle.framework", build_root / "bin/sign_update"


def trial_key(build_root):
    # Keep the seed in process memory and pass it on stdin to Sparkle's signing tool.
    key_source = '''
import Foundation
import CryptoKit
let key = Curve25519.Signing.PrivateKey()
print(key.publicKey.rawRepresentation.base64EncodedString())
print(key.rawRepresentation.base64EncodedString())
'''
    public, seed = run("/usr/bin/xcrun", "swift", "-", cwd=build_root,
                       capture=True, input_text=key_source).splitlines()
    for item in (public, seed):
        if len(base64.b64decode(item, validate=True)) != 32:
            raise RuntimeError("Failed to generate the trial signing key.")
    return public, seed


def replace_once(path, original, replacement):
    content = path.read_text(encoding="utf-8")
    if content.count(original) != 1:
        raise RuntimeError(f"Unexpected source layout in {path.name}.")
    path.write_text(content.replace(original, replacement), encoding="utf-8")


def select_version(source, previous, current):
    replace_once(source / "Cargo.toml", f'version = "{previous}"', f'version = "{current}"')
    for name in ("rookieclip-core", "rookieclip-daemon"):
        replace_once(source / "Cargo.lock", f'name = "{name}"\nversion = "{previous}"',
                     f'name = "{name}"\nversion = "{current}"')


def appcast(path, port, item=None):
    XML.register_namespace("sparkle", NAMESPACE)
    rss = XML.Element("rss", version="2.0")
    channel = XML.SubElement(rss, "channel")
    XML.SubElement(channel, "title").text = APP_NAME
    XML.SubElement(channel, "link").text = f"http://localhost:{port}/appcast.xml"
    XML.SubElement(channel, "description").text = "RookieClip local update trial"
    if item:
        number, archive, signature = item
        entry = XML.SubElement(channel, "item")
        XML.SubElement(entry, "title").text = f"{APP_NAME} {number}"
        XML.SubElement(entry, f"{{{NAMESPACE}}}version").text = str(number)
        XML.SubElement(entry, f"{{{NAMESPACE}}}shortVersionString").text = f"0.1.{number}"
        XML.SubElement(entry, "enclosure", {
            "url": f"http://localhost:{port}/{archive.name}",
            f"{{{NAMESPACE}}}edSignature": signature,
            "length": str(archive.stat().st_size),
            "type": "application/octet-stream",
        })
    XML.ElementTree(rss).write(path, encoding="utf-8", xml_declaration=True)


def prepare(output, port):
    if output.exists():
        raise RuntimeError(f"Choose a fresh output directory. This path exists: {output}")
    run("/usr/bin/xcrun", "--find", "clang", capture=True)
    architecture = platform.machine()
    target = next((key for key, value in package.MAC_TARGETS.items() if value == architecture), None)
    if target is None:
        raise RuntimeError(f"Unsupported Mac architecture: {architecture}")
    run("cargo", "--version")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".sparkle-trial-", dir=output.parent) as temporary:
        work = Path(temporary)
        products = work / "products"
        products.mkdir()
        feed = products / "feed"
        feed.mkdir()
        framework, signer = extract_sparkle(work)
        public, seed = trial_key(work)
        source = work / "source"
        source.mkdir()
        shutil.copytree(REPO / "crates", source / "crates")
        for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
            shutil.copy2(REPO / name, source / name)
        with (source / "Cargo.toml").open("rb") as stream:
            previous = tomllib.load(stream)["workspace"]["package"]["version"]
        replace_once(source / "crates/daemon/src/main.rs", '"Library/Application Support/RookieClip"',
                     json.dumps(DATA_DIR))
        environment = dict(os.environ, CARGO_TARGET_DIR=str(work / "cargo-target"))
        feed_url = f"http://localhost:{port}/appcast.xml"

        def sign(path, *options):
            return run(str(signer), "--ed-key-file", "-", *options, str(path),
                       capture=True, input_text=seed + "\n")

        seed_feed = products / "offer-1.xml"
        appcast(seed_feed, port)
        sign(seed_feed)
        sign(seed_feed, "--verify")
        hashes = set()
        documents = {name: REPO / name for name in ("LICENSE", "README.md")}
        for number in BUILDS:
            version = f"0.1.{number}"
            select_version(source, previous, version)
            previous = version
            print(f"正在构建 Mac 测试版 {number}/3 …", flush=True)
            run("cargo", "build", "--release", "--locked", "--target", target,
                "-p", "rookieclip-daemon", cwd=source, env=environment)
            executable = work / "cargo-target" / target / "release" / "rookieclip-daemon"
            if run(str(executable), "--version", capture=True) != f"rookieclip-daemon {version}":
                raise RuntimeError(f"Build {number} has an unexpected version.")
            hashes.add(hashlib.sha256(executable.read_bytes()).hexdigest())
            metadata = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1",
                                      "--filter-platform", target, cwd=source, env=environment, capture=True))
            daemon = next(item for item in metadata["packages"]
                          if item["id"] in metadata["workspace_members"] and item["name"] == package.PACKAGE)
            volume = work / f"build-{number}" / "volume"
            volume.mkdir(parents=True)
            app = package.create_app(
                volume, executable, version, BUNDLE_ID, documents, package.notices(metadata, daemon["id"]),
                (framework, feed_url, public, str(number)), app_name=APP_NAME,
                plist_overrides={"NSAppTransportSecurity": {"NSAllowsLocalNetworking": True}},
            )
            run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(app))
            archive = (products if number == 1 else feed) / f"RookieClip-Sparkle-Trial-{number}.app.zip"
            run("/usr/bin/ditto", "-c", "-k", "--keepParent", "--sequesterRsrc", str(app), str(archive))
            package.write_checksum(archive)
            if number > 1:
                signature = sign(archive, "-p")
                if len(base64.b64decode(signature, validate=True)) != 64:
                    raise RuntimeError("Invalid Sparkle archive signature.")
                run(str(signer), "--ed-key-file", "-", "--verify", str(archive), signature,
                    capture=True, input_text=seed + "\n")
                offer = products / f"offer-{number}.xml"
                appcast(offer, port, (number, archive, signature))
                sign(offer)
                sign(offer, "--verify")
        if len(hashes) != len(BUILDS):
            raise RuntimeError("The three test executables must have different identities.")
        (products / "trial.json").write_text(json.dumps({"port": port, "public_key": public}), encoding="utf-8")
        products.rename(output)
    print(f"三个 ad-hoc 测试包已生成。接下来运行 python3 scripts/test-macos-sparkle.py run --output \"{output}\"")


def installed_build(app, public):
    try:
        with (app / "Contents/Info.plist").open("rb") as stream:
            info = plistlib.load(stream)
    except FileNotFoundError:
        return None
    if info.get("CFBundleIdentifier") != BUNDLE_ID or info.get("SUPublicEDKey") != public:
        raise RuntimeError(f"这个位置已经有另一次测试的应用，请先移动它：{app}")
    return int(info["CFBundleVersion"])


def wait_for_build(app, public, expected):
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        if installed_build(app, public) == expected:
            # Sparkle installs first and then relaunches; wait for the new GUI process.
            if running(app):
                return
        time.sleep(0.4)
    raise RuntimeError("120 秒内没看到新版进程。检查测试窗口是否关闭，以及终端中的下载记录。")


def running(app):
    executable = str(app / "Contents/MacOS/rookieclip-daemon")
    expression = re.escape(executable).replace("\\ ", " ") + "( .*)?"
    return bool(run("/usr/bin/pgrep", "-fx", expression,
                    capture=True, check=False))


class FeedHandler(SimpleHTTPRequestHandler):
    def end_headers(self):
        self.send_header("Cache-Control", "no-store")
        super().end_headers()


def run_trial(output):
    config = json.loads((output / "trial.json").read_text(encoding="utf-8"))
    app = Path.home() / "Applications" / f"{APP_NAME}.app"
    existing = installed_build(app, config["public_key"])
    if existing is None and app.exists():
        raise RuntimeError(f"测试安装位置已经有文件：{app}")
    feed = output / "feed"
    server = ThreadingHTTPServer(("127.0.0.1", config["port"]),
                                 partial(FeedHandler, directory=str(feed)))
    if existing is None:
        app.parent.mkdir(exist_ok=True)
        run("/usr/bin/ditto", "-x", "-k", str(output / "RookieClip-Sparkle-Trial-1.app.zip"), str(app.parent))
        existing = 1
    with server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            for number in range(existing, BUILDS[-1] + 1):
                # Atomically publish one offer. Version 3 is unavailable until after version 2 is measured.
                staged = feed / ".appcast.tmp"
                shutil.copy2(output / f"offer-{number}.xml", staged)
                staged.replace(feed / "appcast.xml")
                if number > existing:
                    run("/usr/bin/defaults", "delete", BUNDLE_ID, "SULastCheckTime", check=False)
                # A visible panel would veto the idle switch we are trying to exercise.
                if not running(app):
                    run("/usr/bin/open", "-g", str(app), "--args", "--panel")
                wait_for_build(app, config["public_key"], number)
                print(f"已看到测试版 {number} 运行。用 TextEdit 复制一段测试文本，再按 Option+V 选中并回车。")
                if number == 1:
                    print("这是基线。若系统首次要求辅助功能授权，先授权测试版，再确认自动粘贴成功。")
                else:
                    print("这一步先直接试自动粘贴，先别重新授权。若无法粘贴，记录结果后再授权以便测试下一跳。")
                result = input("记录结果（例如：自动粘贴成功 / 重新授权后成功 / 失败但没有提示）：").strip()
                with (output / RESULTS).open("a", encoding="utf-8") as stream:
                    stream.write(f"构建 {number}: {result}\n")
                if number < BUILDS[-1]:
                    input("关闭测试版的窗口并从菜单栏退出测试版。确认退出后按回车开始下一跳。")
                    while running(app):
                        input("测试版仍在运行。请从菜单栏退出测试版，再按回车。")
            print(f"结果已写入 {output / RESULTS}")
        finally:
            server.shutdown()
            thread.join()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("prepare", "run"))
    parser.add_argument("--output", type=Path, default=REPO / "target/macos-sparkle-trial")
    parser.add_argument("--port", type=int, default=48779, help="loopback feed port used by prepare")
    args = parser.parse_args()
    if platform.system() != "Darwin":
        parser.error("This kit builds, signs, and exercises native apps on a Mac.")
    if not 1 <= args.port <= 65535:
        parser.error("--port must be between 1 and 65535.")
    output = args.output.expanduser().resolve()
    if args.action == "prepare":
        prepare(output, args.port)
    else:
        run_trial(output)


if __name__ == "__main__":
    main()
