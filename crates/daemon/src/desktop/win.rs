use std::io;
use std::mem::size_of;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, GetMonitorInfoW, GetSysColorBrush, MonitorFromPoint, SetBkMode,
    CLIP_DEFAULT_PRECIS, COLOR_WINDOW, DEFAULT_CHARSET, DEFAULT_QUALITY, HDC, HFONT, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

pub(super) const COMMAND: u32 = WM_APP + 11;
pub(super) const CLOSE: u32 = WM_APP + 12;
pub(super) const RESIZE: u32 = WM_APP + 13;
pub(super) const SEARCH: i32 = 101;
pub(super) const LIST: i32 = 102;
pub(super) const ACTION: i32 = 103;
const TITLE: i32 = 104;
const STATUS: i32 = 105;
const EM_SETCUEBANNER: u32 = 0x1501;
const EM_SETLIMITTEXT: u32 = 0x00c5;
const MIN_WIDTH: i32 = 360;
const MIN_HEIGHT: i32 = 300;

pub(super) struct View {
    pub hwnd: HWND,
    pub search: HWND,
    pub list: HWND,
    pub status: HWND,
    pub action: HWND,
    title: HWND,
    fonts: [HFONT; 2],
}

pub(super) fn register() -> windows::core::Result<HINSTANCE> {
    let instance = HINSTANCE(unsafe { GetModuleHandleW(PCWSTR::null())? }.0);
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        hbrBackground: unsafe { GetSysColorBrush(COLOR_WINDOW) },
        lpszClassName: w!("RookieClip.Desktop.v1"),
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(instance)
}

impl View {
    pub(super) fn new(instance: HINSTANCE, quick: bool) -> windows::core::Result<Self> {
        let (caption, heading, action, width, height, extended, style) = if quick {
            (
                w!("RookieClip 快捷面板"),
                w!("剪贴板历史"),
                w!("打开历史"),
                480,
                394,
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                WS_POPUP | WS_BORDER,
            )
        } else {
            (
                w!("RookieClip 剪贴板历史"),
                w!("剪贴板历史"),
                w!("复制选中项"),
                680,
                535,
                WS_EX_APPWINDOW,
                WS_OVERLAPPEDWINDOW,
            )
        };
        let hwnd = unsafe {
            CreateWindowExW(
                extended,
                w!("RookieClip.Desktop.v1"),
                caption,
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                width,
                height,
                None,
                None,
                Some(instance),
                None,
            )?
        };
        let child = |class, label, extended, style, id| unsafe {
            CreateWindowExW(
                extended,
                class,
                label,
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                0,
                0,
                Some(hwnd),
                Some(HMENU(id as usize as *mut _)),
                Some(instance),
                None,
            )
        };
        let create = || -> windows::core::Result<Self> {
            let title = child(
                w!("STATIC"),
                heading,
                WINDOW_EX_STYLE(0),
                WINDOW_STYLE(0),
                TITLE,
            )?;
            let search = child(
                w!("EDIT"),
                w!(""),
                WS_EX_CLIENTEDGE,
                WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                SEARCH,
            )?;
            let list = child(
                w!("LISTBOX"),
                w!(""),
                WS_EX_CLIENTEDGE,
                WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE((LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32),
                LIST,
            )?;
            let status = child(
                w!("STATIC"),
                w!(""),
                WINDOW_EX_STYLE(0),
                WINDOW_STYLE(0),
                STATUS,
            )?;
            let action = child(w!("BUTTON"), action, WINDOW_EX_STYLE(0), WS_TABSTOP, ACTION)?;
            let view = Self {
                hwnd,
                search,
                list,
                status,
                action,
                title,
                fonts: [HFONT::default(); 2],
            };
            unsafe {
                SendMessageW(
                    search,
                    EM_SETCUEBANNER,
                    Some(WPARAM(1)),
                    Some(LPARAM(w!("搜索历史，支持中文").0 as isize)),
                );
                SendMessageW(search, EM_SETLIMITTEXT, Some(WPARAM(256)), None);
            }
            Ok(view)
        };
        match create() {
            Ok(mut view) => {
                view.scale_fonts();
                view.layout();
                Ok(view)
            }
            Err(error) => {
                let _ = unsafe { DestroyWindow(hwnd) };
                Err(error)
            }
        }
    }

    pub(super) fn scale_fonts(&mut self) {
        let font = |height, weight| unsafe {
            CreateFontW(
                -scale(self.hwnd, height),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                DEFAULT_QUALITY,
                0,
                w!("Segoe UI"),
            )
        };
        let new = [font(23, 600), font(16, 400)];
        unsafe {
            SendMessageW(
                self.title,
                WM_SETFONT,
                Some(WPARAM(new[0].0 as usize)),
                Some(LPARAM(1)),
            );
            for control in [self.search, self.list, self.status, self.action] {
                SendMessageW(
                    control,
                    WM_SETFONT,
                    Some(WPARAM(new[1].0 as usize)),
                    Some(LPARAM(1)),
                );
            }
            for old in std::mem::replace(&mut self.fonts, new) {
                if !old.is_invalid() {
                    let _ = DeleteObject(old.into());
                }
            }
        }
    }

    pub(super) fn layout(&self) {
        let mut bounds = RECT::default();
        if unsafe { GetClientRect(self.hwnd, &mut bounds) }.is_err() {
            return;
        }
        let s = |value| scale(self.hwnd, value);
        let margin = s(18);
        let width = (bounds.right - 2 * margin).max(1);
        let bottom = (bounds.bottom - s(52)).max(s(130));
        let button_width = s(118);
        let place = |hwnd, left, top, width, height| {
            let _ = unsafe { MoveWindow(hwnd, left, top, width, height, true) };
        };
        place(self.title, margin, s(14), width, s(33));
        place(self.search, margin, s(54), width, s(34));
        place(self.list, margin, s(100), width, bottom - s(100));
        place(
            self.status,
            margin,
            bottom + s(12),
            (width - button_width - s(10)).max(1),
            s(28),
        );
        place(
            self.action,
            margin + width - button_width,
            bottom + s(8),
            button_width,
            s(32),
        );
    }

    pub(super) fn show_near_cursor(&self) {
        let mut point = POINT::default();
        let _ = unsafe { GetCursorPos(&mut point) };
        let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            let margin = scale(self.hwnd, 16);
            let work = info.rcWork;
            let width = scale(self.hwnd, 480).min((work.right - work.left - margin * 2).max(1));
            let height = scale(self.hwnd, 394).min((work.bottom - work.top - margin * 2).max(1));
            let _ = unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    work.right - width - margin,
                    work.bottom - height - margin,
                    width,
                    height,
                    SWP_NOACTIVATE,
                )
            };
        }
    }

    pub(super) fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.search));
        }
    }

    pub(super) fn status(&self, message: &str) {
        set_text(self.status, message);
    }

    pub(super) fn set_rows(&self, rows: impl IntoIterator<Item = String>, selection: usize) {
        unsafe {
            SendMessageW(self.list, WM_SETREDRAW, Some(WPARAM(0)), None);
            SendMessageW(self.list, LB_RESETCONTENT, None, None);
            for row in rows {
                let row = wide(&row);
                SendMessageW(
                    self.list,
                    LB_ADDSTRING,
                    None,
                    Some(LPARAM(row.as_ptr() as isize)),
                );
            }
            SendMessageW(self.list, LB_SETCURSEL, Some(WPARAM(selection)), None);
            SendMessageW(self.list, WM_SETREDRAW, Some(WPARAM(1)), None);
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.list), None, true);
        }
    }

    pub(super) fn selection(&self) -> Option<usize> {
        let result = unsafe { SendMessageW(self.list, LB_GETCURSEL, None, None).0 };
        usize::try_from(result).ok()
    }

    pub(super) fn select(&self, index: usize) {
        unsafe { SendMessageW(self.list, LB_SETCURSEL, Some(WPARAM(index)), None) };
    }
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            for font in self.fonts {
                if !font.is_invalid() {
                    let _ = DeleteObject(font.into());
                }
            }
        }
    }
}

pub(super) fn text(hwnd: HWND) -> String {
    let mut wide = [0u16; 257];
    let length = unsafe { GetWindowTextW(hwnd, &mut wide) }.max(0) as usize;
    String::from_utf16_lossy(&wide[..length])
}

pub(super) fn set_text(hwnd: HWND, text: &str) {
    let text = wide(text);
    let _ = unsafe { SetWindowTextW(hwnd, PCWSTR(text.as_ptr())) };
}

pub(super) fn root(hwnd: HWND) -> HWND {
    unsafe { GetAncestor(hwnd, GA_ROOT) }
}

pub(super) fn last_error(message: &str) -> io::Error {
    io::Error::other(format!(
        "{message}: {}",
        windows::core::Error::from_thread()
    ))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16()
        .map(|unit| if unit == 0 { 0xfffd } else { unit })
        .chain(std::iter::once(0))
        .collect()
}

fn scale(hwnd: HWND, pixels: i32) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    (pixels * dpi as i32 + 48) / 96
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let _ = PostMessageW(Some(hwnd), COMMAND, wparam, lparam);
        }
        WM_CLOSE => {
            let _ = PostMessageW(Some(hwnd), CLOSE, WPARAM(0), LPARAM(0));
        }
        WM_SIZE => {
            let _ = PostMessageW(Some(hwnd), RESIZE, WPARAM(0), LPARAM(0));
        }
        WM_DPICHANGED => {
            let bounds = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = PostMessageW(Some(hwnd), RESIZE, WPARAM(1), LPARAM(0));
        }
        WM_GETMINMAXINFO => {
            let limits = &mut *(lparam.0 as *mut MINMAXINFO);
            limits.ptMinTrackSize.x = scale(hwnd, MIN_WIDTH);
            limits.ptMinTrackSize.y = scale(hwnd, MIN_HEIGHT);
        }
        WM_CTLCOLORSTATIC => {
            SetBkMode(HDC(wparam.0 as *mut _), TRANSPARENT);
            return LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize);
        }
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    LRESULT(0)
}
