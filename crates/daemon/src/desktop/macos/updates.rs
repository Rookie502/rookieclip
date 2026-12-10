use std::ffi::c_void;
use std::ptr::NonNull;

unsafe extern "C" {
    fn rc_macos_update_start() -> *mut c_void;
    fn rc_macos_update_ready(context: *mut c_void) -> bool;
    fn rc_macos_update_installing(context: *mut c_void) -> bool;
    fn rc_macos_update_install(context: *mut c_void, networked: bool) -> bool;
    fn rc_macos_update_relaunch_mode() -> u32;
    fn rc_macos_update_destroy(context: *mut c_void);
}

pub(in crate::desktop) struct Updater(NonNull<c_void>);

impl Updater {
    pub(in crate::desktop) fn start() -> Option<Self> {
        if isolated_profile() {
            return None;
        }
        NonNull::new(unsafe { rc_macos_update_start() }).map(Self)
    }

    pub(in crate::desktop) fn ready(&self) -> bool {
        unsafe { rc_macos_update_ready(self.0.as_ptr()) }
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
