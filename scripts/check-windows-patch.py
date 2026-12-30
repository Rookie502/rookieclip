"""Apply the generated Velopack delta on a disposable Windows runner."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import zipfile
from contextlib import closing

import prerelease as release


def exercise(work, previous, version):
    updates = Path("target/updates").resolve()
    root = work / "desktop"
    current = root / "current"
    packages = root / "packages"
    current.mkdir(parents=True)
    packages.mkdir()
    (root / ".portable").touch()
    (root / ".rookieclip-managed").touch()
    base = updates / f"{release.PACKAGE}-{previous}-win-preview-full.nupkg"
    target = updates / f"{release.PACKAGE}-{version}-win-preview-full.nupkg"
    delta = updates / f"{release.PACKAGE}-{version}-win-preview-delta.nupkg"
    release.require(release.digest(base) == os.environ["BASELINE_SHA256"], "Wrong published baseline")
    release.windows_assets(updates, {"previous": previous, "tag": "v" + version})
    release.feeds.validate_windows(updates, "v" + version)
    with zipfile.ZipFile(base) as old:
        for member in old.namelist():
            if member.startswith("lib/app/") and not member.endswith("/"):
                name = Path(member).name
                dest = root / "Update.exe" if name == "Squirrel.exe" else current / name
                dest.write_bytes(old.read(member))
    shutil.copyfile(base, packages / base.name)
    exe = current / "rookieclip-daemon.exe"
    database = work / "history.sqlite3"
    env = dict(os.environ, ROOKIECLIP_DB_PATH=str(database), LOCALAPPDATA=str(work))
    def cli(*args):
        return subprocess.check_output([exe, *args], cwd=work, env=env, timeout=20).decode().strip()

    release.require(cli("--version") == f"rookieclip-daemon {previous}", "Wrong installed version")
    # Opening an unpaired sync profile initializes SQLite before device discovery.
    subprocess.run([exe, "--sync"], cwd=work, env=env, timeout=20, stdin=subprocess.DEVNULL)
    release.require(database.is_file(), "Baseline did not initialize its history")
    marker = "RookieClip upgrade fixture"
    with closing(sqlite3.connect(database)) as db, db:
        db.execute("INSERT INTO clips(text,hash,size,pinned,favorite) VALUES (?,?,?,1,1)",
                   (marker, hashlib.sha256(marker.encode()).digest(), len(marker)))
        db.execute("INSERT OR REPLACE INTO preferences VALUES(1,?)",
                   (json.dumps(dict(private_mode=True, ui_scale_percent=110)),))
        db.execute("INSERT INTO paired_peers VALUES('fixture',randomblob(32))")

    def snapshot():
        release.require(json.loads(cli("--history")) == marker, "History unreadable")
        with closing(sqlite3.connect(database)) as db:
            release.require(db.execute("PRAGMA integrity_check").fetchone() == ("ok",), "Invalid database")
            return [db.execute(f"SELECT * FROM {table}").fetchall()
                    for table in ("clips", "paired_peers", "preferences", "local_clipboard")]

    before = snapshot()
    patched = packages / target.name
    vpk = Path(os.environ["RUNNER_TEMP"]) / "velopack/vpk.exe"
    subprocess.run([vpk, "--skip-updates", "delta", "patch", "--base", base,
                    "--patch", delta, "--output", patched], check=True, timeout=120)
    with zipfile.ZipFile(patched) as rebuilt, zipfile.ZipFile(target) as full:
        members = {n for n in full.namelist() if n.startswith("lib/app/") and not n.endswith("/")}
        for name in members:
            release.require(rebuilt.read(name) == full.read(name), f"Delta mismatch: {name}")
        expected = full.read("lib/app/rookieclip-daemon.exe")
    print(f"Verified delta payload against {len(members)} full package files", flush=True)
    subprocess.run([root / "Update.exe", "apply", "--silent", "--norestart", "--root", root,
                    "--packageDir", packages, "--package", patched, "--log", work / "apply.log"],
                   cwd=work, env=env, check=True, timeout=120)
    release.require(exe.read_bytes() == expected and cli("--version") == f"rookieclip-daemon {version}",
                    "Updated binary or version mismatch")
    release.require(snapshot() == before, "History, settings or peer records changed")
    print(f"PASS Windows {previous} -> {version}: applied delta, verified executable and profile")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as temporary:
        exercise(Path(temporary), os.environ["PREVIOUS"], os.environ["VERSION"])
