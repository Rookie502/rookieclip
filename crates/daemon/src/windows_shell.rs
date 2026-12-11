//! Hidden top-level Win32 window for Explorer broadcasts, tray and global hotkeys.

use std::cell::Cell;
use std::mem::size_of;
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIM_SETFOCUS, NIN_SELECT, NOTIFYICONDATAW, NOTIFY_ICON_MESSAGE,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::tray_menu::DarkMenu;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

pub const QUICK_SIZE: u32 = WM_APP + 31;
pub(crate) const HOST_ATTACH: u32 = WM_APP + 35;
pub(crate) const HOST_HOTKEY: u32 = WM_APP + 36;
pub const HOST_EVENT: u32 = WM_APP + 37;

const HOTKEY_ID: i32 = 1;
const TRAY_CALLBACK: u32 = WM_APP + 27;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
const TRAY_SETTINGS: u32 = 321;
const TRAY_STARTUP: u32 = 322;
const TRAY_EXIT: u32 = 323;
const TRAY_PRIVATE: u32 = 324;
const CLASS: PCWSTR = w!("RookieClip.Tray.v2");
const TRAY_ITEMS: [(u32, PCWSTR); 4] = [
    (TRAY_SETTINGS, w!("设置")),
    (TRAY_STARTUP, w!("开机自启动")),
    (TRAY_PRIVATE, w!("隐身模式")),
    (TRAY_EXIT, w!("退出")),
];

pub enum TrayEvent {
    Open,
    Menu,
}

#[derive(Clone, Copy)]
pub enum TrayCommand {
    Settings,
    Startup,
    Private,
    Exit,
}

pub enum Event {
    Hotkey,
    Tray(LPARAM),
    Recreate,
    QuickSize,
    Exit,
    AppearanceChanged,
    HostedAction(usize),
}

pub struct Shell {
    hwnd: HWND,
    pub events: Receiver<Event>,
    surface: Box<Surface>,
    tray: bool,
    tray_dark: bool,
    private: bool,
}

struct Surface {
    tx: Sender<Event>,
    taskbar_created: u32,
    dark_menu: Cell<*const DarkMenu>,
    thread_hotkey: bool,
    hotkey: Cell<Option<(i32, u32, u32)>>,
    expected_peer: Cell<Option<u32>>,
    peer: Cell<Option<(HWND, u32)>>,
}

impl Shell {
    pub fn new(with_tray: bool) -> windows::core::Result<Self> {
        Self::create(with_tray, false)
    }

    pub(crate) fn resident() -> windows::core::Result<Self> {
        Self::create(true, true)
    }

    fn create(with_tray: bool, thread_hotkey: bool) -> windows::core::Result<Self> {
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
            dark_menu: Cell::new(ptr::null()),
            thread_hotkey,
            hotkey: Cell::new(None),
            expected_peer: Cell::new(None),
            peer: Cell::new(None),
        });
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&*surface as *const Surface) as isize) };
        let tray_dark = tray_dark();
        Ok(Self {
            hwnd,
            events,
            surface,
            tray: with_tray && update_tray(hwnd, false, tray_dark, NIM_ADD),
            tray_dark,
            private: false,
        })
    }

    pub fn handle(&self) -> HWND {
        self.hwnd
    }

    pub(crate) fn expect_peer(&self, pid: Option<u32>) {
        if self.surface.expected_peer.replace(pid) != pid {
            self.surface.peer.set(None);
        }
    }

    pub(crate) fn peer(&self) -> Option<(HWND, u32)> {
        self.surface.peer.get()
    }

    pub fn register_hotkey(&self, modifiers: u32, key: u32) -> bool {
        replace_hotkey(
            self.surface.hotkey_target(self.hwnd),
            &self.surface.hotkey,
            modifiers,
            key,
        )
    }

    pub fn clear_hotkey(&self) {
        if let Some((id, _, _)) = self.surface.hotkey.take() {
            let _ = unsafe { UnregisterHotKey(self.surface.hotkey_target(self.hwnd), id) };
        }
    }

    pub(crate) fn is_thread_hotkey(&self, message: &MSG) -> bool {
        self.surface.thread_hotkey
            && message.hwnd.0.is_null()
            && message.message == WM_HOTKEY
            && self.surface.matches_key(message.wParam)
    }

    pub fn has_tray(&self) -> bool {
        self.tray
    }

    pub fn recreate_tray(&mut self) {
        self.tray_dark = tray_dark();
        self.tray = update_tray(self.hwnd, self.private, self.tray_dark, NIM_ADD);
    }

    pub fn refresh_tray_appearance(&mut self) {
        let dark = tray_dark();
        if dark != self.tray_dark
            && (!self.tray || update_tray(self.hwnd, self.private, dark, NIM_MODIFY))
        {
            self.tray_dark = dark;
        }
    }

    pub fn set_private_mode(&mut self, private: bool) {
        if self.private != private {
            self.private = private;
            if self.tray {
                update_tray(self.hwnd, private, self.tray_dark, NIM_MODIFY);
            }
        }
    }

    pub fn tray_event(&self, value: LPARAM) -> Option<TrayEvent> {
        self.tray.then(|| decode_tray_event(value)).flatten()
    }

    pub fn tray_menu(
        &self,
        startup: bool,
        startup_ready: bool,
        private_ready: bool,
    ) -> Option<TrayCommand> {
        unsafe {
            let mut mouse = POINT::default();
            let _ = GetCursorPos(&mut mouse);
            let style = if tray_dark() {
                DarkMenu::new(mouse, &TRAY_ITEMS)
            } else {
                None
            };
            let build =
                |style| tray_items(startup, startup_ready, self.private, private_ready, style);
            let (menu, style) = match build(style.as_ref()) {
                Ok(menu) => (menu, style.as_ref()),
                Err(_) if style.is_some() => (build(None).ok()?, None),
                Err(_) => return None,
            };
            let _ = SetForegroundWindow(self.hwnd);
            // TrackPopupMenu delivers drawing messages synchronously while the
            // attached style and accessible item names are still alive.
            self.surface
                .dark_menu
                .set(style.map_or(ptr::null(), ptr::from_ref));
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                mouse.x,
                mouse.y,
                None,
                self.hwnd,
                None,
            )
            .0;
            self.surface.dark_menu.set(ptr::null());
            let _ = DestroyMenu(menu);
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            match command as u32 {
                TRAY_SETTINGS => Some(TrayCommand::Settings),
                TRAY_STARTUP => Some(TrayCommand::Startup),
                TRAY_PRIVATE => Some(TrayCommand::Private),
                TRAY_EXIT => Some(TrayCommand::Exit),
                _ => {
                    let _ = Shell_NotifyIconW(NIM_SETFOCUS, &notice(self.hwnd));
                    None
                }
            }
        }
    }
}

impl Surface {
    fn hotkey_target(&self, hwnd: HWND) -> Option<HWND> {
        (!self.thread_hotkey).then_some(hwnd)
    }

    fn matches_key(&self, id: WPARAM) -> bool {
        self.hotkey
            .get()
            .is_some_and(|(registered, _, _)| id.0 == registered as usize)
    }
}

fn replace_hotkey(
    hwnd: Option<HWND>,
    current: &Cell<Option<(i32, u32, u32)>>,
    modifiers: u32,
    key: u32,
) -> bool {
    let previous = current.get();
    if previous.is_some_and(|(_, mods, vk)| (mods, vk) == (modifiers, key)) {
        return true;
    }
    let id = if previous.is_some_and(|(id, _, _)| id == HOTKEY_ID) {
        HOTKEY_ID + 1
    } else {
        HOTKEY_ID
    };
    if unsafe { RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(modifiers) | MOD_NOREPEAT, key) }
        .is_err()
    {
        return false;
    }
    current.set(Some((id, modifiers, key)));
    if let Some((previous, _, _)) = previous {
        let _ = unsafe { UnregisterHotKey(hwnd, previous) };
    }
    true
}

fn tray_dark() -> bool {
    let mut light = 1u32;
    let mut size = size_of::<u32>() as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&mut size),
        )
    };
    result.is_ok() && light == 0
}

fn decode_tray_event(value: LPARAM) -> Option<TrayEvent> {
    // Explorer may pack the icon ID into the high word of the callback.
    match value.0 as u32 & 0xffff {
        WM_LBUTTONUP | NIN_SELECT | NIN_KEYSELECT => Some(TrayEvent::Open),
        WM_RBUTTONUP | WM_CONTEXTMENU => Some(TrayEvent::Menu),
        _ => None,
    }
}

fn tray_items(
    startup: bool,
    startup_ready: bool,
    private: bool,
    private_ready: bool,
    style: Option<&DarkMenu>,
) -> windows::core::Result<HMENU> {
    let menu = unsafe { CreatePopupMenu()? };
    let checked = if startup { MF_CHECKED } else { MF_UNCHECKED };
    let available = if startup_ready { MF_ENABLED } else { MF_GRAYED };
    let private_state = (if private { MF_CHECKED } else { MF_UNCHECKED })
        | if private_ready { MF_ENABLED } else { MF_GRAYED };
    let states = [MF_ENABLED, checked | available, private_state, MF_ENABLED];
    let added = (|| {
        for ((id, label), state) in TRAY_ITEMS.into_iter().zip(states) {
            unsafe { AppendMenuW(menu, MF_STRING | state, id as usize, label)? };
        }
        if let Some(style) = style {
            style.apply(menu)?;
        }
        Ok(())
    })();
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

fn update_tray(hwnd: HWND, private: bool, dark: bool, operation: NOTIFY_ICON_MESSAGE) -> bool {
    let Ok(icon) = super::brand::tray_icon(16, private, dark) else {
        return false;
    };
    let mut notify = notice(hwnd);
    notify.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    notify.uCallbackMessage = TRAY_CALLBACK;
    notify.hIcon = icon;
    let tip = if private {
        "RookieClip · 隐身模式"
    } else {
        "RookieClip"
    };
    for (slot, unit) in notify.szTip.iter_mut().zip(tip.encode_utf16()) {
        *slot = unit;
    }
    unsafe { Shell_NotifyIconW(operation, &notify) }.as_bool()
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
        if let Some(result) = state
            .dark_menu
            .get()
            .as_ref()
            .and_then(|style| style.handle_message(msg, lparam))
        {
            return result;
        }
        let event = match msg {
            TRAY_CALLBACK => Some(Event::Tray(lparam)),
            WM_HOTKEY if !state.thread_hotkey && state.matches_key(wparam) => Some(Event::Hotkey),
            HOST_ATTACH | HOST_HOTKEY => {
                let sender = HWND(lparam.0 as *mut _);
                let mut pid = 0;
                GetWindowThreadProcessId(sender, Some(&mut pid));
                if pid == 0 || state.expected_peer.get() != Some(pid) {
                    return LRESULT(0);
                }
                if msg == HOST_ATTACH {
                    state.peer.set(Some((sender, wparam.0 as u32)));
                    return LRESULT(1);
                }
                let mods = (wparam.0 & 0xff) as u32;
                let key = (wparam.0 >> 8) as u32;
                return LRESULT(isize::from(replace_hotkey(
                    state.hotkey_target(hwnd),
                    &state.hotkey,
                    mods,
                    key,
                )));
            }
            HOST_EVENT => Some(Event::HostedAction(wparam.0)),
            QUICK_SIZE => Some(Event::QuickSize),
            WM_CLOSE => Some(Event::Exit),
            WM_SETTINGCHANGE | WM_THEMECHANGED => Some(Event::AppearanceChanged),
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
    fn menu_displays_startup_and_private_mode_as_checked_when_enabled() -> windows::core::Result<()>
    {
        for enabled in [false, true] {
            let menu = tray_items(enabled, true, enabled, true, None)?;
            let (count, ids, state, private_state) = unsafe {
                let result = (
                    GetMenuItemCount(Some(menu)),
                    std::array::from_fn::<_, 4, _>(|index| GetMenuItemID(menu, index as i32)),
                    GetMenuState(menu, TRAY_STARTUP, MF_BYCOMMAND),
                    GetMenuState(menu, TRAY_PRIVATE, MF_BYCOMMAND),
                );
                DestroyMenu(menu)?;
                result
            };
            assert_eq!(count, 4);
            assert_eq!(ids, [TRAY_SETTINGS, TRAY_STARTUP, TRAY_PRIVATE, TRAY_EXIT]);
            assert_eq!(state & MF_CHECKED.0 != 0, enabled);
            assert_eq!(private_state & MF_CHECKED.0 != 0, enabled);
        }
        Ok(())
    }
}
