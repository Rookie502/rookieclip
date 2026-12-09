"""Verify the normal tray shell on a disposable Windows runner."""
from contextlib import closing, ExitStack
import ctypes
import importlib.util
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tempfile
import time
import winreg

spec = importlib.util.spec_from_file_location("measure", Path(__file__).with_name("measure-windows-ui.py"))
win = importlib.util.module_from_spec(spec)
spec.loader.exec_module(win)

PERSONALIZE = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"


def create_profile(path):
    source = (Path(__file__).resolve().parents[1] / "crates/core/src/storage.rs").read_text(encoding="utf-8")
    with closing(sqlite3.connect(path)) as db, db:
        for name in ("CREATE_CLIPS", "CREATE_SEARCH_INDEX", "ADD_HTML_AND_SOURCE", "ADD_TRANSPORT", "ADD_IMAGES",
                     "ADD_DESKTOP_FIELDS", "ADD_FILE_HISTORY", "ADD_PREFERENCES_AND_DEVICES"):
            db.executescript(re.search(r'const ' + name + r': &str = "(.*?)";', source, re.S).group(1))
        db.execute("PRAGMA user_version=8")
        db.execute("INSERT INTO preferences VALUES (1, ?)", ('{"tray_click_action":"toggle_private","appearance":"Light"}',))


def wait_for(probe, process):
    end = time.monotonic() + 15
    while time.monotonic() < end:
        if process.poll() is not None:
            raise AssertionError(f"RookieClip exited with {process.returncode}")
        if result := probe():
            return result
        time.sleep(0.04)
    raise AssertionError("Timed out waiting for the expected tray state")


def main():
    exe = Path(sys.argv[1]).resolve(strict=True)
    theme = "SystemUsesLightTheme"
    apps = "AppsUseLightTheme"
    with tempfile.TemporaryDirectory(prefix="rookieclip-tray-theme-") as temporary, ExitStack() as exits:
        root = Path(temporary)
        database = root / "test.sqlite3"
        create_profile(database)
        env = dict(os.environ, ROOKIECLIP_DB_PATH=str(database), ROOKIECLIP_HOTKEY="Ctrl+Shift+F11")
        key = exits.enter_context(winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER, PERSONALIZE, 0,
                                                     winreg.KEY_QUERY_VALUE | winreg.KEY_SET_VALUE))
        for name in (theme, apps):
            try:
                value, kind = winreg.QueryValueEx(key, name)
            except FileNotFoundError:
                exits.callback(winreg.DeleteValue, key, name)
            else:
                exits.callback(winreg.SetValueEx, key, name, 0, kind, value)
            winreg.SetValueEx(key, name, 0, winreg.REG_DWORD, int(name == theme))

        log = root / "daemon.log"
        with log.open("wb") as output:
            process = subprocess.Popen([str(exe), "--panel"], env=env, stdout=output, stderr=output,
                                       stdin=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
            try:
                desktop = win.thread_desktop(win.thread_id())
                shell = wait_for(lambda: win.find(win.windows_on(desktop, process),
                                                  lambda cls, _: cls == "RookieClip.Tray.v2"), process)
                def expect(private, dark):
                    marker = f"verified tray appearance private={str(private).lower()} dark={str(dark).lower()}".encode()
                    wait_for(lambda: marker in log.read_bytes(), process)
                def theme_message(message):
                    result = ctypes.c_size_t()
                    if not win.send_timeout(shell, message, 0, 0, 0x0002, 3000, ctypes.byref(result)):
                        raise ctypes.WinError(ctypes.get_last_error())
                expect(False, False)
                winreg.SetValueEx(key, theme, 0, winreg.REG_DWORD, 0)
                theme_message(0x001A)
                expect(False, True)
                win.send(shell, win.WM_APP + 27, 1, 0x0202)
                expect(True, True)
                winreg.SetValueEx(key, theme, 0, winreg.REG_DWORD, 1)
                theme_message(0x031A)
                expect(True, False)
                print("Explorer accepted all four live tray icon states; the application's appearance stayed fixed.")
            finally:
                if process.poll() is None:
                    process.terminate()
                    process.wait(timeout=5)


if __name__ == "__main__":
    main()
