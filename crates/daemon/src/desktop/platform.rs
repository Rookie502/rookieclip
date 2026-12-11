//! Windows integration for the Slint windows and the background tray receiver.

use rookieclip_core::config::{Appearance, Preferences};
use std::io;
use std::mem::size_of;
use windows::core::{w, BOOL, PCWSTR};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_DWORD,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_COMPSTR,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use rookieclip_daemon::windows_shell::QUICK_SIZE;

pub(super) type WindowHandle = HWND;
pub(super) const PLATFORM_NAME: &str = "Windows";
pub(super) const TRAY_CLICK_DESCRIPTION: &str = "Windows 托盘图标";
pub(super) const HOTKEY_EXAMPLE: &str = "例如 Alt+Shift+V";
pub(super) const IGNORED_APPS_EXAMPLE: &str = "填写进程文件名，以逗号分隔，例如 example.exe";
pub(super) const QUICK_HINT: &str = "↑ ↓ 选择   Enter 粘贴   Ctrl+Enter 复制";
pub(super) const MANUAL_PASTE: &str = "已复制，请在原窗口手动 Ctrl+V";

pub(super) fn prepare() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mut attached = [0; 2];
        if GetConsoleProcessList(&mut attached) == 1 {
            let console = GetConsoleWindow();
            if !console.0.is_null() {
                let _ = ShowWindow(console, SW_HIDE);
            }
        }
    }
}

pub(super) fn apply_appearance(appearance: Appearance) -> bool {
    match appearance {
        Appearance::Light => false,
        Appearance::Dark => true,
        Appearance::System => effective_dark(),
    }
}

pub(super) fn effective_dark() -> bool {
    windows_uses_dark_theme(w!("AppsUseLightTheme"))
}

pub(super) fn reduce_motion() -> bool {
    let mut enabled = BOOL(0);
    let _ = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut enabled).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
        )
    };
    !enabled.as_bool()
}

fn windows_uses_dark_theme(setting: PCWSTR) -> bool {
    let mut light = 1u32;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            setting,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut light as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok() && light == 0
}

pub(super) fn handle(window: &slint::Window) -> io::Result<WindowHandle> {
    let handle = window.window_handle();
    match handle.window_handle().map_err(io::Error::other)?.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut _)),
        _ => Err(io::Error::other("RookieClip requires a Win32 window")),
    }
}

pub(super) fn visible(window: WindowHandle) -> bool {
    unsafe { IsWindowVisible(window) }.as_bool()
}

pub(super) fn is_active(window: WindowHandle) -> bool {
    unsafe { GetForegroundWindow() == window }
}

pub(super) fn show_inactive(window: WindowHandle) {
    let _ = unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
}

pub(super) fn display_hotkey(text: &str) -> String {
    text.to_owned()
}

pub(super) use display_hotkey as editable_hotkey;

pub(super) fn startup_supported() -> bool {
    true
}

pub(super) fn startup_needs_approval() -> bool {
    false
}

pub(super) fn open_path(window: &slint::Window, target: &str) -> bool {
    let path = wide(target);
    let result = unsafe {
        ShellExecuteW(
            handle(window).ok(),
            w!("open"),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    result.0 as isize > 32
}

pub(super) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub(super) fn root(hwnd: HWND) -> HWND {
    unsafe { GetAncestor(hwnd, GA_ROOT) }
}

pub(super) fn topmost(hwnd: HWND, enabled: bool) -> bool {
    unsafe {
        SetWindowPos(
            hwnd,
            Some(if enabled {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            }),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    }
    .is_ok()
}

pub(super) fn activate(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

pub(super) fn configure_quick(hwnd: HWND, receiver: HWND) -> io::Result<()> {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        SetWindowLongPtrW(hwnd, GWL_STYLE, (style | WS_THICKFRAME.0) as isize);
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            ((style & !WS_EX_APPWINDOW.0) | WS_EX_TOOLWINDOW.0) as isize,
        );
        if !SetWindowSubclass(hwnd, Some(quick_proc), 1, receiver.0 as usize).as_bool() {
            return Err(io::Error::other(
                "could not install the quick panel resize handler",
            ));
        }
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )
        .map_err(io::Error::other)?;
    }
    Ok(())
}

unsafe extern "system" fn quick_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    receiver: usize,
) -> LRESULT {
    match msg {
        WM_NCCALCSIZE => return LRESULT(0),
        WM_NCHITTEST => {
            let mut window = RECT::default();
            if GetWindowRect(hwnd, &mut window).is_ok() {
                let x = lparam.0 as i16 as i32;
                let y = (lparam.0 >> 16) as i16 as i32;
                let border = ((GetDpiForWindow(hwnd).max(96) * 6) / 96) as i32;
                let horizontal = if x < window.left + border {
                    -1
                } else if x >= window.right - border {
                    1
                } else {
                    0
                };
                let vertical = if y < window.top + border {
                    -1
                } else if y >= window.bottom - border {
                    1
                } else {
                    0
                };
                let hit = match (horizontal, vertical) {
                    (-1, -1) => HTTOPLEFT,
                    (0, -1) => HTTOP,
                    (1, -1) => HTTOPRIGHT,
                    (-1, 0) => HTLEFT,
                    (1, 0) => HTRIGHT,
                    (-1, 1) => HTBOTTOMLEFT,
                    (0, 1) => HTBOTTOM,
                    (1, 1) => HTBOTTOMRIGHT,
                    _ => HTCLIENT,
                };
                return LRESULT(hit as isize);
            }
        }
        WM_EXITSIZEMOVE => {
            let _ = PostMessageW(
                Some(HWND(receiver as *mut _)),
                QUICK_SIZE,
                WPARAM(0),
                LPARAM(0),
            );
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(quick_proc), id);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

pub(super) fn position_quick(window: &slint::Window, size: (i32, i32)) {
    let mut point = POINT::default();
    let mut screen = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GetCursorPos(&mut point);
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut screen).as_bool() {
            return;
        }
        let mut dpi = 96;
        let mut y_dpi = 96;
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut y_dpi);
        let scale = |value: i32| (value * dpi as i32 + 48) / 96;
        let work = screen.rcWork;
        let margin = scale(18);
        let width = scale(size.0).min((work.right - work.left - 2 * margin).max(1));
        let height = scale(size.1).min((work.bottom - work.top - 2 * margin).max(1));
        let x = work.right - width - margin;
        let y = work.bottom - height - margin;
        window.set_position(slint::PhysicalPosition::new(x, y));
        window.set_size(slint::PhysicalSize::new(width as u32, height as u32));
    }
}

pub(super) fn quick_size(hwnd: HWND) -> Option<(i32, i32)> {
    let mut rect = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rect) }.ok()?;
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(1) as i32;
    let logical = |px: i32| (px * 96 + dpi / 2) / dpi;
    Some((logical(rect.right), logical(rect.bottom)))
}

pub(super) fn composing() -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        let context = ImmGetContext(hwnd);
        if context.0.is_null() {
            return false;
        }
        let size = ImmGetCompositionStringW(context, GCS_COMPSTR, None, 0);
        let _ = ImmReleaseContext(hwnd, context);
        size > 0
    }
}
pub(super) fn set_startup(prefs: &Preferences) -> rookieclip_core::Result<()> {
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let name = w!("RookieClip");
    if prefs.start_on_login {
        let exe = std::env::current_exe()?;
        let mode = if prefs.start_hidden {
            "--panel"
        } else {
            "--ui"
        };
        let command = rookieclip_daemon::resident::startup_command(mode)
            .unwrap_or_else(|| format!("\"{}\" {mode}", exe.display()));
        let bytes = wide(&command);
        let size = (bytes.len() * size_of::<u16>()) as u32;
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                name,
                REG_SZ.0,
                Some(bytes.as_ptr().cast()),
                size,
            )
        }
        .ok()?;
    } else {
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, name) };
        if status != ERROR_FILE_NOT_FOUND {
            status.ok()?;
        }
    }
    Ok(())
}
