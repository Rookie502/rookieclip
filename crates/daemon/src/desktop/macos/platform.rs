//! Native macOS behavior for the same windows displayed by the Win32 host.

use std::{
    ffi::{c_void, CString},
    io,
};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use rookieclip_core::config::{Appearance, Preferences};

use super::macos as native;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::desktop) struct WindowHandle(pub(in crate::desktop) *mut c_void);

pub(in crate::desktop) const PLATFORM_NAME: &str = "macOS";
pub(in crate::desktop) const TRAY_CLICK_DESCRIPTION: &str = "macOS 菜单栏图标";
pub(in crate::desktop) const HOTKEY_EXAMPLE: &str = "例如 Option+Shift+V";
pub(in crate::desktop) const IGNORED_APPS_EXAMPLE: &str =
    "填写应用名称，以逗号分隔，例如 Safari.app";
pub(in crate::desktop) const QUICK_HINT: &str = "↑ ↓ 选择   Enter 粘贴   ⌘+Enter 复制";
pub(in crate::desktop) const MANUAL_PASTE: &str = "已复制，请在原窗口手动 ⌘+V";

pub(in crate::desktop) fn prepare() {
    unsafe { native::rc_desktop_prepare() }
}

pub(in crate::desktop) fn apply_appearance(appearance: Appearance) -> bool {
    let mode = match appearance {
        Appearance::System => 0,
        Appearance::Light => 1,
        Appearance::Dark => 2,
    };
    unsafe { native::rc_desktop_set_appearance(mode) };
    effective_dark()
}

pub(in crate::desktop) fn effective_dark() -> bool {
    unsafe { native::rc_desktop_effective_dark() }
}

pub(in crate::desktop) fn reduce_motion() -> bool {
    unsafe { native::rc_desktop_reduce_motion() }
}

pub(in crate::desktop) fn handle(window: &slint::Window) -> io::Result<WindowHandle> {
    let handle = window.window_handle();
    match handle.window_handle().map_err(io::Error::other)?.as_raw() {
        RawWindowHandle::AppKit(handle) => Ok(WindowHandle(handle.ns_view.as_ptr())),
        _ => Err(io::Error::other("RookieClip requires an AppKit window")),
    }
}

pub(in crate::desktop) fn confirm(
    window: &slint::Window,
    title: &str,
    detail: &str,
    label: &str,
    result: impl FnOnce(bool) + 'static,
) -> bool {
    type Completion = Box<dyn FnOnce(bool)>;

    extern "C" fn complete(context: *mut c_void, accepted: bool) {
        // The native sheet calls the completion once, after it has closed.
        let completion = unsafe { Box::from_raw(context.cast::<Completion>()) };
        completion(accepted);
    }

    let (Ok(view), Ok(title), Ok(detail), Ok(label)) = (
        handle(window),
        CString::new(title),
        CString::new(detail),
        CString::new(label),
    ) else {
        return false;
    };
    let completion: Box<Completion> = Box::new(Box::new(result));
    let context = Box::into_raw(completion);
    let shown = unsafe {
        native::rc_desktop_confirm(
            view.0,
            title.as_ptr(),
            detail.as_ptr(),
            label.as_ptr(),
            complete,
            context.cast(),
        )
    };
    if !shown {
        // A rejected presentation leaves the completion with the Rust caller.
        drop(unsafe { Box::from_raw(context) });
    }
    shown
}

pub(in crate::desktop) fn blocks_update(window: WindowHandle) -> bool {
    unsafe { native::rc_desktop_blocks_update(window.0) }
}

pub(in crate::desktop) fn visible(window: WindowHandle) -> bool {
    unsafe { native::rc_desktop_visible(window.0) }
}

pub(in crate::desktop) fn configure_titlebar(window: WindowHandle) {
    unsafe { native::rc_desktop_configure_titlebar(window.0) };
}

pub(in crate::desktop) fn is_active(window: WindowHandle) -> bool {
    unsafe { native::rc_desktop_active(window.0) }
}

pub(in crate::desktop) fn activate(window: WindowHandle) {
    unsafe { native::rc_desktop_activate(window.0) }
}

pub(in crate::desktop) fn show_inactive(window: WindowHandle) {
    unsafe { native::rc_desktop_show_inactive(window.0) }
}

pub(in crate::desktop) fn topmost(window: WindowHandle, enabled: bool) -> bool {
    unsafe { native::rc_desktop_topmost(window.0, enabled) }
}

pub(in crate::desktop) fn position_quick(window: &slint::Window, size: (i32, i32)) {
    if let Ok(window) = handle(window) {
        unsafe { native::rc_desktop_position(window.0, size.0, size.1) }
    }
}

pub(in crate::desktop) fn quick_size(window: WindowHandle) -> Option<(i32, i32)> {
    let (mut width, mut height) = (0, 0);
    unsafe { native::rc_desktop_size(window.0, &mut width, &mut height) }.then_some((width, height))
}

pub(in crate::desktop) fn composing() -> bool {
    unsafe { native::rc_desktop_composing() }
}

pub(in crate::desktop) fn display_hotkey(text: &str) -> String {
    text.split('+')
        .map(|part| {
            let part = part.trim();
            match part.to_ascii_uppercase().as_str() {
                "OPTION" | "ALT" | "⌥" => "⌥",
                "COMMAND" | "CMD" | "WIN" | "⌘" => "⌘",
                "SHIFT" | "⇧" => "⇧",
                "CONTROL" | "CTRL" | "⌃" => "⌃",
                _ => part,
            }
        })
        .collect()
}

pub(in crate::desktop) fn editable_hotkey(text: &str) -> String {
    text.split('+')
        .map(|part| {
            let part = part.trim();
            match part.to_ascii_uppercase().as_str() {
                "ALT" | "⌥" => "Option",
                "WIN" | "CMD" | "⌘" => "Command",
                "CTRL" | "⌃" => "Control",
                "⇧" => "Shift",
                _ => part,
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

pub(in crate::desktop) fn startup_supported() -> bool {
    unsafe { native::rc_desktop_startup_supported() }
}

pub(in crate::desktop) fn startup_needs_approval() -> bool {
    unsafe { native::rc_desktop_startup_needs_approval() }
}

pub(in crate::desktop) fn set_startup(preferences: &Preferences) -> rookieclip_core::Result<()> {
    match unsafe { native::rc_desktop_set_startup(preferences.start_on_login) } {
        0 => Ok(()),
        -1 => Err(io::Error::other(
            "请将 RookieClip.app 安装到应用程序后设置登录启动（macOS 13 或更新版本）",
        )
        .into()),
        code => Err(io::Error::other(format!("无法设置登录启动（{code}）")).into()),
    }
}

pub(in crate::desktop) fn open_path(_: &slint::Window, target: &str) -> bool {
    let is_url = target.starts_with("https://") || target.starts_with("http://");
    CString::new(target)
        .is_ok_and(|target| unsafe { native::rc_desktop_open_location(target.as_ptr(), is_url) })
}
