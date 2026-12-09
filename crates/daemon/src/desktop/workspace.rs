//! Hidden top-level Win32 window for Explorer broadcasts, tray and global hotkeys.

use std::mem::size_of;
use std::sync::mpsc::{self, Receiver, Sender};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETFOCUS,
    NIN_SELECT, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::platform::{self, WindowHandle, QUICK_SIZE, QUICK_WHEEL};
use super::{focus::Target, Hotkey};

const HOTKEY_ID: i32 = 1;
const TRAY_CALLBACK: u32 = WM_APP + 27;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
const TRAY_SETTINGS: u32 = 321;
const TRAY_STARTUP: u32 = 322;
const TRAY_EXIT: u32 = 323;
const CLASS: PCWSTR = w!("RookieClip.Tray.v2");

pub enum TrayEvent {
    Open,
    Menu,
}

pub enum TrayCommand {
    Settings,
    Startup,
    Exit,
}

pub enum Event {
    Hotkey,
    Tray(LPARAM),
    Recreate,
    QuickSize,
    QuickWheel(i16),
    Exit,
}

pub struct Shell {
    hwnd: HWND,
    pub events: Receiver<Event>,
    _surface: Box<Surface>,
    tray: bool,
    hotkey: bool,
}

struct Surface {
    tx: Sender<Event>,
    taskbar_created: u32,
}

impl Shell {
    pub fn new() -> windows::core::Result<Self> {
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
        let register = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if unsafe { RegisterClassW(&register) } == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CLASS,
                w!("RookieClip 托盘"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?
        };
        let (tx, events) = mpsc::channel();
        let surface = Box::new(Surface {
            tx,
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        });
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&*surface as *const Surface) as isize) };
        Ok(Self {
            hwnd,
            events,
            _surface: surface,
            tray: add_tray(hwnd),
            hotkey: false,
        })
    }

    pub fn register_hotkey(&mut self, key: Hotkey) -> bool {
        self.hotkey = unsafe {
            RegisterHotKey(
                Some(self.hwnd),
                HOTKEY_ID,
                HOT_KEY_MODIFIERS(key.modifiers) | MOD_NOREPEAT,
                key.key,
            )
        }
        .is_ok();
        self.hotkey
    }

    pub fn clear_hotkey(&mut self) {
        if self.hotkey {
            let _ = unsafe { UnregisterHotKey(Some(self.hwnd), HOTKEY_ID) };
            self.hotkey = false;
        }
    }

    pub fn owns_target(&self, target: Target) -> bool {
        target.is_window(self.hwnd)
    }

    pub fn configure_quick(&self, window: WindowHandle) -> std::io::Result<()> {
        platform::configure_quick(window, self.hwnd)
    }

    pub fn has_tray(&self) -> bool {
        self.tray
    }

    pub fn recreate_tray(&mut self) {
        self.tray = add_tray(self.hwnd);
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
        self.clear_hotkey();
        unsafe {
            if self.has_tray() {
                let _ = Shell_NotifyIconW(NIM_DELETE, &notice(self.hwnd));
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let state = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Surface).as_ref();
    if let Some(state) = state {
        let event = match msg {
            TRAY_CALLBACK => Some(Event::Tray(lparam)),
            WM_HOTKEY if wparam.0 == HOTKEY_ID as usize => Some(Event::Hotkey),
            QUICK_SIZE => Some(Event::QuickSize),
            QUICK_WHEEL => Some(Event::QuickWheel((wparam.0 >> 16) as i16)),
            WM_CLOSE => Some(Event::Exit),
            _ if state.taskbar_created != 0 && msg == state.taskbar_created => {
                Some(Event::Recreate)
            }
            _ => None,
        };
        if let Some(event) = event {
            let _ = state.tx.send(event);
            return LRESULT(0);
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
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
