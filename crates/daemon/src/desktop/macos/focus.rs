//! Restore the frontmost app and paste only once it regains focus.

use super::{
    macos as native,
    platform::{self, WindowHandle},
};

#[derive(Clone, Copy)]
pub(in crate::desktop) struct Target {
    pid: i32,
    window: usize,
}

impl Target {
    pub fn foreground() -> Option<Self> {
        let mut window = 0;
        let pid = unsafe { native::rc_desktop_frontmost(&mut window) };
        (pid > 0 && (pid as u32 != std::process::id() || window != 0))
            .then_some(Self { pid, window })
    }

    pub fn is_window(self, handle: WindowHandle) -> bool {
        self.window != 0 && self.window == unsafe { native::rc_desktop_window_id(handle.0) }
    }

    pub fn ready(self) -> bool {
        Self::foreground().is_some_and(|foreground| {
            foreground.pid == self.pid && (self.window == 0 || foreground.window == self.window)
        })
    }

    pub fn restore(self) {
        if !self.ready() {
            unsafe { native::rc_desktop_restore(self.pid, self.window) };
        }
    }
}

pub(in crate::desktop) fn activate_panel(window: WindowHandle, _: Option<Target>) {
    platform::activate(window);
}

pub(in crate::desktop) fn different_foreground(
    target: Target,
    quick: WindowHandle,
    history: WindowHandle,
) -> bool {
    Target::foreground().is_some_and(|front| {
        front.pid != target.pid && !front.is_window(quick) && !front.is_window(history)
    })
}

pub(in crate::desktop) fn keys_released() -> bool {
    unsafe { native::rc_desktop_keys_released() }
}

pub(in crate::desktop) fn paste(target: Target) -> bool {
    target.ready() && unsafe { native::rc_desktop_paste(target.pid) }
}
