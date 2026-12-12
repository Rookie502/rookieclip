//! Windows desktop surface with optional resident ownership of tray and hotkey.

use std::ops::Deref;
use windows::Win32::Foundation::LPARAM;

use rookieclip_daemon::{resident::RemoteShell, windows_shell};
pub use windows_shell::{Event, TrayCommand, TrayEvent};

use super::{
    focus::Target,
    platform::{self, WindowHandle},
    Hotkey,
};

pub struct Shell {
    native: windows_shell::Shell,
    resident: Option<RemoteShell>,
}

impl Shell {
    pub fn new(exit_probe: bool) -> windows::core::Result<Self> {
        let resident = RemoteShell::from_env();
        let native = windows_shell::Shell::new(!exit_probe && resident.is_none())?;
        Ok(Self { native, resident })
    }

    pub fn register_hotkey(&mut self, key: Hotkey) -> bool {
        match self.resident {
            Some(remote) => remote.register(self.native.handle(), key.modifiers, key.key),
            None => self.native.register_hotkey(key.modifiers, key.key),
        }
    }

    pub fn clear_hotkey(&mut self) {
        if self.resident.is_none() {
            self.native.clear_hotkey();
        }
    }

    pub fn publish(&mut self, state: u32) {
        if let Some(remote) = self.resident.as_mut() {
            remote.publish(self.native.handle(), state);
        }
    }

    pub fn set_private_mode(&mut self, private: bool) {
        if self.resident.is_none() {
            self.native.set_private_mode(private);
        }
    }

    pub fn has_tray(&self) -> bool {
        self.resident.is_some() || self.native.has_tray()
    }

    pub fn recreate_tray(&mut self) {
        if self.resident.is_none() {
            self.native.recreate_tray();
        }
    }

    pub fn refresh_tray_appearance(&mut self) {
        if self.resident.is_none() {
            self.native.refresh_tray_appearance();
        }
    }

    pub fn tray_event(&self, value: LPARAM) -> Option<TrayEvent> {
        self.native.tray_event(value)
    }

    pub fn owns_target(&self, target: Target) -> bool {
        target.is_window(self.native.handle())
            || self
                .resident
                .is_some_and(|remote| target.is_window(remote.handle()))
    }

    pub fn configure_quick(&self, window: WindowHandle) -> std::io::Result<()> {
        platform::configure_quick(window, self.native.handle())
    }
}

impl Deref for Shell {
    type Target = windows_shell::Shell;
    fn deref(&self) -> &Self::Target {
        &self.native
    }
}
