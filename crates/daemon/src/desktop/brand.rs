//! Icons embedded in the executable, shared by Explorer, the tray and our UI.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, RECT};
use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, LoadIconW, LoadImageW, DI_NORMAL, HICON, IDI_APPLICATION, IMAGE_ICON, LR_SHARED,
};

const APP: u16 = 101;
const GEAR_INK: u16 = 102;
const GEAR_SNOW: u16 = 103;

fn load(id: u16, size: i32) -> windows::core::Result<HICON> {
    let instance = HINSTANCE(unsafe { GetModuleHandleW(PCWSTR::null())? }.0);
    let resource = PCWSTR(usize::from(id) as *const u16);
    let icon = unsafe { LoadImageW(Some(instance), resource, IMAGE_ICON, size, size, LR_SHARED) }?;
    Ok(HICON(icon.0))
}

pub(super) fn app_icon(size: i32) -> windows::core::Result<HICON> {
    load(APP, size).or_else(|_| unsafe { LoadIconW(None, IDI_APPLICATION) })
}

pub(super) fn badge(dc: HDC, bounds: RECT) {
    let size = (bounds.right - bounds.left).min(bounds.bottom - bounds.top);
    if size > 0 {
        if let Ok(icon) = app_icon(size) {
            draw(dc, icon, bounds, size);
        }
    }
}

pub(super) fn gear(dc: HDC, bounds: RECT, size: i32, light_on_dark: bool) -> bool {
    let resource = if light_on_dark { GEAR_SNOW } else { GEAR_INK };
    load(resource, size).is_ok_and(|icon| draw(dc, icon, bounds, size))
}

fn draw(dc: HDC, icon: HICON, bounds: RECT, size: i32) -> bool {
    let x = bounds.left + (bounds.right - bounds.left - size) / 2;
    let y = bounds.top + (bounds.bottom - bounds.top - size) / 2;
    unsafe { DrawIconEx(dc, x, y, icon, size, size, 0, None, DI_NORMAL) }.is_ok()
}
