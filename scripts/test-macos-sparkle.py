#!/usr/bin/env python3
"""Exercise macOS Sparkle upgrades, paste authorization, and optional TLS identity migration."""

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
import signal
import sqlite3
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
APP_NAME = "RookieClip Hosted Trial"
BUNDLE_ID = "io.github.rookie502.rookieclip.hosted-trial"
HOST_NAME = "RookieClip Paste Host Trial"
HOST_ID = "io.github.rookie502.rookieclip.paste-host-trial"
HOST_SOCKET = "rc-hosted-trial-v1"
HOST_BINARY = "rookieclip-paste-host"
HOST_ARCHIVE = "RookieClip-Paste-Host-Trial.app.zip"
IDENTITY_NAME = "RookieClip Identity Host Trial 2"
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


def trial_version(number):
    if len(BUILDS) == 4:
        return ("0.1.0-beta.9", "0.1.0-beta.13", "1.0.0-rc.2", "1.0.0", "1.0.1")[number - 1]
    return f"0.1.{number}"


def trial_build(number):
    if len(BUILDS) == 4:
        if number == 1:
            return "9"  # Existing preview apps used their beta serial.
        release_spec = importlib.util.spec_from_file_location(
            "release", REPO / "scripts/package-macos-release.py")
        release = importlib.util.module_from_spec(release_spec)
        release_spec.loader.exec_module(release)
        return release.sparkle_version(trial_version(number))
    return str(number)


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
        XML.SubElement(entry, f"{{{NAMESPACE}}}version").text = trial_build(number)
        XML.SubElement(entry, f"{{{NAMESPACE}}}shortVersionString").text = trial_version(number)
        XML.SubElement(entry, "enclosure", {
            "url": f"http://localhost:{port}/{archive.name}",
            f"{{{NAMESPACE}}}edSignature": signature,
            "length": str(archive.stat().st_size),
            "type": "application/octet-stream",
        })
    XML.ElementTree(rss).write(path, encoding="utf-8", xml_declaration=True)


def bundle_digest(app):
    digest = hashlib.sha256()
    for path in sorted(app.rglob("*")):
        if path.is_file():
            digest.update(str(path.relative_to(app)).encode())
            digest.update(b"\0")
            with path.open("rb") as stream:
                digest.update(hashlib.file_digest(stream, "sha256").digest())
    return digest.hexdigest()


def file_digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def trial_executables(work, target, architecture, identity, driver=None):
    prebuilt = REPO / "prebuilt" / architecture
    if driver is None and prebuilt.is_dir() and (not identity or (prebuilt / package.IDENTITY_BINARY).is_file()):
        expected = json.loads((prebuilt / "sha256.json").read_text(encoding="utf-8"))
        names = [HOST_BINARY, "notices.txt", *(f"rookieclip-daemon-{i}" for i in BUILDS)]
        if identity:
            names.append(package.IDENTITY_BINARY)
        for name in names:
            if file_digest(prebuilt / name) != expected[name]:
                raise RuntimeError(f"Prebuilt trial checksum mismatch: {name}")
        # Some ZIP extractors discard executable bits.
        for name in names:
            if name != "notices.txt":
                binary = prebuilt / name
                binary.chmod(binary.stat().st_mode | 0o100)
        notices = (prebuilt / "notices.txt").read_text(encoding="utf-8")
        print(f"使用已校验的 {architecture} 测试二进制。", flush=True)
        for i in BUILDS:
            yield i, prebuilt / f"rookieclip-daemon-{i}", notices, prebuilt / HOST_BINARY
        return

    run("cargo", "--version")
    source = work / "source"
    source.mkdir()
    shutil.copytree(REPO / "crates", source / "crates")
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
        shutil.copy2(REPO / name, source / name)
    with (source / "Cargo.toml").open("rb") as stream:
        previous = tomllib.load(stream)["workspace"]["package"]["version"]
    replace_once(source / "crates/daemon/src/main.rs", '"Library/Application Support/RookieClip"',
                 json.dumps(DATA_DIR))
    if driver:
        driver(source)
    environment = dict(os.environ, CARGO_TARGET_DIR=str(work / "cargo-target"))
    if identity:
        run("cargo", "build", "--release", "--locked", "--target", target, "-p", "rookieclip-core",
            "--features", "macos-identity-host", "--bin", package.IDENTITY_BINARY,
            cwd=source, env=environment)
    for number in BUILDS:
        version = trial_version(number)
        select_version(source, previous, version)
        previous = version
        print(f"正在构建 Mac 测试版 {number}/{len(BUILDS)} …", flush=True)
        run("cargo", "build", "--release", "--locked", "--target", target,
            "-p", "rookieclip-daemon", cwd=source, env=environment)
        executable = work / "cargo-target" / target / "release" / "rookieclip-daemon"
        metadata = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1",
                                  "--filter-platform", target, cwd=source, env=environment, capture=True))
        daemon = next(item for item in metadata["packages"]
                      if item["id"] in metadata["workspace_members"] and item["name"] == package.PACKAGE)
        yield number, executable, package.notices(metadata, daemon["id"]), None


def prepare(output, port, identity, driver=None, legacy_launcher=None):
    if output.exists():
        raise RuntimeError(f"Choose a fresh output directory. This path exists: {output}")
    run("/usr/bin/xcrun", "--find", "swift", capture=True)
    architecture = platform.machine()
    target = next((key for key, value in package.MAC_TARGETS.items() if value == architecture), None)
    if target is None:
        raise RuntimeError(f"Unsupported Mac architecture: {architecture}")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".sparkle-trial-", dir=output.parent) as temporary:
        work = Path(temporary)
        products = work / "products"
        products.mkdir()
        feed = products / "feed"
        feed.mkdir()
        framework, signer = extract_sparkle(work)
        public, seed = trial_key(work)
        feed_url = f"http://localhost:{port}/appcast.xml"

        def sign(path, *options):
            return run(str(signer), "--ed-key-file", "-", *options, str(path),
                       capture=True, input_text=seed + "\n")

        seed_feed = products / "offer-1.xml"
        appcast(seed_feed, port)
        sign(seed_feed)
        sign(seed_feed, "--verify")
        hashes = set()
        host_digest = None
        identity_digest = None
        documents = {name: REPO / name for name in ("LICENSE", "README.md")}
        for number, executable, notices_text, host_binary in trial_executables(work, target, architecture, identity, driver):
            version = trial_version(number)
            if run("/usr/bin/lipo", "-archs", str(executable), capture=True) != architecture:
                raise RuntimeError(f"Unexpected architecture for build {number}.")
            if host_binary is None and run(str(executable), "--version", capture=True) != f"rookieclip-daemon {version}":
                raise RuntimeError(f"Build {number} has an unexpected version.")
            hashes.add(file_digest(executable))
            volume = work / f"build-{number}" / "volume"
            volume.mkdir(parents=True)
            hosted_identity = identity and number > 1
            plist = {
                **package.paste_client_settings(HOST_NAME, HOST_SOCKET),
                "NSAppTransportSecurity": {"NSAllowsLocalNetworking": True},
            }
            template = None
            if hosted_identity:
                binary = (host_binary.parent / package.IDENTITY_BINARY if host_binary else
                          work / "cargo-target" / target / "release" / package.IDENTITY_BINARY)
                template = package.IdentityTemplate(binary, architecture, "rc-id-trial-v2", seed, IDENTITY_NAME)
            app = package.create_app(
                volume, executable, version, BUNDLE_ID, documents, notices_text,
                (framework, feed_url, public, trial_build(number)), app_name=APP_NAME,
                plist_overrides=plist, identity=template, paste_arch=architecture if hosted_identity else None,
                # CI starts with the original fixed entry and upgrades it on the next hop.
                legacy_launcher=legacy_launcher if number == 2 else None,
            )
            if hosted_identity and number == 2:
                identity_digest = bundle_digest(app / "Contents/Helpers" / f"{IDENTITY_NAME}.app")
            run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(app))
            archive = (products if number == 1 else feed) / f"RookieClip-Sparkle-Trial-{number}.app.zip"
            run("/usr/bin/ditto", "-c", "-k", "--keepParent", "--sequesterRsrc", str(app), str(archive))
            if hosted_identity:
                package.verify_identity_archive(archive, app, IDENTITY_NAME, volume.parent / "extracted")
            package.write_checksum(archive)
            if number == 1:
                host = package.create_paste_host(
                    volume, architecture, HOST_NAME, HOST_ID, HOST_SOCKET, app, BUNDLE_ID,
                    executable=host_binary,
                )
                host_digest = bundle_digest(host)
                initial_host = products / HOST_ARCHIVE
                run("/usr/bin/ditto", "-c", "-k", "--keepParent", "--sequesterRsrc",
                    str(host), str(initial_host))
                package.write_checksum(initial_host)
            else:
                signature = sign(archive, "-p")
                if len(base64.b64decode(signature, validate=True)) != 64:
                    raise RuntimeError("Invalid Sparkle archive signature.")
                run(str(signer), "--ed-key-file", "-", "--verify", str(archive), signature,
                    capture=True, input_text=seed + "\n")
                offer = products / f"offer-{number}.xml"
                appcast(offer, port, (number, archive, signature))
                sign(offer)
                sign(offer, "--verify")
        if identity:
            # Offer a separately signed trial that exits before the ready handshake.
            # The normal test ends at stable unless the tester opts into this offer.
            failed = work / "failure" / app.name
            failed.parent.mkdir()
            run("/usr/bin/ditto", str(app), str(failed))
            info_path = failed / "Contents/Info.plist"
            info = plistlib.loads(info_path.read_bytes())
            info.update(CFBundleVersion=trial_build(5), CFBundleShortVersionString=trial_version(5))
            info_path.write_bytes(plistlib.dumps(info))
            run("/usr/bin/xcrun", "clang", "-arch", architecture, "-x", "c", "-",
                "-o", str(failed / "Contents/MacOS" / package.PACKAGE),
                input_text="int main(void) { return 17; }")
            run("/usr/bin/codesign", "--force", "--sign", "-", str(failed))
            run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(failed))
            archive = feed / "RookieClip-Rollback-Trial.app.zip"
            run("/usr/bin/ditto", "-c", "-k", "--keepParent", "--sequesterRsrc",
                str(failed), str(archive))
            signature = sign(archive, "-p")
            run(str(signer), "--ed-key-file", "-", "--verify", str(archive), signature,
                capture=True, input_text=seed + "\n")
            offer = products / "offer-failure.xml"
            appcast(offer, port, (5, archive, signature))
            sign(offer)
            sign(offer, "--verify")
        if len(hashes) != len(BUILDS):
            raise RuntimeError("The test executables must have different identities.")
        (products / "trial.json").write_text(
            json.dumps({"port": port, "public_key": public, "host_digest": host_digest,
                        "identity_digest": identity_digest}),
            encoding="utf-8",
        )
        products.rename(output)
    option = " --identity" if identity else ""
    print(f"测试包已生成。运行 python3 scripts/test-macos-sparkle.py run{option} --output \"{output}\"")


def installed_build(app, public):
    try:
        with (app / "Contents/Info.plist").open("rb") as stream:
            info = plistlib.load(stream)
    except FileNotFoundError:
        return None
    if info.get("CFBundleIdentifier") != BUNDLE_ID or info.get("SUPublicEDKey") != public:
        raise RuntimeError(f"这个位置已经有另一次测试的应用，请先移动它：{app}")
    for number in BUILDS:
        if info["CFBundleVersion"] == trial_build(number):
            return number
    raise RuntimeError(f"安装版本和测试包不匹配：{app}")


def paired_identity():
    database = Path.home() / DATA_DIR / "history.sqlite3"
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
        identity = connection.execute("SELECT certificate FROM transport_identity WHERE id = 1").fetchone()
        peers = connection.execute("SELECT * FROM paired_peers ORDER BY node_id").fetchall()
    if not identity or not peers:
        raise RuntimeError("先在试验版上完成一次真实设备配对，再记录基线。")
    return {
        "certificate": hashlib.sha256(identity[0]).hexdigest(),
        "pairing": hashlib.sha256(repr(peers).encode()).hexdigest(),
    }


def check_trial_identity(output, app, identity, expected_digest):
    baseline = json.loads((output / "legacy-identity.json").read_text(encoding="utf-8"))
    if paired_identity() != baseline:
        raise RuntimeError("原证书或已配对设备记录发生了变化。")
    if bundle_digest(identity) != expected_digest:
        raise RuntimeError("固定身份助手的文件摘要发生了变化。")
    executable = app / "Contents/MacOS" / package.PACKAGE
    run(str(executable), "--check-sync-identity")
    pid = app_pid(identity, package.IDENTITY_BINARY)
    if pid is None:
        raise RuntimeError("没有看到固定身份助手。")
    return pid


def wait_for_build(app, public, expected):
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        if installed_build(app, public) == expected:
            # Sparkle installs first and then relaunches; wait for the new GUI process.
            if running(app):
                return
        time.sleep(0.4)
    raise RuntimeError("120 秒内没看到新版进程。检查测试窗口是否关闭，以及终端中的下载记录。")


def app_pid(app, binary="rookieclip-daemon"):
    executable = str(app / "Contents/MacOS" / binary)
    expression = re.escape(executable).replace("\\ ", " ") + "( .*)?"
    matches = run("/usr/bin/pgrep", "-fx", expression, capture=True, check=False).splitlines()
    if len(matches) > 1:
        raise RuntimeError(f"测试程序同时运行了多个进程：{app}")
    return int(matches[0]) if matches else None


def running(app):
    return app_pid(app) is not None


def ensure_host(host):
    if app_pid(host, HOST_BINARY) is None:
        run("/usr/bin/open", "-g", str(host), "--args", "--paste-only")
    for _ in range(40):
        pid = app_pid(host, HOST_BINARY)
        if pid:
            return pid
        time.sleep(0.25)
    raise RuntimeError(f"没有看到固定母程序启动：{host}")


def restart_host(host, previous_pid):
    if app_pid(host, HOST_BINARY) != previous_pid:
        raise RuntimeError("重启前母程序进程已变化。")
    os.kill(previous_pid, signal.SIGTERM)
    for _ in range(40):
        if app_pid(host, HOST_BINARY) is None:
            return ensure_host(host)
        time.sleep(0.25)
    raise RuntimeError("固定母程序未退出。")


def add_result(output, label, result):
    with (output / RESULTS).open("a", encoding="utf-8") as stream:
        stream.write(f"{label}: {result}\n")


class FeedHandler(SimpleHTTPRequestHandler):
    def end_headers(self):
        self.send_header("Cache-Control", "no-store")
        super().end_headers()


def probe_handoff(output, runtime, app, child):
    """Only credit a write while the old desktop is gone and the new one has not started."""
    pending = runtime / "pending.plist"
    deadline = time.monotonic() + 150
    marker = f"RookieClip-handoff-{os.urandom(12).hex()}"
    while time.monotonic() < deadline:
        if pending.is_file():
            try:
                os.kill(child, 0)
            except ProcessLookupError:
                if app_pid(app) or not pending.is_file():
                    break
                run("/usr/bin/pbcopy", input_text=marker)
                if app_pid(app) or not pending.is_file():
                    break
                add_result(output, "旧桌面已退出，新桌面尚未启动，已复制", marker)
                database = Path.home() / DATA_DIR / "history.sqlite3"
                with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as db:
                    for _ in range(100):
                        if db.execute("SELECT 1 FROM clips WHERE text = ?", (marker,)).fetchone():
                            add_result(output, "切换期间复制", "历史已收录")
                            return
                        time.sleep(0.05)
                add_result(output, "切换期间复制", "失败，5 秒内未在历史中找到标记")
                return
        else:
            try:
                os.kill(child, 0)
            except ProcessLookupError:
                if not pending.is_file():
                    break
        time.sleep(0.02)
    add_result(output, "切换期间复制", "未命中，不能判定")


def verify_recovery(output, runtime, app, launcher, original):
    deadline = time.monotonic() + 15
    while True:
        pid = app_pid(app)
        if not pid or (app_pid(launcher, "rookieclip-launcher"), bundle_digest(launcher)) != original:
            raise RuntimeError("恢复后的桌面或固定入口提前退出。")
        if (runtime / "ready.plist").is_file():
            ready = plistlib.loads((runtime / "ready.plist").read_bytes())
            if ready == {"host": original[0], "desktop": pid, "build": trial_build(4)}:
                break
        if time.monotonic() >= deadline:
            raise RuntimeError("恢复后的桌面未报告就绪。")
        time.sleep(0.25)
    for _ in range(40):
        time.sleep(0.5)
        if app_pid(app) != pid or app_pid(launcher, "rookieclip-launcher") != original[0]:
            raise RuntimeError("回退后 20 秒内进程退出或重启，请保留崩溃报告。")
    add_result(output, "回退就绪并稳定运行 20 秒", f"PID {pid}")


def run_trial(output, test_identity):
    if os.environ.get("ROOKIECLIP_DB_PATH"):
        raise RuntimeError("测试需使用独立的默认试验库。请先取消 ROOKIECLIP_DB_PATH 覆盖。")
    config = json.loads((output / "trial.json").read_text(encoding="utf-8"))
    app = Path.home() / "Applications" / f"{APP_NAME}.app"
    launcher = app
    runtime = Path.home() / DATA_DIR / "Desktop"
    migrated = test_identity and (runtime / app.name).exists()
    if migrated:
        app = runtime / app.name
    host = app.parent / f"{HOST_NAME}.app"
    identity = Path.home() / DATA_DIR / "Helpers" / f"{IDENTITY_NAME}.app"
    identity_digest = config.get("identity_digest")
    if bool(identity_digest) != test_identity:
        raise RuntimeError("prepare 和 run 必须使用相同的 --identity 选项。")
    existing = installed_build(app, config["public_key"])
    if existing is None and app.exists():
        raise RuntimeError(f"测试安装位置已经有文件：{app}")
    expected_digest = config["host_digest"]
    if host.exists() and bundle_digest(host) != expected_digest:
        raise RuntimeError(f"这个位置已有不同的母程序，请先移动它：{host}")
    feed = output / "feed"
    server = ThreadingHTTPServer(("127.0.0.1", config["port"]),
                                 partial(FeedHandler, directory=str(feed)))
    if existing is None:
        app.parent.mkdir(exist_ok=True)
        run("/usr/bin/ditto", "-x", "-k", str(output / "RookieClip-Sparkle-Trial-1.app.zip"), str(app.parent))
        existing = 1
    if not host.exists():
        run("/usr/bin/ditto", "-x", "-k", str(output / HOST_ARCHIVE), str(host.parent))
    if test_identity and identity.exists() and bundle_digest(identity) != identity_digest:
        raise RuntimeError(f"这个位置已有不同的身份助手，请先移动它：{identity}")
    if bundle_digest(host) != expected_digest:
        server.server_close()
        raise RuntimeError(f"这个位置已有不同的母程序，请先移动它：{host}")
    baseline_host = ensure_host(host)
    identity_pid = None
    launcher_identity = None
    add_result(output, "固定母程序摘要", expected_digest)
    with server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            for number in range(existing, BUILDS[-1] + 1):
                probe = test_identity and number == 4 and number > existing and input(
                    "输入 y 在本次切换时自动覆盖系统剪贴板并核对历史，直接回车跳过：").strip().lower() == "y"
                # Atomically publish one offer. Version 3 is unavailable until after version 2 is measured.
                staged = feed / ".appcast.tmp"
                shutil.copy2(output / f"offer-{number}.xml", staged)
                staged.replace(feed / "appcast.xml")
                if number > existing and not test_identity:
                    run("/usr/bin/defaults", "delete", BUNDLE_ID, "SULastCheckTime", check=False)
                if not running(app):
                    run("/usr/bin/open", "-g", str(launcher), "--args", "--panel")
                if number > existing and test_identity:
                    print(f"下一跳：{trial_version(number-1)} → {trial_version(number)}。")
                    if number == 3:
                        print("切换时按 ⌥V，观察提示是否抢焦点、面板是否自动打开。")
                    if probe:
                        print("现在点「检查更新」并关闭窗口。请勿复制，脚本会自动检测切换。", flush=True)
                        probe_handoff(output, runtime, app, child)
                    else:
                        input("在测试版「关于」点「检查更新」，确认下载开始后关闭窗口，按回车等待自动切换。")
                if test_identity and number >= 2:
                    app = runtime / launcher.name
                    host = runtime / f"{HOST_NAME}.app"
                wait_for_build(app, config["public_key"], number)
                if test_identity and number >= 2:
                    fixed = (app_pid(launcher, "rookieclip-launcher"), bundle_digest(launcher))
                    if not fixed[0] or (launcher_identity and launcher_identity != fixed):
                        raise RuntimeError("固定入口 PID 或摘要与上次检查不符。")
                    launcher_identity = fixed
                    if number == 2:
                        if (launcher.parent / host.name).exists() or not host.exists():
                            raise RuntimeError("旧粘贴助手迁移未完成。")
                        baseline_host = ensure_host(host)
                    add_result(output, f"固定入口 {number}", f"PID {fixed[0]}，摘要 {fixed[1]}")
                if bundle_digest(host) != expected_digest or app_pid(host, HOST_BINARY) != baseline_host:
                    raise RuntimeError("子程序升级期间，已授权的母程序内容或进程发生了变化。")
                if test_identity:
                    actual = run(str(app / "Contents/MacOS" / package.PACKAGE), "--version", capture=True)
                    if actual != f"rookieclip-daemon {trial_version(number)}":
                        raise RuntimeError(f"实际桌面版本与更新清单不符：{actual}")
                    add_result(output, "实际版本", actual)
                child = app_pid(app)
                print(f"已看到子程序 {number}（PID {child}），母程序仍为 PID {baseline_host}。")
                print("用 TextEdit 复制一段测试文本，再按 Option+V 选中并回车。")
                if number == 1:
                    print(f"这是基线。首次提示时，只给 {HOST_NAME} 授予辅助功能权限。")
                    print("刚授权仍不能粘贴时，可输入 r 重启这份母程序，再验证基线。")
                else:
                    print("先直接试自动粘贴，遇到权限提示时先记录，保留本轮授权状态。")
                result = input("记录本地粘贴结果（若用 UU 请单列远控结果，未测写未测）：").strip()
                if number == 1 and result.lower() == "r":
                    baseline_host = restart_host(host, baseline_host)
                    result = input("母程序已重启，再试一次粘贴并记录基线：").strip()
                add_result(output, f"子程序 {number}（PID {child}，母程序 PID {baseline_host}）", result)
                if test_identity and number == 1:
                    input("请用本测试版与另一台测试设备配对并打开同步，验证双向复制后按回车。")
                    baseline = paired_identity()
                    (output / "legacy-identity.json").write_text(json.dumps(baseline), encoding="utf-8")
                elif test_identity:
                    if number == 2:
                        print(f"这是迁移版。在同步页点「授权同步」，给 {IDENTITY_NAME} 选择「始终允许」。")
                    label = input("验证已有设备双向同步，记录钥匙串弹窗次数、同步及切换结果：").strip()
                    pid = check_trial_identity(output, app, identity, identity_digest)
                    if identity_pid is not None and pid != identity_pid:
                        raise RuntimeError("只升级子程序时，固定身份助手的 PID 发生了变化。")
                    identity_pid = pid
                    add_result(output, f"同步检查 {number}（身份助手 PID {pid}）", label)
                if number < BUILDS[-1] and not test_identity:
                    input("关闭测试版的窗口并从菜单栏退出测试版。确认退出后按回车开始下一跳。")
                    while running(app):
                        input("测试版仍在运行。请从菜单栏退出测试版，再按回车。")
            child = app_pid(app)
            input("升级已完成，按回车重启同一份粘贴助手并保留当前子程序。")
            restarted = restart_host(host, baseline_host)
            if restarted == baseline_host or app_pid(app) != child or bundle_digest(host) != expected_digest:
                raise RuntimeError("重启验证未观察到预期的母程序 PID 变化和子程序保持运行。")
            print(f"母程序已从 PID {baseline_host} 重启为 {restarted}，子程序仍为 PID {child}。")
            print("回到 TextEdit，用一条新文本直接测试自动粘贴。遇到授权提示时先记录。")
            result = input("记录重启母程序后的结果：").strip()
            add_result(output, f"重启母程序（PID {baseline_host} → {restarted}）", result)
            if test_identity:
                input("按回车只重启固定身份助手。")
                os.kill(identity_pid, signal.SIGTERM)
                for _ in range(40):
                    if app_pid(identity, package.IDENTITY_BINARY) is None:
                        break
                    time.sleep(0.25)
                latest = check_trial_identity(output, app, identity, identity_digest)
                if latest == identity_pid or app_pid(app) != child:
                    raise RuntimeError("重启身份助手时未观察到预期的 PID 变化。")
                result = input("验证原配对设备的双向同步，记录是否出现钥匙串提示：").strip()
                add_result(output, f"重启身份助手（PID {identity_pid} → {latest}）", result)
                if input("输入 y 验证故障版自动回退，直接回车结束：").strip().lower() == "y":
                    rejected = runtime / "rejected"
                    if rejected.exists() and rejected.read_text() == trial_build(5):
                        raise RuntimeError("此测试库已经验证过该故障版本，已保留拒绝记录。")
                    staged = feed / ".failure.tmp"
                    shutil.copy2(output / "offer-failure.xml", staged)
                    staged.replace(feed / "appcast.xml")
                    input("在测试版「关于」点「检查更新」，关窗后按回车。约一分钟后应恢复 1.0.0。")
                    deadline = time.monotonic() + 150
                    while time.monotonic() < deadline:
                        if (rejected.exists() and rejected.read_text() == trial_build(5)
                                and not (runtime / "pending.plist").exists()
                                and installed_build(app, config["public_key"]) == 4
                                and running(app) and app_pid(app) != child):
                            break
                        time.sleep(0.5)
                    else:
                        raise RuntimeError("故障版未在时限内恢复到正式版。请保留测试目录和日志。")
                    if (app_pid(launcher, "rookieclip-launcher"), bundle_digest(launcher)) != launcher_identity:
                        raise RuntimeError("回退过程中固定入口发生了变化。")
                    print("正在检查恢复后的进程是否持续运行 20 秒。")
                    verify_recovery(output, runtime, app, launcher, launcher_identity)
                    check_trial_identity(output, app, identity, identity_digest)
                    result = input("已恢复 1.0.0。请复测快捷键、自动粘贴和双向同步后记录结果：").strip()
                    add_result(output, "1.0.1 故障版自动回退至 1.0.0", result)
            print(f"结果已写入 {output / RESULTS}")
        finally:
            server.shutdown()
            thread.join()


def configure_identity():
    global APP_NAME, BUNDLE_ID, HOST_NAME, HOST_ID, HOST_SOCKET, DATA_DIR, BUILDS
    APP_NAME = "RookieClip Identity Trial 2"
    BUNDLE_ID = "io.github.rookie502.rookieclip.identity-trial-2"
    HOST_NAME = "RookieClip Paste Host Identity Trial 2"
    HOST_ID = f"{BUNDLE_ID}.paste-host"
    HOST_SOCKET = "rc-paste-id-trial-2"
    DATA_DIR = f"Library/Application Support/{APP_NAME}"
    BUILDS = (1, 2, 3, 4)



def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("prepare", "run"))
    parser.add_argument("--output", type=Path)
    parser.add_argument("--identity", action="store_true", help="also exercise TLS identity migration")
    parser.add_argument("--port", type=int, default=48779, help="loopback feed port used by prepare")
    args = parser.parse_args()
    if platform.system() != "Darwin":
        parser.error("This kit builds, signs, and exercises native apps on a Mac.")
    if not 1 <= args.port <= 65535:
        parser.error("--port must be between 1 and 65535.")
    default = "macos-hosted-sparkle-trial"
    if args.identity:
        configure_identity()
        default = "macos-identity-sparkle-trial"
    output = (args.output or REPO / "target" / default).expanduser().resolve()
    if args.action == "prepare":
        prepare(output, args.port, args.identity)
    else:
        run_trial(output, args.identity)


if __name__ == "__main__":
    main()
