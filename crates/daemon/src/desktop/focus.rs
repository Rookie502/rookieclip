use std::mem::size_of;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, SetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RETURN,
    VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, IsHungAppWindow, IsWindow,
    SetForegroundWindow, GUITHREADINFO,
};

use super::platform;

#[derive(Clone, Copy)]
pub(super) struct Target {
    pub hwnd: HWND,
    focus: HWND,
    thread: u32,
    process: u32,
}

impl Target {
    pub(super) fn is_window(self, window: HWND) -> bool {
        self.hwnd == window
    }

    pub(super) fn foreground() -> Option<Self> {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() {
            return None;
        }
        let mut process = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process)) };
        if thread == 0 {
            return None;
        }
        let focus = focused(thread)
            .filter(|item| platform::root(*item) == hwnd)
            .unwrap_or_default();
        Some(Self {
            hwnd,
            focus,
            thread,
            process,
        })
    }

    fn valid(self) -> bool {
        let mut process = 0;
        unsafe {
            IsWindow(Some(self.hwnd)).as_bool()
                && !IsHungAppWindow(self.hwnd).as_bool()
                && GetWindowThreadProcessId(self.hwnd, Some(&mut process)) == self.thread
                && process == self.process
        }
    }

    pub(super) fn ready(self) -> bool {
        self.valid()
            && unsafe { GetForegroundWindow() } == self.hwnd
            && (self.focus.0.is_null() || focused(self.thread) == Some(self.focus))
    }

    pub(super) fn restore(self) {
        if self.ready() || !self.valid() {
            return;
        }
        unsafe {
            if GetForegroundWindow() != self.hwnd {
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
        if self.ready() {
            return;
        }
        let current = unsafe { GetCurrentThreadId() };
        let attached = Attachment::new(current, self.thread);
        if attached.is_none() && current != self.thread {
            return;
        }
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
            if GetForegroundWindow() == self.hwnd
                && !self.focus.0.is_null()
                && platform::root(self.focus) == self.hwnd
            {
                let _ = SetFocus(Some(self.focus));
            }
        }
    }
}

pub(super) fn different_foreground(target: Target, quick: HWND, history: HWND) -> bool {
    let foreground = unsafe { GetForegroundWindow() };
    !foreground.0.is_null()
        && foreground != quick
        && foreground != target.hwnd
        && foreground != history
}

pub(super) fn activate_panel(hwnd: HWND, target: Option<Target>) {
    if unsafe { GetForegroundWindow() } == hwnd {
        return;
    }
    let Some(target) = target.filter(|target| target.valid()) else {
        return;
    };
    let _attached = Attachment::new(unsafe { GetCurrentThreadId() }, target.thread);
    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
}

fn focused(thread: u32) -> Option<HWND> {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetGUIThreadInfo(thread, &mut info) }.ok()?;
    (!info.hwndFocus.0.is_null()).then_some(info.hwndFocus)
}

struct Attachment(u32, u32);

impl Attachment {
    fn new(current: u32, target: u32) -> Option<Self> {
        (current != target && unsafe { AttachThreadInput(current, target, true) }.as_bool())
            .then_some(Self(current, target))
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        let _ = unsafe { AttachThreadInput(self.0, self.1, false) };
    }
}

pub(super) fn keys_released() -> bool {
    [
        VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN, VK_RETURN, VK_V,
    ]
    .into_iter()
    .all(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } >= 0)
}

pub(super) fn paste(target: Target) -> bool {
    if !target.ready() {
        return false;
    }
    let inputs = [
        key(VK_CONTROL, false),
        key(VK_V, false),
        key(VK_V, true),
        key(VK_CONTROL, true),
    ];
    let applied = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) } as usize;
    if (1..inputs.len()).contains(&applied) {
        let release = [key(VK_V, true), key(VK_CONTROL, true)];
        unsafe { SendInput(&release, size_of::<INPUT>() as i32) };
    }
    applied == inputs.len()
}

fn key(virtual_key: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: virtual_key,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                ..Default::default()
            },
        },
    }
}
