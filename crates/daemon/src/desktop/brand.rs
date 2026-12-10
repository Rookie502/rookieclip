//! Icon resources for the native Windows tray.

use windows::core::PCWSTR;
use windows::Win32::Foundation::HINSTANCE;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{LoadImageW, HICON, IMAGE_ICON, LR_SHARED};

const TRAY_LIGHT: u16 = 102;
const TRAY_DARK: u16 = 103;
const TRAY_PRIVATE_LIGHT: u16 = 104;
const TRAY_PRIVATE_DARK: u16 = 105;

fn load(id: u16, size: i32) -> windows::core::Result<HICON> {
    let instance = HINSTANCE(unsafe { GetModuleHandleW(PCWSTR::null())? }.0);
    let resource = PCWSTR(usize::from(id) as *const u16);
    let icon = unsafe { LoadImageW(Some(instance), resource, IMAGE_ICON, size, size, LR_SHARED) }?;
    Ok(HICON(icon.0))
}

pub(super) fn tray_icon(size: i32, private: bool, dark: bool) -> windows::core::Result<HICON> {
    let id = match (private, dark) {
        (false, false) => TRAY_LIGHT,
        (false, true) => TRAY_DARK,
        (true, false) => TRAY_PRIVATE_LIGHT,
        (true, true) => TRAY_PRIVATE_DARK,
    };
    load(id, size)
}
