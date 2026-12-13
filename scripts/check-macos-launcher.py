#!/usr/bin/env python3
"""Exercise the packaged macOS launcher in a disposable CI login session."""

import hashlib
import os
from pathlib import Path
import plistlib
import signal
import subprocess
import sys
import time


def run(*args):
    subprocess.run(args, check=True, timeout=30)


def read_plist(path):
    with path.open("rb") as stream:
        return plistlib.load(stream)


def wait_for(check, timeout=40):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(0.25)
    raise TimeoutError("Timed out waiting for the macOS launcher")


def matches(pid, executable):
    cmd = subprocess.run(["/bin/ps", "-p", str(pid), "-o", "command="],
                         capture_output=True, text=True, timeout=5).stdout.strip()
    return cmd == str(executable) or cmd.startswith(str(executable) + " ")


def main():
    if sys.platform != "darwin" or os.getenv("GITHUB_ACTIONS") != "true":
        raise RuntimeError("Run only in a disposable macOS Actions session")
    launcher = Path(sys.argv[1]).resolve()
    support = Path.home() / "Library/Application Support/RookieClip"
    runtime = support / "Desktop"
    if runtime.exists() or (support / "history.sqlite3").exists():
        raise RuntimeError("An existing installation would interfere with this test")
    child = runtime / "RookieClip.app"
    executable = child / "Contents/MacOS/rookieclip-daemon"
    entry = launcher / "Contents/MacOS/rookieclip-launcher"
    ready = runtime / "ready.plist"
    marker = runtime / "pending.plist"
    build = read_plist(launcher / "Contents/Helpers/RookieClip.app/Contents/Info.plist")["CFBundleVersion"]
    original = hashlib.sha256(entry.read_bytes()).digest()

    def healthy():
        if not ready.exists():
            return None
        data = read_plist(ready)
        return (data["build"] == build and matches(data["host"], entry)
                and matches(data["desktop"], executable) and data)

    def stop():
        if ready.exists():
            data = read_plist(ready)
            # Stop the supervisor first. Killing just the child now exercises recovery.
            if matches(data["host"], entry):
                os.kill(data["host"], signal.SIGTERM)
                wait_for(lambda: not matches(data["host"], entry), timeout=12)
            if matches(data["desktop"], executable):
                os.kill(data["desktop"], signal.SIGTERM)
                wait_for(lambda: not matches(data["desktop"], executable), timeout=12)

    try:
        run("/usr/bin/open", "-g", "-n", str(launcher), "--args", "--panel")
        state = wait_for(healthy)
        installed_paste = support / "Helpers/RookieClip Paste Host.app"
        wait_for(lambda: installed_paste.is_dir())
        run("codesign", "--verify", "--deep", "--strict", str(installed_paste))
        run("codesign", "--verify", "--deep", "--strict", str(child))
        print(f"Fixed launcher and desktop ready at build {build}", flush=True)
        stop()
        # Model a completed exchange followed by a crash before the first
        # successful handshake. The signed rollback copy must win over the seed.
        previous = runtime / "Previous.app"
        child.rename(previous)
        child.mkdir()
        marker.write_bytes(plistlib.dumps({"from": build, "to": "failed-trial"}))
        run("/usr/bin/open", "-g", "-n", str(launcher), "--args", "--panel")
        recovered = wait_for(healthy)
        assert recovered["desktop"] != state["desktop"]
        assert not marker.exists()
        assert hashlib.sha256(entry.read_bytes()).digest() == original
        run("codesign", "--verify", "--deep", "--strict", str(child))
        print("Recovered the desktop after an interrupted installation", flush=True)
    finally:
        stop()


if __name__ == "__main__":
    main()
