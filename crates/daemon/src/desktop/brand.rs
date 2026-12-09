//! Icon embedded in the executable for Explorer and the native tray.

use windows::core::PCWSTR;
use windows::Win32::Foundation::HINSTANCE;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    LoadIconW, LoadImageW, HICON, IDI_APPLICATION, IMAGE_ICON, LR_SHARED,
};

const APP: u16 = 101;
const PRIVATE: u16 = 102;

fn load(id: u16, size: i32) -> windows::core::Result<HICON> {
    let instance = HINSTANCE(unsafe { GetModuleHandleW(PCWSTR::null())? }.0);
    let resource = PCWSTR(usize::from(id) as *const u16);
    let icon = unsafe { LoadImageW(Some(instance), resource, IMAGE_ICON, size, size, LR_SHARED) }?;
    Ok(HICON(icon.0))
}

pub(super) fn app_icon(size: i32) -> windows::core::Result<HICON> {
    load(APP, size).or_else(|_| unsafe { LoadIconW(None, IDI_APPLICATION) })
}

pub(super) fn tray_icon(size: i32, private: bool) -> windows::core::Result<HICON> {
    if private {
        load(PRIVATE, size)
    } else {
        app_icon(size)
    }
}
