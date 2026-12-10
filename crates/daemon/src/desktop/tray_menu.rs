//! Dark drawing for the native Windows tray popup.

use std::mem::size_of;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, LPARAM, LRESULT, POINT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, CreateSolidBrush, DeleteObject, FillRect, GetDC, GetStockObject,
    GetTextExtentPoint32W, MonitorFromPoint, ReleaseDC, RestoreDC, SaveDC, SelectObject, SetBkMode,
    SetDCBrushColor, SetTextColor, TextOutW, DC_BRUSH, HBRUSH, HFONT, HGDIOBJ,
    MONITOR_DEFAULTTONEAREST, TRANSPARENT,
};
use windows::Win32::UI::Accessibility::{
    HCF_HIGHCONTRASTON, HIGHCONTRASTW, MSAAMENUINFO, MSAA_MENU_SIG,
};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_CHECKED, ODS_DISABLED, ODS_GRAYED, ODS_HOTLIGHT,
    ODS_SELECTED, ODT_MENU,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, SystemParametersInfoForDpi, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    SetMenuInfo, SetMenuItemInfoW, SystemParametersInfoW, HMENU, MENUINFO, MENUITEMINFOW,
    MFT_OWNERDRAW, MIIM_DATA, MIIM_FTYPE, MIM_BACKGROUND, NONCLIENTMETRICSW, SPI_GETHIGHCONTRAST,
    SPI_GETNONCLIENTMETRICS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_DRAWITEM, WM_MEASUREITEM,
};

// Win32 stores COLORREF channels in BGR order.
const BACKGROUND: COLORREF = COLORREF(0x2b2622);
const HIGHLIGHT: COLORREF = COLORREF(0x554941);
const TEXT: COLORREF = COLORREF(0xfaf6f3);
const DISABLED: COLORREF = COLORREF(0xa8a4a0);

pub(super) struct DarkMenu {
    font: HFONT,
    background: HBRUSH,
    dpi: i32,
    items: Vec<MenuItem>,
}

#[repr(C)]
struct MenuItem {
    // MSAA uses the first field to announce the native menu item's name.
    accessibility: MSAAMENUINFO,
    id: u32,
    size: SIZE,
}

impl DarkMenu {
    /// # Safety
    /// The names in `entries` must be static, null-terminated UTF-16 strings.
    pub unsafe fn new(point: POINT, entries: &[(u32, PCWSTR)]) -> Option<Self> {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                Some((&raw mut contrast).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
            )
            .ok()?;
            if contrast.dwFlags.contains(HCF_HIGHCONTRASTON) {
                return None;
            }
            let mut dpi = 96;
            let mut vertical_dpi = 96;
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut vertical_dpi);
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                metrics.cbSize,
                Some((&raw mut metrics).cast()),
                0,
                dpi,
            )
            .ok()?;
            let mut style = Self {
                font: CreateFontIndirectW(&metrics.lfMenuFont),
                background: CreateSolidBrush(BACKGROUND),
                dpi: dpi as i32,
                items: Vec::with_capacity(entries.len()),
            };
            if style.font.is_invalid() || style.background.is_invalid() {
                return None;
            }
            let dc = GetDC(None);
            if dc.is_invalid() {
                return None;
            }
            let previous = SelectObject(dc, HGDIOBJ(style.font.0));
            for &(id, name) in entries {
                // Tray labels are static, null-terminated strings.
                let label = name.as_wide();
                let mut size = SIZE::default();
                let _ = GetTextExtentPoint32W(dc, label, &mut size);
                style.items.push(MenuItem {
                    accessibility: MSAAMENUINFO {
                        dwMSAASignature: MSAA_MENU_SIG as u32,
                        cchWText: label.len() as u32,
                        pszWText: PWSTR(name.0.cast_mut()),
                    },
                    id,
                    size,
                });
            }
            let _ = SelectObject(dc, previous);
            let _ = ReleaseDC(None, dc);
            Some(style)
        }
    }

    pub fn apply(&self, menu: HMENU) -> windows::core::Result<()> {
        unsafe {
            SetMenuInfo(
                menu,
                &MENUINFO {
                    cbSize: size_of::<MENUINFO>() as u32,
                    fMask: MIM_BACKGROUND,
                    hbrBack: self.background,
                    ..Default::default()
                },
            )?;
            for item in &self.items {
                SetMenuItemInfoW(
                    menu,
                    item.id,
                    false,
                    &MENUITEMINFOW {
                        cbSize: size_of::<MENUITEMINFOW>() as u32,
                        fMask: MIIM_FTYPE | MIIM_DATA,
                        fType: MFT_OWNERDRAW,
                        dwItemData: std::ptr::from_ref(item) as usize,
                        ..Default::default()
                    },
                )?;
            }
        }
        Ok(())
    }

    fn scale(&self, size: i32) -> i32 {
        (size * self.dpi + 48) / 96
    }

    fn item(&self, data: usize) -> Option<&MenuItem> {
        self.items
            .iter()
            .find(|item| std::ptr::from_ref(*item) as usize == data)
    }

    /// # Safety
    /// Drawing and measurement messages must carry their live Win32 structures.
    pub unsafe fn handle_message(&self, message: u32, lparam: LPARAM) -> Option<LRESULT> {
        match message {
            WM_MEASUREITEM => {
                let details = (lparam.0 as *mut MEASUREITEMSTRUCT).as_mut()?;
                if details.CtlType != ODT_MENU {
                    return None;
                }
                let item = self.item(details.itemData)?;
                details.itemWidth = (item.size.cx + self.scale(48)).max(self.scale(132)) as u32;
                details.itemHeight = (item.size.cy + self.scale(12)).max(self.scale(28)) as u32;
            }
            WM_DRAWITEM => {
                let details = (lparam.0 as *const DRAWITEMSTRUCT).as_ref()?;
                if details.CtlType != ODT_MENU {
                    return None;
                }
                self.draw(details, self.item(details.itemData)?);
            }
            _ => return None,
        }
        Some(LRESULT(1))
    }

    unsafe fn draw(&self, details: &DRAWITEMSTRUCT, item: &MenuItem) {
        let dc = details.hDC;
        let saved = SaveDC(dc);
        if saved == 0 {
            return;
        }
        let state = details.itemState.0;
        let brush = if state & (ODS_SELECTED.0 | ODS_HOTLIGHT.0) != 0 {
            SetDCBrushColor(dc, HIGHLIGHT);
            HBRUSH(GetStockObject(DC_BRUSH).0)
        } else {
            self.background
        };
        let bounds = details.rcItem;
        FillRect(dc, &bounds, brush);
        SelectObject(dc, HGDIOBJ(self.font.0));
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(
            dc,
            if state & (ODS_DISABLED.0 | ODS_GRAYED.0) != 0 {
                DISABLED
            } else {
                TEXT
            },
        );
        let y = bounds.top + (bounds.bottom - bounds.top - item.size.cy) / 2;
        if state & ODS_CHECKED.0 != 0 {
            let _ = TextOutW(dc, bounds.left + self.scale(9), y, &[0x2713]);
        }
        let label = PCWSTR(item.accessibility.pszWText.0);
        let _ = TextOutW(dc, bounds.left + self.scale(28), y, label.as_wide());
        let _ = RestoreDC(dc, saved);
    }
}

impl Drop for DarkMenu {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.background.0));
            let _ = DeleteObject(HGDIOBJ(self.font.0));
        }
    }
}
