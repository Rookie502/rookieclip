//! AppKit and Carbon entry points for the shared desktop host.

use std::ffi::{c_char, c_void};

pub(super) type EventCallback = extern "C" fn(*mut c_void, u32);
pub(super) type ConfirmationResult = extern "C" fn(*mut c_void, bool);

// Attach the native archive to the executable that calls it. The Windows-only
// library target does not participate in the Mac desktop link.
// Clippy compares the repeated kind = "framework" entries despite distinct names.
#[allow(clippy::duplicated_attributes)]
#[link(name = "rookieclip_macos_desktop", kind = "static")]
#[link(name = "QuartzCore", kind = "framework")]
#[link(name = "AppKit", kind = "framework")]
#[link(name = "ApplicationServices", kind = "framework")]
#[link(name = "Carbon", kind = "framework")]
#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {
    pub(super) fn rc_resident_start(hidden: bool, networked: bool) -> i32;
    pub(super) fn rc_resident_worker() -> bool;
    pub(super) fn rc_resident_probing() -> bool;
    pub(super) fn rc_resident_ready(networked: bool) -> bool;
    pub(super) fn rc_resident_stop();
    pub(super) fn rc_desktop_prepare();
    pub(super) fn rc_desktop_set_appearance(mode: u32);
    pub(super) fn rc_desktop_effective_dark() -> bool;
    pub(super) fn rc_desktop_reduce_motion() -> bool;
    pub(super) fn rc_desktop_confirm(
        view: *mut c_void,
        title: *const c_char,
        detail: *const c_char,
        confirm_title: *const c_char,
        result: ConfirmationResult,
        context: *mut c_void,
    ) -> bool;
    pub(super) fn rc_desktop_open_location(target: *const c_char, is_url: bool) -> bool;
    pub(super) fn rc_desktop_create(callback: EventCallback, context: *mut c_void) -> *mut c_void;
    pub(super) fn rc_desktop_destroy(shell: *mut c_void);
    pub(super) fn rc_desktop_has_menu_bar_item(shell: *mut c_void) -> bool;
    pub(super) fn rc_desktop_update_tray_menu(
        shell: *mut c_void,
        enabled: bool,
        startup_ready: bool,
        private_ready: bool,
    );
    pub(super) fn rc_desktop_set_private_mode(shell: *mut c_void, enabled: bool);
    pub(super) fn rc_desktop_register_hotkey(shell: *mut c_void, modifiers: u32, key: u32) -> bool;
    pub(super) fn rc_desktop_clear_hotkey(shell: *mut c_void);
    pub(super) fn rc_desktop_watch_quick_size(shell: *mut c_void, view: *mut c_void) -> i32;

    pub(super) fn rc_desktop_window_id(view: *mut c_void) -> usize;
    pub(super) fn rc_desktop_configure_titlebar(view: *mut c_void);
    pub(super) fn rc_desktop_blocks_update(view: *mut c_void) -> bool;
    pub(super) fn rc_desktop_visible(view: *mut c_void) -> bool;
    pub(super) fn rc_desktop_active(view: *mut c_void) -> bool;
    pub(super) fn rc_desktop_activate(view: *mut c_void);
    pub(super) fn rc_desktop_show_inactive(view: *mut c_void);
    pub(super) fn rc_desktop_topmost(view: *mut c_void, enabled: bool) -> bool;
    pub(super) fn rc_desktop_position(view: *mut c_void, width: i32, height: i32);
    pub(super) fn rc_desktop_size(view: *mut c_void, width: *mut i32, height: *mut i32) -> bool;
    pub(super) fn rc_desktop_composing() -> bool;
    pub(super) fn rc_desktop_frontmost(window: *mut usize) -> i32;
    pub(super) fn rc_desktop_restore(pid: i32, window: usize);
    pub(super) fn rc_desktop_keys_released() -> bool;
    pub(super) fn rc_desktop_paste(pid: i32) -> bool;
    pub(super) fn rc_desktop_hosts_paste() -> bool;
    pub(super) fn rc_desktop_paste_socket(path: *mut c_char, capacity: usize) -> bool;
    pub(super) fn rc_desktop_start_paste_host();

    pub(super) fn rc_desktop_startup_supported() -> bool;
    pub(super) fn rc_desktop_startup_needs_approval() -> bool;
    pub(super) fn rc_desktop_set_startup(enabled: bool) -> i32;

    pub(super) fn rc_desktop_app_icon(path: *const c_char, rgba: *mut u8, size: usize) -> bool;
}
