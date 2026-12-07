//! The desktop management window has one navigation level. History and sync
//! keep their native controls within the shared workspace.

use std::cell::Cell;
use std::mem::size_of;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETFOCUS,
    NIN_SELECT, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::{theme, win};

pub const FIRST_TAB: i32 = 300;
const TRAY_CALLBACK: u32 = WM_APP + 27;
pub const TRAY: u32 = WM_APP + 28;
pub const TRAY_RECREATE: u32 = WM_APP + 29;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
const TRAY_SETTINGS: u32 = 321;
const TRAY_STARTUP: u32 = 322;
const TRAY_EXIT: u32 = 323;
const CLASS: PCWSTR = w!("RookieClip.Workspace.v1");
const LABELS: [&str; 6] = ["历史记录", "同步", "常规", "储存", "隐私", "关于"];
const BAR: i32 = 55;
const SYSTEM_EXIT: u32 = 0x7710;

pub enum TrayEvent {
    Open,
    Menu,
}

pub enum TrayCommand {
    Settings,
    Startup,
    Exit,
}

pub struct Shell {
    pub hwnd: HWND,
    state: Box<Surface>,
    tray: bool,
}

struct Surface {
    hwnd: HWND,
    nav: [HWND; 6],
    children: Cell<[HWND; 3]>,
    section: Cell<usize>,
    font: Cell<HFONT>,
    taskbar_created: u32,
}

impl Shell {
    pub fn new(instance: HINSTANCE) -> windows::core::Result<Self> {
        let icon = super::brand::app_icon(32)?;
        let register = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc),
            hInstance: instance,
            hIcon: icon,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
            lpszClassName: CLASS,
            ..Default::default()
        };
        if unsafe { RegisterClassW(&register) } == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW | WS_EX_TOPMOST,
                CLASS,
                w!("RookieClip"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                820,
                720,
                None,
                None,
                Some(instance),
                None,
            )?
        };
        let result = (|| -> windows::core::Result<Self> {
            let mut nav = [HWND::default(); 6];
            for (index, (handle, label)) in nav.iter_mut().zip(LABELS).enumerate() {
                let text = win::wide(label);
                *handle = win::make_control(
                    hwnd,
                    instance,
                    w!("BUTTON"),
                    PCWSTR(text.as_ptr()),
                    WS_TABSTOP | win::OWNER_BUTTON,
                    FIRST_TAB + index as i32,
                )?;
            }
            let state = Box::new(Surface {
                hwnd,
                nav,
                children: Cell::new([HWND::default(); 3]),
                section: Cell::new(0),
                font: Cell::new(theme::font(hwnd, 14, 600)),
                taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            });
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&*state as *const Surface) as isize) };
            let menu = unsafe { GetSystemMenu(hwnd, false) };
            if !menu.0.is_null() {
                unsafe {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                    let _ =
                        AppendMenuW(menu, MF_STRING, SYSTEM_EXIT as usize, w!("退出 RookieClip"));
                }
            }
            let tray = add_tray(hwnd);
            state.layout();
            Ok(Self { hwnd, state, tray })
        })();
        if result.is_err() {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        result
    }

    pub fn has_tray(&self) -> bool {
        self.tray
    }

    pub fn recreate_tray(&mut self) {
        self.tray = add_tray(self.hwnd);
    }

    pub fn attach(&self, history: HWND, sync: HWND, settings: HWND) {
        self.state.children.set([history, sync, settings]);
        self.show_section(0);
    }

    pub fn section(&self) -> usize {
        self.state.section.get()
    }

    pub fn show_section(&self, index: usize) {
        self.state.section.set(index);
        self.state.layout();
        self.refresh();
    }

    pub fn refresh(&self) {
        win::invalidate_family(self.hwnd);
    }

    pub fn refresh_scale(&self) {
        self.state.update_font();
        self.state.layout();
    }

    pub fn nav_controls(&self) -> impl Iterator<Item = HWND> {
        self.state.nav.into_iter()
    }

    pub fn nav_control(&self, index: usize) -> HWND {
        self.state.nav[index]
    }

    pub fn nav_button(&self, hwnd: HWND) -> Option<usize> {
        self.state.nav.iter().position(|item| *item == hwnd)
    }

    pub fn set_topmost(&self, enabled: bool) -> bool {
        unsafe {
            SetWindowPos(
                self.hwnd,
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

    pub fn tray_event(&self, value: LPARAM) -> Option<TrayEvent> {
        self.tray.then(|| decode_tray_event(value)).flatten()
    }

    pub fn tray_menu(&self, startup: bool, startup_ready: bool) -> Option<TrayCommand> {
        unsafe {
            let menu = tray_items(startup, startup_ready).ok()?;
            let mut mouse = POINT::default();
            let _ = GetCursorPos(&mut mouse);
            let _ = SetForegroundWindow(self.hwnd);
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                mouse.x,
                mouse.y,
                None,
                self.hwnd,
                None,
            )
            .0;
            let _ = DestroyMenu(menu);
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            match command as u32 {
                TRAY_SETTINGS => Some(TrayCommand::Settings),
                TRAY_STARTUP => Some(TrayCommand::Startup),
                TRAY_EXIT => Some(TrayCommand::Exit),
                _ => {
                    let _ = Shell_NotifyIconW(NIM_SETFOCUS, &notice(self.hwnd));
                    None
                }
            }
        }
    }
}

fn decode_tray_event(value: LPARAM) -> Option<TrayEvent> {
    // Explorer may pack the icon ID into the high word of the callback.
    match value.0 as u32 & 0xffff {
        WM_LBUTTONUP | NIN_SELECT | NIN_KEYSELECT => Some(TrayEvent::Open),
        WM_RBUTTONUP | WM_CONTEXTMENU => Some(TrayEvent::Menu),
        _ => None,
    }
}

fn tray_items(startup: bool, startup_ready: bool) -> windows::core::Result<HMENU> {
    let menu = unsafe { CreatePopupMenu()? };
    let checked = if startup { MF_CHECKED } else { MF_UNCHECKED };
    let available = if startup_ready { MF_ENABLED } else { MF_GRAYED };
    let added = unsafe {
        AppendMenuW(menu, MF_STRING, TRAY_SETTINGS as usize, w!("设置"))
            .and_then(|()| {
                AppendMenuW(
                    menu,
                    MF_STRING | checked | available,
                    TRAY_STARTUP as usize,
                    w!("开机自启动"),
                )
            })
            .and_then(|()| AppendMenuW(menu, MF_STRING, TRAY_EXIT as usize, w!("退出")))
    };
    if let Err(error) = added {
        let _ = unsafe { DestroyMenu(menu) };
        return Err(error);
    }
    Ok(menu)
}

impl Surface {
    fn update_font(&self) {
        let old = self.font.replace(theme::font(self.hwnd, 14, 600));
        let _ = unsafe { DeleteObject(old.into()) };
    }

    fn layout(&self) {
        let (width, height) = win::client_size(self.hwnd);
        if width <= 0 || height <= 0 {
            return;
        }
        let left = if width < 460 { 10 } else { 20 };
        let gap = 3;
        let usable = (width - 2 * left - gap * 5).min(720);
        let lead = (usable / 6 + 15).max(62);
        let rest = (usable - lead) / 5;
        let mut positions = Vec::with_capacity(9);
        for (index, handle) in self.nav.into_iter().enumerate() {
            let (x, w) = if index == 0 {
                (left, lead)
            } else {
                (left + lead + gap + (index as i32 - 1) * (rest + gap), rest)
            };
            positions.push((handle, [x, 10, w, 34]));
        }
        let index = self.section.get().min(2);
        let children = self.children.get();
        for (i, child) in children.into_iter().enumerate() {
            if child.0.is_null() {
                continue;
            }
            let visible = unsafe { GetWindowLongPtrW(child, GWL_STYLE) } as u32 & WS_VISIBLE.0 != 0;
            if i != index && visible {
                let _ = unsafe { ShowWindow(child, SW_HIDE) };
            }
            positions.push((child, [0, BAR, width, (height - BAR).max(1)]));
        }
        win::layout_batch(self.hwnd, &positions);
        let active = children[index];
        if !active.0.is_null()
            && unsafe { GetWindowLongPtrW(active, GWL_STYLE) } as u32 & WS_VISIBLE.0 == 0
        {
            let _ = unsafe { ShowWindow(active, SW_SHOWNA) };
        }
    }
}

fn notice(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

fn add_tray(hwnd: HWND) -> bool {
    let Ok(icon) = super::brand::app_icon(16) else {
        return false;
    };
    let mut notify = notice(hwnd);
    notify.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    notify.uCallbackMessage = TRAY_CALLBACK;
    notify.hIcon = icon;
    for (slot, unit) in notify.szTip.iter_mut().zip("RookieClip".encode_utf16()) {
        *slot = unit;
    }
    unsafe { Shell_NotifyIconW(NIM_ADD, &notify) }.as_bool()
}

impl Drop for Shell {
    fn drop(&mut self) {
        unsafe {
            if self.has_tray() {
                let _ = Shell_NotifyIconW(NIM_DELETE, &notice(self.hwnd));
            }
            let _ = DestroyWindow(self.hwnd);
            let _ = DeleteObject(self.state.font.get().into());
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let state = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Surface).as_ref();
    match msg {
        TRAY_CALLBACK => {
            // Explorer can send this directly to the window procedure, bypassing
            // GetMessage. Open panels and menus through the application loop.
            let _ = PostMessageW(Some(hwnd), TRAY, wparam, lparam);
        }
        _ if state.is_some_and(|surface| {
            surface.taskbar_created != 0 && msg == surface.taskbar_created
        }) =>
        {
            let _ = PostMessageW(Some(hwnd), TRAY_RECREATE, WPARAM(0), LPARAM(0));
        }
        WM_COMMAND => {
            let _ = PostMessageW(Some(hwnd), win::COMMAND, wparam, lparam);
        }
        WM_SYSCOMMAND if wparam.0 as u32 & 0xfff0 == SYSTEM_EXIT => {
            let _ = PostMessageW(Some(hwnd), win::CLOSE, WPARAM(1), LPARAM(0));
        }
        WM_CLOSE => {
            let _ = PostMessageW(Some(hwnd), win::CLOSE, WPARAM(0), LPARAM(0));
        }
        WM_SIZE | WM_SHOWWINDOW if state.is_some() => {
            if msg != WM_SIZE || wparam.0 != SIZE_MINIMIZED as usize {
                state.unwrap().layout();
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        WM_DPICHANGED if state.is_some() && lparam.0 != 0 => {
            let state = state.unwrap();
            state.update_font();
            let r = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            state.layout();
        }
        WM_GETMINMAXINFO if lparam.0 != 0 => {
            let _ = DefWindowProcW(hwnd, msg, wparam, lparam);
            let (w, h) = win::full_size(hwnd, 345, 345, win::window_dpi(hwnd));
            (*(lparam.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: w, y: h };
        }
        WM_DRAWITEM if state.is_some() && lparam.0 != 0 => {
            let state = state.unwrap();
            let item = &*(lparam.0 as *const DRAWITEMSTRUCT);
            let role = if item.CtlID as i32 == FIRST_TAB + state.section.get() as i32 {
                theme::Button::Selected
            } else {
                theme::Button::Text
            };
            theme::button(hwnd, item, state.font.get(), role, theme::Theme::system());
            return LRESULT(1);
        }
        WM_ERASEBKGND if state.is_some() => return LRESULT(1),
        WM_PAINT if state.is_some() => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let colors = theme::Theme::system();
            theme::fill(dc, ps.rcPaint, colors.base);
            let (w, _) = win::client_size(hwnd);
            let y = win::scale(hwnd, BAR) - 1;
            theme::fill(
                dc,
                RECT {
                    left: 0,
                    top: y,
                    right: win::scale(hwnd, w),
                    bottom: y + 1,
                },
                colors.line,
            );
            let _ = EndPaint(hwnd, &ps);
        }
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tray_tests {
    use super::*;

    #[test]
    fn recognizes_direct_mouse_and_packed_shell_notifications() {
        for event in [WM_LBUTTONUP, NIN_SELECT, NIN_KEYSELECT] {
            assert!(matches!(
                decode_tray_event(LPARAM((0x10000 | event) as isize)),
                Some(TrayEvent::Open)
            ));
        }
        for event in [WM_RBUTTONUP, WM_CONTEXTMENU] {
            assert!(matches!(
                decode_tray_event(LPARAM(event as isize)),
                Some(TrayEvent::Menu)
            ));
        }
        assert!(decode_tray_event(LPARAM(WM_MOUSEMOVE as isize)).is_none());
    }

    #[test]
    fn menu_contains_settings_startup_and_exit_in_that_order() -> windows::core::Result<()> {
        for enabled in [false, true] {
            let menu = tray_items(enabled, true)?;
            let (count, ids, state) = unsafe {
                let result = (
                    GetMenuItemCount(Some(menu)),
                    std::array::from_fn::<_, 3, _>(|index| GetMenuItemID(menu, index as i32)),
                    GetMenuState(menu, TRAY_STARTUP, MF_BYCOMMAND),
                );
                DestroyMenu(menu)?;
                result
            };
            assert_eq!(count, 3);
            assert_eq!(ids, [TRAY_SETTINGS, TRAY_STARTUP, TRAY_EXIT]);
            assert_eq!(state & MF_CHECKED.0 != 0, enabled);
        }
        Ok(())
    }
}
