"""Measure a RookieClip build using a disposable history database."""

import argparse
from contextlib import closing
import ctypes as ctypes
from ctypes import wintypes as win
import json
from hashlib import sha256
import math
import msvcrt
import os
from pathlib import Path
import sqlite3
import statistics
import struct
import subprocess
import tempfile
import time
import uuid
import zlib


def api(dll, name, result, *arguments):
    function = getattr(dll, name)
    function.restype = result
    function.argtypes = arguments
    return function


user = ctypes.WinDLL("user32", use_last_error=True)
psapi = ctypes.WinDLL("psapi", use_last_error=True)
kernel = ctypes.WinDLL("kernel32", use_last_error=True)
gdi = ctypes.WinDLL("gdi32", use_last_error=True)
enum_callback = ctypes.WINFUNCTYPE(win.BOOL, win.HWND, win.LPARAM)
create_desktop = api(user, "CreateDesktopW", win.HANDLE, win.LPCWSTR, win.LPCWSTR,
                     ctypes.c_void_p, win.DWORD, win.DWORD, ctypes.c_void_p)
close_desktop = api(user, "CloseDesktop", win.BOOL, win.HANDLE)
thread_desktop = api(user, "GetThreadDesktop", win.HANDLE, win.DWORD)
enum_windows = api(user, "EnumDesktopWindows", win.BOOL, win.HANDLE, enum_callback, win.LPARAM)
window_pid = api(user, "GetWindowThreadProcessId", win.DWORD, win.HWND, ctypes.POINTER(win.DWORD))
window_class = api(user, "GetClassNameW", ctypes.c_int, win.HWND, win.LPWSTR, ctypes.c_int)
window_text = api(user, "GetWindowTextW", ctypes.c_int, win.HWND, win.LPWSTR, ctypes.c_int)
visible = api(user, "IsWindowVisible", win.BOOL, win.HWND)
window_style = api(user, "GetWindowLongW", win.LONG, win.HWND, ctypes.c_int)
get_window = api(user, "GetWindow", win.HWND, win.HWND, win.UINT)
minimized = api(user, "IsIconic", win.BOOL, win.HWND)
post = api(user, "PostMessageW", win.BOOL, win.HWND, win.UINT, win.WPARAM, win.LPARAM)
get_rect = api(user, "GetWindowRect", win.BOOL, win.HWND, ctypes.POINTER(win.RECT))
get_client = api(user, "GetClientRect", win.BOOL, win.HWND, ctypes.POINTER(win.RECT))
get_dpi = api(user, "GetDpiForWindow", win.UINT, win.HWND)
set_position = api(user, "SetWindowPos", win.BOOL, win.HWND, win.HWND,
                   ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, win.UINT)
send_timeout = api(user, "SendMessageTimeoutW", win.LPARAM, win.HWND, win.UINT,
                   win.WPARAM, win.LPARAM, win.UINT, win.UINT, ctypes.POINTER(ctypes.c_size_t))
close_handle = api(kernel, "CloseHandle", win.BOOL, win.HANDLE)
thread_id = api(kernel, "GetCurrentThreadId", win.DWORD)
wait_handle = api(kernel, "WaitForSingleObject", win.DWORD, win.HANDLE, win.DWORD)
terminate = api(kernel, "TerminateProcess", win.BOOL, win.HANDLE, win.UINT)
exit_code = api(kernel, "GetExitCodeProcess", win.BOOL, win.HANDLE, ctypes.POINTER(win.DWORD))
get_times = api(kernel, "GetProcessTimes", win.BOOL, win.HANDLE,
                *([ctypes.POINTER(win.FILETIME)] * 4))
memory_dc = api(gdi, "CreateCompatibleDC", win.HDC, win.HDC)
delete_dc = api(gdi, "DeleteDC", win.BOOL, win.HDC)
dib_section = api(gdi, "CreateDIBSection", win.HBITMAP, win.HDC, ctypes.c_void_p,
                  win.UINT, ctypes.POINTER(ctypes.c_void_p), win.HANDLE, win.DWORD)
select_object = api(gdi, "SelectObject", win.HGDIOBJ, win.HDC, win.HGDIOBJ)
delete_object = api(gdi, "DeleteObject", win.BOOL, win.HGDIOBJ)
print_window = api(user, "PrintWindow", win.BOOL, win.HWND, win.HDC, win.UINT)
open_clipboard = api(user, "OpenClipboard", win.BOOL, win.HWND)
close_clipboard = api(user, "CloseClipboard", win.BOOL)
get_clipboard_data = api(user, "GetClipboardData", win.HANDLE, win.UINT)
global_lock = api(kernel, "GlobalLock", ctypes.c_void_p, win.HANDLE)
global_unlock = api(kernel, "GlobalUnlock", win.BOOL, win.HANDLE)

WM_CLOSE = 0x0010
WM_HOTKEY = 0x0312
WM_APP = 0x8000
WM_NCHITTEST = 0x0084
WM_EXITSIZEMOVE = 0x0232


class StartupInfo(ctypes.Structure):
    _fields_ = [
        ("size", win.DWORD), ("reserved", win.LPWSTR), ("desktop", win.LPWSTR),
        ("title", win.LPWSTR), ("x", win.DWORD), ("y", win.DWORD),
        ("width", win.DWORD), ("height", win.DWORD), ("chars_x", win.DWORD),
        ("chars_y", win.DWORD), ("fill", win.DWORD), ("flags", win.DWORD),
        ("show", win.WORD), ("reserved_size", win.WORD), ("reserved_bytes", ctypes.c_void_p),
        ("stdin", win.HANDLE), ("stdout", win.HANDLE), ("stderr", win.HANDLE),
    ]


class ProcessInfo(ctypes.Structure):
    _fields_ = [("handle", win.HANDLE), ("thread", win.HANDLE),
                ("pid", win.DWORD), ("tid", win.DWORD)]

    def poll(self):
        if wait_handle(self.handle, 0) == 258:
            return None
        result = win.DWORD()
        if not exit_code(self.handle, ctypes.byref(result)):
            raise ctypes.WinError(ctypes.get_last_error())
        return result.value

    def wait(self, timeout):
        if wait_handle(self.handle, round(timeout * 1000)) == 258:
            raise subprocess.TimeoutExpired("RookieClip", timeout)
        return self.poll()

    def close(self):
        if self.poll() is None:
            terminate(self.handle, 9)
            self.wait(5)
        close_handle(self.handle)


create_process = api(kernel, "CreateProcessW", win.BOOL, win.LPCWSTR, win.LPWSTR,
                     ctypes.c_void_p, ctypes.c_void_p, win.BOOL, win.DWORD,
                     ctypes.c_void_p, win.LPCWSTR, ctypes.POINTER(StartupInfo),
                     ctypes.POINTER(ProcessInfo))


class ProcessMemory(ctypes.Structure):
    _fields_ = [("size", win.DWORD), ("faults", win.DWORD)] + [
        (name, ctypes.c_size_t) for name in (
            "peak_working", "working", "peak_paged_pool", "paged_pool",
            "peak_nonpaged", "nonpaged", "pagefile", "peak_pagefile", "private",
        )
    ]


read_memory = api(psapi, "GetProcessMemoryInfo", win.BOOL, win.HANDLE,
                  ctypes.POINTER(ProcessMemory), win.DWORD)


def memory(process):
    usage = ProcessMemory(size=ctypes.sizeof(ProcessMemory))
    if not read_memory(process.handle, ctypes.byref(usage), usage.size):
        raise ctypes.WinError(ctypes.get_last_error())
    return {"private_bytes": usage.private, "working_bytes": usage.working}


def windows_on(desktop, process):
    windows = {}

    @enum_callback
    def visit(hwnd, _):
        pid = win.DWORD()
        window_pid(hwnd, ctypes.byref(pid))
        if pid.value == process.pid:
            label = ctypes.create_unicode_buffer(256)
            window_class(hwnd, label, 256)
            class_name = label.value
            window_text(hwnd, label, 256)
            windows[hwnd] = (class_name, label.value)
        return True

    enum_windows(desktop, visit, 0)
    return windows


def find(windows, predicate):
    return next((hwnd for hwnd, (cls, title) in windows.items() if predicate(cls, title)), None)


def until(probe, process, timeout=6):
    deadline = time.perf_counter() + timeout
    while time.perf_counter() < deadline:
        if (code := process.poll()) is not None:
            raise RuntimeError(f"RookieClip exited with {code}")
        value = probe()
        if value:
            return value
        time.sleep(0.002)
    raise TimeoutError("Windows did not reach the expected state")


def send(window, message, wparam=0, lparam=0):
    if not post(window, message, wparam, lparam):
        raise ctypes.WinError(ctypes.get_last_error())


def geometry(window):
    rect = win.RECT()
    if not get_rect(window, ctypes.byref(rect)):
        raise ctypes.WinError(ctypes.get_last_error())
    return rect


def profile_value(database, key):
    with closing(sqlite3.connect(database, timeout=0.1)) as connection:
        row = connection.execute("SELECT json FROM preferences WHERE id = 1").fetchone()
        return json.loads(row[0]).get(key) if row else None


def clipboard_text():
    if not open_clipboard(None):
        return None
    try:
        data = get_clipboard_data(13)  # CF_UNICODETEXT
        address = global_lock(data) if data else None
        if not address:
            return None
        try:
            return ctypes.wstring_at(address)
        finally:
            global_unlock(data)
    finally:
        close_clipboard()


def prepare_tray_copy(database):
    newest = f"RookieClip tray copy {uuid.uuid4().hex}"
    now = time.time_ns() // 1_000_000
    with closing(sqlite3.connect(database)) as connection, connection:
        row = connection.execute("SELECT json FROM preferences WHERE id = 1").fetchone()
        preferences = json.loads(row[0])
        preferences.update(tray_click_action="copy_latest", private_mode=True)
        connection.execute("UPDATE preferences SET json = ? WHERE id = 1", (json.dumps(preferences),))
        for text, created_at, pinned in [(f"Older {newest}", now - 1000, True), (newest, now, False)]:
            raw = text.encode("utf-8")
            connection.execute(
                "INSERT INTO clips (text, hash, size, created_at, pinned) VALUES (?, ?, ?, ?, ?)",
                (text, sha256(raw).digest(), len(raw), created_at, pinned),
            )
    return newest


def measure_search(executable, database, env, count):
    target = "检索命中  ·  Clipboard search"
    entries = [f"合成记录 {row:06d}  ·  Clipboard" for row in range(count - 1)] + [target]
    with closing(sqlite3.connect(database, timeout=2)) as connection, connection:
        connection.executemany(
            "INSERT INTO clips (text, hash, size, pinned) VALUES (?, ?, ?, 1)",
            ((entry, sha256(raw).digest(), len(raw))
             for entry in entries for raw in [entry.encode("utf-8")]),
        )
    durations = []
    for _ in range(15):
        start = time.perf_counter()
        result = subprocess.run([str(executable), "--search", "检索命中"],
                                env=env, capture_output=True, timeout=8,
                                creationflags=subprocess.CREATE_NO_WINDOW, check=True)
        durations.append((time.perf_counter() - start) * 1000)
        if [json.loads(row) for row in result.stdout.decode("utf-8").splitlines()] != [target]:
            raise AssertionError("Chinese history search returned an unexpected result")
    return {"rows": count, "samples": len(durations),
            "p50_ms": statistics.median(durations), "p95_ms": max(durations)}


def sample_gpu(process, quick, scroll):
    if scroll:
        client = win.RECT()
        if not get_client(quick, ctypes.byref(client)):
            raise ctypes.WinError(ctypes.get_last_error())
        point = (client.bottom // 2) << 16 | (client.right // 2)
        send(quick, 0x0200, 0, point)
    command = """
    $samples = Get-Counter '\\GPU Engine(*)\\Utilization Percentage' -SampleInterval 1 -MaxSamples 3
    $pattern = "*pid_$($env:ROOKIECLIP_BENCH_PID)_*"
    $values = @($samples.CounterSamples | Where-Object InstanceName -Like $pattern |
        Select-Object -ExpandProperty CookedValue)
    ConvertTo-Json -InputObject $values -Compress
    """
    env = dict(os.environ, ROOKIECLIP_BENCH_PID=str(process.pid))
    with subprocess.Popen(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        creationflags=subprocess.CREATE_NO_WINDOW,
    ) as sampler:
        deadline = time.monotonic() + 30
        while sampler.poll() is None:
            if time.monotonic() >= deadline:
                sampler.kill()
                return {"error": "GPU Engine sampling timed out"}
            if scroll:
                # Alternate direction to repeatedly scroll the populated list.
                direction = -120 if int(time.monotonic() * 2) % 2 else 120
                send(quick, 0x020A, (direction & 0xffff) << 16)
            time.sleep(0.04)
        stdout, stderr = sampler.communicate()
        if sampler.returncode != 0:
            return {"error": stderr.decode(errors="replace").strip()}
    values = json.loads(stdout.decode())
    return {"counter_values": len(values), "max_engine_percent": max(values, default=None)}


def exercise_resize(window, database, process):
    rect = geometry(window)
    corner = ((rect.bottom - 2) & 0xffff) << 16 | ((rect.right - 2) & 0xffff)
    hit = ctypes.c_size_t()
    if not send_timeout(window, WM_NCHITTEST, 0, corner, 2, 1000, ctypes.byref(hit)):
        raise ctypes.WinError(ctypes.get_last_error())
    if hit.value != 17:
        raise AssertionError(f"expected a bottom-right resize target, got {hit.value}")
    width = rect.right - rect.left + 54
    height = rect.bottom - rect.top + 37
    if not set_position(window, None, 0, 0, width, height, 0x16):
        raise ctypes.WinError(ctypes.get_last_error())
    send(window, WM_EXITSIZEMOVE)
    saved = until(lambda: profile_value(database, "quick_panel_size"), process)
    dpi = get_dpi(window)
    if any(abs(round(logical * dpi / 96) - physical) > 1
           for logical, physical in zip(saved, (width, height), strict=True)):
        raise AssertionError(f"size {saved} does not match {width}×{height} at {dpi} DPI")
    return saved


def screenshot(window, path):
    client = win.RECT()
    if not get_client(window, ctypes.byref(client)):
        raise ctypes.WinError(ctypes.get_last_error())
    width, height = client.right, client.bottom
    header = ctypes.create_string_buffer(struct.pack(
        "<IiiHHIIiiII", 40, width, -height, 1, 32, 0, 0, 0, 0, 0, 0))
    dc = memory_dc(None)
    bits = ctypes.c_void_p()
    bitmap = dib_section(dc, header, 0, ctypes.byref(bits), None, 0)
    if not bitmap:
        delete_dc(dc)
        raise ctypes.WinError(ctypes.get_last_error())
    previous = select_object(dc, bitmap)
    try:
        if not print_window(window, dc, 3):
            return
        rgba = ctypes.string_at(bits, width * height * 4)
    finally:
        select_object(dc, previous)
        delete_object(bitmap)
        delete_dc(dc)
    rows = bytearray()
    for offset in range(0, len(rgba), width * 4):
        rgb = bytearray(width * 3)
        line = rgba[offset: offset + width * 4]
        rgb[::3], rgb[1::3], rgb[2::3] = line[2::4], line[1::4], line[::4]
        rows.extend(b"\0" + rgb)

    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

    path.write_bytes(b"\x89PNG\r\n\x1a\n"
                     + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def exercise_setting(window, database, process, directory):
    """Verify automatic writes and retention confirmation in the default 90% profile."""
    client = win.RECT()
    if not get_client(window, ctypes.byref(client)):
        raise ctypes.WinError(ctypes.get_last_error())
    scale = get_dpi(window) / 96

    def click(x, y):
        point = round(y * scale) << 16 | round(x * scale)
        send(window, 0x0200, 0, point)  # Move inside the target window.
        send(window, 0x0201, 1, point)
        send(window, 0x0202, 0, point)
        time.sleep(0.18)

    width, height = client.right / scale, client.bottom / scale
    click(60, 137)  # 常规
    screenshot(window, directory / "general-before.png")
    click(width - 55, 322)  # 单击条目后复制并收起，位于托盘单击动作下一组。
    until(lambda: profile_value(database, "quick_click_to_copy") is True, process, 3)
    screenshot(window, directory / "general-after.png")

    scan_code = api(user, "MapVirtualKeyW", win.UINT, win.UINT, win.UINT)

    def key(virtual_key, extended=False):
        info = 1 | (scan_code(virtual_key, 0) << 16) | (int(extended) << 24)
        send(window, 0x0100, virtual_key, info)  # WM_KEYDOWN
        time.sleep(0.035)
        send(window, 0x0101, virtual_key, info | (3 << 30))  # WM_KEYUP

    def enter_history_limit(value):
        click(width - 86, 339)  # 最大保留条数
        key(0x24, extended=True)  # Home
        for _ in range(3):
            key(0x2E, extended=True)  # Delete
        for digit in value:
            key(ord(digit))

    def request_lower_history_limit(previous):
        enter_history_limit("1")
        time.sleep(0.6)
        if profile_value(database, "history_entries") != previous:
            raise AssertionError("typing a lower history limit changed the saved setting")
        key(0x0D)  # Enter
        time.sleep(0.18)
        if profile_value(database, "history_entries") != previous:
            raise AssertionError("the history limit changed before confirmation")

    click(60, 180)  # 储存
    request_lower_history_limit(200)
    screenshot(window, directory / "retention-confirmation.png")
    click(168, height - 83)  # 取消
    if profile_value(database, "history_entries") != 200:
        raise AssertionError("cancel did not preserve the previous history limit")
    enter_history_limit("201")
    key(0x0D)
    until(lambda: profile_value(database, "history_entries") == 201, process, 3)
    request_lower_history_limit(201)
    click(225, height - 83)  # 确认降低
    until(lambda: profile_value(database, "history_entries") == 1, process, 3)
    enter_history_limit("200")
    key(0x0D)
    until(lambda: profile_value(database, "history_entries") == 200, process, 3)


def measure(executable, repetitions, idle_seconds, directory, private_desktop, exercise,
            search_rows, gpu, exercise_tray_copy):
    name = "RookieClipBench-" + uuid.uuid4().hex if private_desktop else None
    desktop = (create_desktop(name, None, None, 0, 0x000F01FF, None)
               if private_desktop else thread_desktop(thread_id()))
    if not desktop:
        raise ctypes.WinError(ctypes.get_last_error())
    result = {"executable_bytes": executable.stat().st_size, "samples": repetitions}
    with (
        tempfile.TemporaryDirectory(prefix="profile-", dir=directory) as profile,
        (directory / "application.log").open("wb") as log,
        open(os.devnull, "rb") as stdin,
    ):
        database = Path(profile) / "test.sqlite3"
        env = dict(os.environ, ROOKIECLIP_DB_PATH=str(database),
                   ROOKIECLIP_HOTKEY="Ctrl+Shift+F10")

        def launch(mode):
            cmd = ctypes.create_unicode_buffer(subprocess.list2cmdline([str(executable), mode]))
            block = ctypes.create_unicode_buffer("\0".join(f"{k}={v}" for k, v in
                                                 sorted(env.items(), key=lambda item: item[0].upper())) + "\0\0")
            source = msvcrt.get_osfhandle(stdin.fileno())
            output = msvcrt.get_osfhandle(log.fileno())
            os.set_handle_inheritable(source, True)
            os.set_handle_inheritable(output, True)
            startup = StartupInfo(size=ctypes.sizeof(StartupInfo), desktop=name, flags=0x100,
                                  stdin=source, stdout=output, stderr=output)
            child = ProcessInfo()
            flags = subprocess.CREATE_NO_WINDOW | 0x400  # Unicode environment.
            if not create_process(str(executable), cmd, None, None, True, flags, block, None,
                                  ctypes.byref(startup), ctypes.byref(child)):
                raise ctypes.WinError(ctypes.get_last_error())
            close_handle(child.thread)
            return child

        started = time.perf_counter()
        process = launch("--panel")
        try:
            def find_shell(owner):
                return find(windows_on(desktop, owner), lambda cls, _: cls in (
                    "RookieClip.Tray.v2", "RookieClip.Workspace.v1",
                ))

            def find_quick(owner):
                return find(windows_on(desktop, owner), lambda cls, title:
                            title in ("RookieClip 快捷面板", "RookieClip · 快捷面板")
                            or (cls == "RookieClip.History.v1" and "快捷" in title))

            shell = until(lambda: find_shell(process), process)
            result["cold_to_receiver_ms"] = (time.perf_counter() - started) * 1000
            time.sleep(0.8)
            result["background"] = memory(process)
            if exercise:
                send(shell, WM_APP + 27, 1, 0x0202)  # Explorer tray callback, WM_LBUTTONUP.
                try:
                    quick = until(lambda: (hwnd := find_quick(process)) and visible(hwnd) and hwnd, process, 2)
                except TimeoutError:
                    result["tray_toggle_verified"] = False
                else:
                    send(shell, WM_APP + 27, 1, 0x0202)
                    until(lambda: not visible(quick), process)
                    result["tray_toggle_verified"] = True
            times = []
            for step in range(repetitions):
                began = time.perf_counter()
                send(shell, WM_HOTKEY, 1)
                quick = until(lambda: (hwnd := find_quick(process)) and visible(hwnd) and hwnd, process)
                times.append((time.perf_counter() - began) * 1000)
                if step == 0:
                    time.sleep(0.25)
                    result["quick_open"] = memory(process)
                    if exercise:
                        result["remembered_quick_size"] = exercise_resize(quick, database, process)
                if step == 1 and exercise:
                    rect = geometry(quick)
                    dpi = get_dpi(quick)
                    for actual, logical in zip((rect.right - rect.left, rect.bottom - rect.top),
                                               result["remembered_quick_size"], strict=True):
                        if abs(actual - round(logical * dpi / 96)) > 1:
                            raise AssertionError("reopened quick panel lost the remembered size")
                    result["reopened_quick_size_verified"] = True
                send(quick, WM_CLOSE)
                until(lambda: not visible(quick), process)
            result["quick_hidden"] = memory(process)
            result["warm_p50_ms"] = statistics.median(times)
            result["warm_p95_ms"] = sorted(times)[math.ceil(0.95 * len(times)) - 1]
            opener = launch("--ui")
            try:
                if opener.wait(timeout=8) != 0:
                    raise RuntimeError("single-instance activation failed")
            finally:
                opener.close()
            manager = until(lambda: find(windows_on(desktop, process),
                            lambda _, title: title == "RookieClip") or None, process)
            until(lambda: visible(manager), process)
            time.sleep(0.25)
            result["manager_open"] = memory(process)
            if exercise:
                style = window_style(manager, -20)  # GWL_EXSTYLE
                if style & 0x80 or (get_window(manager, 4) and not style & 0x40000):
                    raise AssertionError("manager is a tool window or owned without WS_EX_APPWINDOW")
                send(manager, 0x0112, 0xF020)  # WM_SYSCOMMAND, SC_MINIMIZE
                until(lambda: minimized(manager), process)
                opener = launch("--ui")
                try:
                    if opener.wait(timeout=8) != 0:
                        raise RuntimeError("repeated manager activation failed")
                finally:
                    opener.close()
                until(lambda: visible(manager) and not minimized(manager), process)
                result["manager_switchable_and_restored"] = True
                time.sleep(0.25)
                exercise_setting(manager, database, process, directory)
                result["quick_click_preference_saved"] = True
                result["retention_confirmation_verified"] = True
            send(manager, WM_CLOSE)
            until(lambda: not visible(manager), process)
            result["manager_closed"] = memory(process)

            begin = time.perf_counter()
            # GetProcessTimes via the process handle avoids sampling unrelated processes.
            def cpu_seconds():
                values = [win.FILETIME() for _ in range(4)]
                if not get_times(process.handle, *(ctypes.byref(value) for value in values)):
                    raise ctypes.WinError()
                return sum((value.dwHighDateTime << 32) + value.dwLowDateTime
                           for value in values[2:]) / 10_000_000

            previous = cpu_seconds()
            time.sleep(idle_seconds)
            result["idle_cpu_percent_one_core"] = 100 * (cpu_seconds() - previous) / (time.perf_counter() - begin)
            result["after_idle"] = memory(process)
            result["idle_seconds"] = idle_seconds
            if search_rows:
                result["cli_chinese_search"] = measure_search(executable, database, env, search_rows)
            if gpu:
                # Allow the normal history refresh worker to see the synthetic rows.
                time.sleep(1.2)
                send(shell, WM_HOTKEY, 1)
                quick = until(lambda: (hwnd := find_quick(process)) and visible(hwnd) and hwnd, process)
                result["gpu_static"] = sample_gpu(process, quick, False)
                result["gpu_scroll"] = sample_gpu(process, quick, True)
                send(quick, WM_CLOSE)
                until(lambda: not visible(quick), process)
            # A normal exit returns ownership and removes the tray icon.
            send(shell, WM_CLOSE if shell != manager else WM_APP + 12, 1)
            try:
                result["exit_code"] = process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                result["exit_code"] = "process still in tray after close"

            if exercise:
                if process.poll() is None:
                    terminate(process.handle, 9)
                    process.wait(timeout=5)
                with closing(sqlite3.connect(database)) as connection, connection:
                    row = connection.execute("SELECT json FROM preferences WHERE id = 1").fetchone()
                    preferences = json.loads(row[0])
                    preferences["close_visible_quick_on_hotkey"] = True
                    preferences["tray_click_action"] = "toggle_private"
                    connection.execute(
                        "UPDATE preferences SET json = ? WHERE id = 1",
                        (json.dumps(preferences),),
                    )
                restarted = launch("--panel")
                try:
                    shell = until(lambda: find_shell(restarted), restarted)
                    send(shell, WM_HOTKEY, 1)
                    quick = until(
                        lambda: (hwnd := find_quick(restarted)) and visible(hwnd) and hwnd,
                        restarted,
                    )
                    send(shell, WM_HOTKEY, 1)
                    until(lambda: not visible(quick), restarted)
                    result["close_visible_quick_on_hotkey_verified"] = True
                    if result["tray_toggle_verified"]:
                        send(shell, WM_APP + 27, 1, 0x0202)
                        until(lambda: profile_value(database, "private_mode") is True, restarted)
                        time.sleep(0.1)  # Let the desktop process the save reply before the second click.
                        send(shell, WM_APP + 27, 1, 0x0202)
                        until(lambda: profile_value(database, "private_mode") is False, restarted)
                        result["tray_private_toggle_verified"] = True
                    send(shell, WM_CLOSE, 1)
                    restarted.wait(timeout=5)
                finally:
                    restarted.close()
                if exercise_tray_copy and result["tray_toggle_verified"]:
                    latest = prepare_tray_copy(database)
                    background = launch("--panel")
                    try:
                        shell = until(lambda: find_shell(background), background)

                        def visible_rookieclip_windows():
                            quick = find_quick(background)
                            return {
                                hwnd for hwnd, (_, title) in windows_on(desktop, background).items()
                                if (hwnd == quick or title == "RookieClip") and visible(hwnd)
                            }

                        previously_visible = visible_rookieclip_windows()
                        send(shell, WM_APP + 27, 1, 0x0202)
                        until(lambda: clipboard_text() == latest, background)
                        time.sleep(0.2)
                        if visible_rookieclip_windows() != previously_visible:
                            raise AssertionError("status icon copy changed the visible RookieClip windows")
                        result["tray_copy_latest_verified"] = True
                        send(shell, WM_CLOSE, 1)
                        background.wait(timeout=5)
                    finally:
                        background.close()
        finally:
            process.close()
            if private_desktop:
                close_desktop(desktop)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--repetitions", type=int, default=50)
    parser.add_argument("--idle-seconds", type=float, default=15)
    parser.add_argument("--private-desktop", action="store_true")
    parser.add_argument("--exercise-slint", action="store_true",
                        help="also verify resizing, saving settings and closing a visible panel with the hotkey")
    parser.add_argument("--exercise-tray-copy", action="store_true",
                        help="also verify background copy using the current desktop clipboard")
    parser.add_argument("--search-rows", type=int, default=0,
                        help="measure Chinese CLI search with this many synthetic rows")
    parser.add_argument("--gpu", action="store_true",
                        help="sample process GPU Engine counters with a static and scrolling panel")
    args = parser.parse_args()
    if args.repetitions < 1 or args.idle_seconds <= 0 or args.search_rows < 0:
        parser.error("repetitions and idle seconds must be positive, and search rows nonnegative")
    if args.gpu and args.search_rows < 51:
        parser.error("--gpu requires --search-rows of at least 51")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    set_dpi_context = api(user, "SetProcessDpiAwarenessContext", win.BOOL, win.HANDLE)
    set_dpi_context(ctypes.c_void_p(-4))
    result = measure(args.executable.resolve(strict=True), args.repetitions, args.idle_seconds,
                     args.output.parent.resolve(), args.private_desktop,
                     args.exercise_slint or args.exercise_tray_copy,
                     args.search_rows, args.gpu, args.exercise_tray_copy)
    args.output.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(args.output)


if __name__ == "__main__":
    main()
