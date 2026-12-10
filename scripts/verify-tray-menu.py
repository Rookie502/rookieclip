"""Exercise the actual Win32 tray popup on a disposable runner."""
import ctypes as c
from ctypes import wintypes as w
from importlib.util import module_from_spec, spec_from_file_location
import os
from pathlib import Path
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
import winreg
import zlib

spec = spec_from_file_location("fixture", Path(__file__).with_name("verify-tray-theme.py"))
fixture = module_from_spec(spec)
spec.loader.exec_module(fixture)
win = fixture.win

cursor = win.api(win.user, "SetCursorPos", w.BOOL, c.c_int, c.c_int)
key_event = win.api(win.user, "keybd_event", None, w.BYTE, w.BYTE, w.DWORD, c.c_size_t)


def key(code):
    key_event(code, 0, 0, 0)
    key_event(code, 0, 2, 0)
    time.sleep(0.2)


def color_count(path, color):
    data = path.read_bytes()
    offset = 8
    parts = []
    while offset < len(data):
        length, tag = struct.unpack_from(">I4s", data, offset)
        if tag == b"IDAT":
            parts.append(data[offset + 8:offset + 8 + length])
        offset += length + 12
    return zlib.decompress(b"".join(parts)).count(color)


def main():
    exe = Path(sys.argv[1]).resolve(strict=True)
    output = Path(sys.argv[2]).resolve()
    output.mkdir(parents=True, exist_ok=True)
    theme = "SystemUsesLightTheme"
    with tempfile.TemporaryDirectory(prefix="rookieclip-tray-menu-") as temporary, winreg.CreateKeyEx(
        winreg.HKEY_CURRENT_USER, fixture.PERSONALIZE, 0, winreg.KEY_QUERY_VALUE | winreg.KEY_SET_VALUE
    ) as registry:
        try:
            original = winreg.QueryValueEx(registry, theme)
        except FileNotFoundError:
            original = None
        root = Path(temporary)
        database = root / "test.sqlite3"
        fixture.create_profile(database)
        with sqlite3.connect(database) as db:
            db.execute("UPDATE preferences SET json=?", ('{"tray_click_action":"toggle_private","appearance":"Light","private_mode":true}',))
        db.close()
        env = dict(os.environ, ROOKIECLIP_DB_PATH=str(database), ROOKIECLIP_HOTKEY="Ctrl+Shift+F11")
        process = subprocess.Popen([str(exe), "--panel"], env=env, stdin=subprocess.DEVNULL,
                                   creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            desktop = win.thread_desktop(win.thread_id())
            shell = fixture.wait_for(lambda: win.find(win.windows_on(desktop, process),
                                                       lambda cls, _: cls == "RookieClip.Tray.v2"), process)
            time.sleep(1)
            for light in [True, False]:
                winreg.SetValueEx(registry, theme, 0, winreg.REG_DWORD, int(light))
                cursor(320, 270)
                win.send(shell, win.WM_APP + 27, 1, 0x0205)

                def popup():
                    return next((hwnd for hwnd, (cls, _) in win.windows_on(desktop, process).items()
                                 if cls == "#32768" and win.visible(hwnd)), None)

                menu = fixture.wait_for(popup, process)
                time.sleep(0.3)
                mode = "light" if light else "dark"
                preview = output / (mode + ".png")
                win.screenshot(menu, preview)
                assert preview.exists(), "could not capture the actual tray popup"
                background = bytes((0x22, 0x26, 0x2B))
                if light:
                    assert color_count(preview, background) < 100, "light menu was painted dark"
                    key(0x1B)
                    continue
                assert color_count(preview, background) > 1000, "dark menu did not paint its rows"
                key(0x28)
                highlighted = output / "dark-selected.png"
                win.screenshot(menu, highlighted)
                assert color_count(highlighted, bytes((0x41, 0x49, 0x55))) > 500, "dark menu had no keyboard highlight"
                key(0x28)
                key(0x28)
                key(0x0D)
                fixture.wait_for(lambda: win.profile_value(database, "private_mode") is False, process)
            print("Verified native light and dark menus, dark keyboard highlight, and the privacy command.")
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=5)
            if original is None:
                winreg.DeleteValue(registry, theme)
            else:
                winreg.SetValueEx(registry, theme, 0, original[1], original[0])


if __name__ == "__main__":
    main()
