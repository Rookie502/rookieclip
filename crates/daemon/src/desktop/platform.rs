//! Windows integration for the Slint windows and the background tray receiver.

use std::io;
use std::mem::size_of;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_COMPSTR,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

pub(super) const QUICK_SIZE: u32 = WM_APP + 31;
pub(super) const QUICK_WHEEL: u32 = WM_APP + 32;

pub(super) fn hwnd(window: &slint::Window) -> io::Result<HWND> {
    let handle = window.window_handle();
    match handle.window_handle().map_err(io::Error::other)?.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut _)),
        _ => Err(io::Error::other("RookieClip requires a Win32 window")),
    }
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
                    _ => HTCLIENT as u32,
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
        WM_MOUSEWHEEL => {
            let _ = PostMessageW(
                Some(HWND(receiver as *mut _)),
                QUICK_WHEEL,
                wparam,
                LPARAM(0),
            );
            return LRESULT(0);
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

pub(super) fn composing(hwnd: HWND) -> bool {
    unsafe {
        let context = ImmGetContext(hwnd);
        if context.0.is_null() {
            return false;
        }
        let size = ImmGetCompositionStringW(context, GCS_COMPSTR, None, 0);
        let _ = ImmReleaseContext(hwnd, context);
        size > 0
    }
}
