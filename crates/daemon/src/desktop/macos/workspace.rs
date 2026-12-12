//! Native menu-bar item and registered hotkey, delivered to the Slint host.

use std::ffi::c_void;
use std::io;
use std::ptr::NonNull;
use std::sync::mpsc::{self, Receiver, Sender};

use super::{focus::Target, macos as native, platform::WindowHandle, Hotkey};

pub(in crate::desktop) enum TrayCommand {
    Settings,
    Startup,
    Private,
    Exit,
}

pub(in crate::desktop) enum Event {
    Hotkey,
    TrayOpen,
    QuickSize,
    QuickDismiss,
    Command(TrayCommand),
    Exit,
    Reopen,
    AppearanceChanged,
}

pub(in crate::desktop) struct Shell {
    native: NonNull<c_void>,
    pub events: Receiver<Event>,
    _sender: Box<Sender<Event>>,
    paste_watch: std::cell::Cell<std::time::Instant>,
}

impl Shell {
    pub fn new() -> io::Result<Self> {
        let (sender, events) = mpsc::channel();
        let mut sender = Box::new(sender);
        let native =
            unsafe { native::rc_desktop_create(send, (&mut *sender as *mut Sender<Event>).cast()) };
        let native = NonNull::new(native)
            .ok_or_else(|| io::Error::other("could not initialize the macOS application"))?;
        unsafe { native::rc_desktop_start_paste_host() };
        Ok(Self {
            native,
            events,
            _sender: sender,
            paste_watch: std::cell::Cell::new(std::time::Instant::now()),
        })
    }

    pub fn has_tray(&self) -> bool {
        unsafe { native::rc_desktop_has_menu_bar_item(self.native.as_ptr()) }
    }

    pub fn update_tray_menu(&self, enabled: bool, startup_ready: bool, private_ready: bool) {
        if self.paste_watch.get().elapsed() >= std::time::Duration::from_secs(2) {
            self.paste_watch.set(std::time::Instant::now());
            unsafe { native::rc_desktop_start_paste_host() };
        }
        unsafe {
            native::rc_desktop_update_tray_menu(
                self.native.as_ptr(),
                enabled,
                startup_ready,
                private_ready,
            )
        };
    }

    pub fn set_private_mode(&mut self, enabled: bool) {
        unsafe { native::rc_desktop_set_private_mode(self.native.as_ptr(), enabled) };
    }

    pub fn register_hotkey(&mut self, key: Hotkey) -> bool {
        unsafe { native::rc_desktop_register_hotkey(self.native.as_ptr(), key.modifiers, key.key) }
    }

    pub fn clear_hotkey(&mut self) {
        unsafe { native::rc_desktop_clear_hotkey(self.native.as_ptr()) };
    }

    pub fn owns_target(&self, _: Target) -> bool {
        false
    }

    pub fn configure_quick(&self, window: WindowHandle) -> io::Result<bool> {
        match unsafe { native::rc_desktop_watch_quick_size(self.native.as_ptr(), window.0) } {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(io::Error::other("could not observe quick panel resizing")),
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        unsafe { native::rc_desktop_destroy(self.native.as_ptr()) };
    }
}

extern "C" fn send(context: *mut c_void, event: u32) {
    let event = match event {
        0 => Event::Hotkey,
        1 => Event::TrayOpen,
        2 => Event::Command(TrayCommand::Settings),
        3 => Event::Command(TrayCommand::Startup),
        4 => Event::Command(TrayCommand::Exit),
        5 => Event::QuickSize,
        6 => Event::Exit,
        7 => Event::Reopen,
        8 => Event::AppearanceChanged,
        9 => Event::Command(TrayCommand::Private),
        10 => Event::QuickDismiss,
        _ => return,
    };
    let _ = unsafe { &*context.cast::<Sender<Event>>() }.send(event);
}
