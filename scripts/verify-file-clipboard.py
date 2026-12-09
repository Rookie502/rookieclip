"""Run only on the disposable Windows validation runner."""
from contextlib import closing
import ctypes as c
from ctypes import wintypes as w
from pathlib import Path
import os
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
import uuid

import importlib.util
spec = importlib.util.spec_from_file_location("measure", Path(__file__).with_name("measure-windows-ui.py"))
win = importlib.util.module_from_spec(spec)
spec.loader.exec_module(win)

create = win.api(win.user, "CreateWindowExW", w.HWND, w.DWORD, w.LPCWSTR, w.LPCWSTR,
                 w.DWORD, c.c_int, c.c_int, c.c_int, c.c_int, w.HWND, w.HMENU, w.HINSTANCE, c.c_void_p)
destroy = win.api(win.user, "DestroyWindow", w.BOOL, w.HWND)
empty = win.api(win.user, "EmptyClipboard", w.BOOL)
publish = win.api(win.user, "SetClipboardData", w.HANDLE, w.UINT, w.HANDLE)
register = win.api(win.user, "RegisterClipboardFormatW", w.UINT, w.LPCWSTR)
sequence = win.api(win.user, "GetClipboardSequenceNumber", w.DWORD)
allocate = win.api(win.kernel, "GlobalAlloc", w.HANDLE, w.UINT, c.c_size_t)
free = win.api(win.kernel, "GlobalFree", w.HANDLE, w.HANDLE)


def require(value):
    if not value:
        raise c.WinError(c.get_last_error())
    return value


def write(window, formats):
    deadline = time.monotonic() + 4
    while not win.open_clipboard(window):
        if time.monotonic() > deadline:
            raise c.WinError(c.get_last_error())
        time.sleep(0.02)
    try:
        require(empty())
        for format, data in formats:
            handle = require(allocate(2, len(data)))
            try:
                address = require(win.global_lock(handle))
                c.memmove(address, data, len(data))
                win.global_unlock(handle)
                require(publish(format, handle))
            except:
                free(handle)
                raise
    finally:
        require(win.close_clipboard())


def publish_files(window, path, effect, drop_format):
    header = struct.pack("<Iiiii", 20, 0, 0, 0, 1)
    paths = (str(path) + "\0\0").encode("utf-16-le")
    write(window, [(15, header + paths), (drop_format, struct.pack("<I", effect))])
    return sequence()


def waiting(predicate, process):
    end = time.monotonic() + 8
    while time.monotonic() < end:
        if process.poll() is not None:
            raise AssertionError(f"RookieClip exited with {process.returncode}")
        if predicate():
            return
        time.sleep(0.04)
    raise AssertionError("RookieClip did not produce the expected history entry")


def main():
    binary = Path(sys.argv[1]).resolve(strict=True)
    drop_format = require(register("Preferred DropEffect"))
    window = require(create(0, "STATIC", None, 0, 0, 0, 0, 0, None, None, None, None))
    try:
        with tempfile.TemporaryDirectory(prefix="rookieclip-file-check-") as name:
            directory = Path(name)
            database = directory / "history.sqlite3"
            small = directory / "small.bin"
            large = directory / "large.bin"
            small.write_bytes(b"x")
            with large.open("wb") as stream:
                stream.truncate(1024 * 1024 + 1)
            sql = (Path(__file__).resolve().parents[1] / "crates/core/src/storage.rs").read_text(encoding="utf-8")
            import re
            with closing(sqlite3.connect(database)) as db, db:
                for key in ("CREATE_CLIPS", "CREATE_SEARCH_INDEX", "ADD_HTML_AND_SOURCE",
                            "ADD_TRANSPORT", "ADD_IMAGES", "ADD_DESKTOP_FIELDS",
                            "ADD_FILE_HISTORY", "ADD_PREFERENCES_AND_DEVICES"):
                    db.executescript(re.search(r'const ' + key + r': &str = "(.*?)";', sql, re.S).group(1))
                db.execute("PRAGMA user_version=8")
                db.execute("INSERT INTO preferences VALUES (1, ?)", ('{"file_history_mib":1,"file_sync_mib":1}',))
            env = dict(os.environ, ROOKIECLIP_DB_PATH=str(database), ROOKIECLIP_HOTKEY="Ctrl+Shift+F11")

            def saved_files():
                with closing(sqlite3.connect(database)) as db:
                    return db.execute("SELECT COUNT(*) FROM clips WHERE file_count IS NOT NULL").fetchone()[0]

            with (directory / "rookieclip.log").open("wb") as log:
                process = subprocess.Popen([str(binary), "--panel"], env=env, stdin=subprocess.DEVNULL,
                                           stdout=log, stderr=log, creationflags=subprocess.CREATE_NO_WINDOW)
                try:
                    waiting(lambda: b"watching for Windows clipboard" in (directory / "rookieclip.log").read_bytes(), process)
                    sentinel = "RookieClip file test " + uuid.uuid4().hex
                    write(window, [(13, (sentinel + "\0").encode("utf-16-le"))])
                    def seen_sentinel():
                        with closing(sqlite3.connect(database)) as db:
                            return db.execute("SELECT 1 FROM clips WHERE text=?", (sentinel,)).fetchone()
                    waiting(seen_sentinel, process)
                    for path, effect in ((large, 1), (large, 2), (small, 2)):
                        before = publish_files(window, path, effect, drop_format)
                        time.sleep(0.85)
                        assert sequence() == before, "RookieClip rewrote the file clipboard"
                        assert saved_files() == 0, "a cut or oversized file was saved"
                    publish_files(window, small, 1, drop_format)
                    waiting(lambda: saved_files() == 1, process)
                    print("Windows daemon preserved oversized copies and cuts; saved an ordinary small file copy.")
                finally:
                    process.terminate()
                    process.wait(timeout=5)
    finally:
        destroy(window)


if __name__ == "__main__":
    main()
