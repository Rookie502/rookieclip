use std::ffi::c_void;
use std::ptr::NonNull;

use crate::update_activity::UpdateStatus;

unsafe extern "C" {
    pub(in crate::desktop) fn rc_macos_update_waiting(reason: *const std::ffi::c_char);
    fn rc_macos_update_start() -> *mut c_void;
    fn rc_macos_update_ready(context: *mut c_void) -> bool;
    fn rc_macos_update_status(context: *mut c_void) -> u32;
    fn rc_macos_update_check_now(context: *mut c_void);
    fn rc_macos_update_interval(context: *mut c_void, minutes: u32);
    fn rc_macos_update_installing(context: *mut c_void) -> bool;
    fn rc_macos_update_install(context: *mut c_void, networked: bool) -> bool;
    fn rc_macos_update_relaunch_mode() -> u32;
    fn rc_macos_update_destroy(context: *mut c_void);
}

pub(in crate::desktop) struct Updater(NonNull<c_void>);

impl Updater {
    pub(in crate::desktop) fn start(minutes: u32) -> Option<Self> {
        if isolated_profile() {
            return None;
        }
        let updater = Self(NonNull::new(unsafe { rc_macos_update_start() })?);
        updater.set_interval(minutes);
        Some(updater)
    }

    pub(in crate::desktop) fn ready(&self) -> bool {
        unsafe { rc_macos_update_ready(self.0.as_ptr()) }
    }

    pub(in crate::desktop) fn status(&self) -> UpdateStatus {
        match unsafe { rc_macos_update_status(self.0.as_ptr()) } {
            0 => UpdateStatus::Idle,
            1 => UpdateStatus::Checking,
            2 => UpdateStatus::Downloading,
            3 => UpdateStatus::Latest,
            4 => UpdateStatus::Ready,
            _ => UpdateStatus::Failed,
        }
    }

    pub(in crate::desktop) fn check_now(&self) {
        unsafe { rc_macos_update_check_now(self.0.as_ptr()) }
    }

    pub(in crate::desktop) fn set_interval(&self, minutes: u32) {
        unsafe { rc_macos_update_interval(self.0.as_ptr(), minutes) };
    }

    pub(in crate::desktop) fn installing(&self) -> bool {
        unsafe { rc_macos_update_installing(self.0.as_ptr()) }
    }

    pub(in crate::desktop) fn install(&self, networked: bool) -> bool {
        unsafe { rc_macos_update_install(self.0.as_ptr(), networked) }
    }
}

impl Drop for Updater {
    fn drop(&mut self) {
        unsafe { rc_macos_update_destroy(self.0.as_ptr()) };
    }
}

pub(crate) fn relaunch_in_background() -> Option<bool> {
    if isolated_profile() {
        return None;
    }
    match unsafe { rc_macos_update_relaunch_mode() } {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

fn isolated_profile() -> bool {
    std::env::var_os("ROOKIECLIP_DB_PATH").is_some_and(|path| !path.is_empty())
}

static CAPTURE: std::sync::Mutex<Option<rookieclip_core::clipboard::UpdateCapture>> =
    std::sync::Mutex::new(None);

#[unsafe(no_mangle)]
extern "C" fn rc_bridge_begin(sequence: u32) {
    if let Ok(database) = crate::history_path() {
        if let Ok(mut current) = CAPTURE.lock() {
            *current = rookieclip_core::clipboard::UpdateCapture::start(database, sequence).ok();
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn rc_bridge_end() {
    if let Ok(mut current) = CAPTURE.lock() {
        current.take();
    }
}
