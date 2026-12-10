//! The non-activating update notice shown while the desktop process is restarting.

use std::mem::size_of;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, SystemParametersInfoForDpi, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("RookieClip.UpdateNotice");
const TITLE: &str = "正在更新";
const DETAIL: &str = "留在原窗口，稍后打开快捷面板。";
const BODY_FORMAT: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_WORDBREAK.0 | DT_NOPREFIX.0);

pub(crate) struct Hint {
    window: HWND,
    _content: Box<Content>,
}

impl Hint {
    pub(crate) fn show(dark: bool) -> Option<Self> {
        let monitor = unsafe { MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY) };
        let mut screen = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !unsafe { GetMonitorInfoW(monitor, &mut screen) }.as_bool() {
            return None;
        }
        let mut dpi = unsafe { GetDpiForSystem() }.max(96);
        let mut vertical = dpi;
        let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut vertical) };
        Self::show_in(dark, screen.rcWork, dpi)
    }

    fn show_in(dark: bool, work_area: RECT, dpi: u32) -> Option<Self> {
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None).ok()?.0);
            if RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: CLASS,
                ..Default::default()
            }) == 0
                && windows::core::Error::from_thread().code()
                    != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS.to_hresult()
            {
                return None;
            }
            let scale = |length| length * dpi as i32 / 96;
            let margin = scale(16);
            let width = scale(336).min(work_area.right - work_area.left - 2 * margin);
            if width < scale(150) {
                return None;
            }
            let mut content = Box::new(Content::new(dark, instance, dpi, width)?);
            let height = content.height;
            let radius = content.radius;
            let window = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS,
                w!("RookieClip 正在更新。留在原窗口，稍后打开快捷面板。"),
                WS_POPUP,
                work_area.right - width - margin,
                work_area.bottom - height - margin,
                width,
                height,
                None,
                None,
                Some(instance),
                Some((&mut *content as *mut Content).cast()),
            )
            .ok()?;
            let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius, radius);
            if SetWindowRgn(window, Some(region), true) == 0 {
                let _ = DeleteObject(region.into());
            }
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(window);
            Some(Self {
                window,
                _content: content,
            })
        }
    }
}

impl Drop for Hint {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.window) };
    }
}

struct Content {
    title: Vec<u16>,
    detail: Vec<u16>,
    title_font: HFONT,
    detail_font: HFONT,
    icon: HICON,
    icon_size: i32,
    width: i32,
    height: i32,
    radius: i32,
    padding: i32,
    text_left: i32,
    title_height: i32,
    gap: i32,
    palette: Palette,
}

impl Content {
    unsafe fn new(dark: bool, instance: HINSTANCE, dpi: u32, width: i32) -> Option<Self> {
        let scale = |length| length * dpi as i32 / 96;
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        let _ = SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some((&mut metrics as *mut NONCLIENTMETRICSW).cast()),
            0,
            dpi,
        );
        let mut font = metrics.lfMessageFont;
        font.lfHeight = -scale(14);
        font.lfWeight = 400;
        let detail_font = CreateFontIndirectW(&font);
        font.lfHeight = -scale(16);
        font.lfWeight = 600;
        let title_font = CreateFontIndirectW(&font);
        let icon_size = scale(28);
        let icon = LoadImageW(
            Some(instance),
            PCWSTR(101usize as *const u16),
            IMAGE_ICON,
            icon_size,
            icon_size,
            LR_DEFAULTCOLOR,
        )
        .map_or(HICON::default(), |handle| HICON(handle.0));
        let padding = scale(15);
        let gap = scale(5);
        let text_left = padding
            + if icon.0.is_null() {
                0
            } else {
                icon_size + scale(12)
            };
        let mut content = Self {
            title: TITLE.encode_utf16().collect(),
            detail: DETAIL.encode_utf16().collect(),
            title_font,
            detail_font,
            icon,
            icon_size,
            width,
            height: 0,
            radius: scale(20),
            padding,
            text_left,
            title_height: 0,
            gap,
            palette: Palette::current(dark),
        };
        let dc = GetDC(None);
        if dc.0.is_null() {
            return None;
        }
        let mut title_rect = RECT {
            left: text_left,
            right: width - padding,
            ..Default::default()
        };
        let mut detail_rect = title_rect;
        let old = SelectObject(dc, title_font.into());
        let title_height = DrawTextW(
            dc,
            &mut content.title,
            &mut title_rect,
            BODY_FORMAT | DT_CALCRECT,
        );
        let _ = SelectObject(dc, detail_font.into());
        let mut single_line = detail_rect;
        DrawTextW(
            dc,
            &mut content.detail,
            &mut single_line,
            DT_SINGLELINE | DT_CALCRECT | DT_NOPREFIX,
        );
        if single_line.right > detail_rect.right {
            if let Some((first, second)) = DETAIL.split_once('，') {
                content.detail = format!("{first}，\n{second}").encode_utf16().collect();
            }
        }
        let detail_height = DrawTextW(
            dc,
            &mut content.detail,
            &mut detail_rect,
            BODY_FORMAT | DT_CALCRECT,
        );
        let _ = SelectObject(dc, old);
        ReleaseDC(None, dc);
        content.title_height = title_height;
        content.height = 2 * padding + (title_height + gap + detail_height).max(icon_size);
        Some(content)
    }

    unsafe fn draw(&mut self, dc: HDC) {
        let bounds = RECT {
            right: self.width,
            bottom: self.height,
            ..Default::default()
        };
        let outline = CreateSolidBrush(self.palette.outline);
        FillRect(dc, &bounds, outline);
        let _ = DeleteObject(outline.into());
        let body = CreateSolidBrush(self.palette.background);
        let old_brush = SelectObject(dc, body.into());
        let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
        let _ = RoundRect(
            dc,
            1,
            1,
            self.width - 1,
            self.height - 1,
            self.radius,
            self.radius,
        );
        let _ = SelectObject(dc, old_pen);
        let _ = SelectObject(dc, old_brush);
        let _ = DeleteObject(body.into());

        if !self.icon.0.is_null() {
            let _ = DrawIconEx(
                dc,
                self.padding,
                self.padding,
                self.icon,
                self.icon_size,
                self.icon_size,
                0,
                None,
                DI_NORMAL,
            );
        }
        let background = SetBkMode(dc, TRANSPARENT);
        let old_font = SelectObject(dc, self.title_font.into());
        let old_color = SetTextColor(dc, self.palette.title);
        let mut title_rect = RECT {
            left: self.text_left,
            top: self.padding,
            right: self.width - self.padding,
            bottom: self.padding + self.title_height,
        };
        DrawTextW(dc, &mut self.title, &mut title_rect, BODY_FORMAT);
        let _ = SelectObject(dc, self.detail_font.into());
        SetTextColor(dc, self.palette.detail);
        let mut detail_rect = RECT {
            top: self.padding + self.title_height + self.gap,
            bottom: self.height - self.padding,
            ..title_rect
        };
        DrawTextW(dc, &mut self.detail, &mut detail_rect, BODY_FORMAT);
        SetTextColor(dc, old_color);
        SetBkMode(dc, BACKGROUND_MODE(background as u32));
        let _ = SelectObject(dc, old_font);
    }
}

impl Drop for Content {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.title_font.into());
            let _ = DeleteObject(self.detail_font.into());
            if !self.icon.0.is_null() {
                let _ = DestroyIcon(self.icon);
            }
        }
    }
}

struct Palette {
    background: COLORREF,
    outline: COLORREF,
    title: COLORREF,
    detail: COLORREF,
}

impl Palette {
    fn current(dark: bool) -> Self {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        if unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                Some((&mut contrast as *mut HIGHCONTRASTW).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        }
        .is_ok()
            && contrast.dwFlags.contains(HCF_HIGHCONTRASTON)
        {
            let window = COLORREF(unsafe { GetSysColor(COLOR_WINDOW) });
            let text = COLORREF(unsafe { GetSysColor(COLOR_WINDOWTEXT) });
            return Self {
                background: window,
                outline: text,
                title: text,
                detail: text,
            };
        }
        // Use the Windows surface, border and text colors from ui/design.slint.
        let (background, outline, title, detail) = if dark {
            (0x1d252d, 0x35414b, 0xedf3f7, 0xaab8c3)
        } else {
            (0xffffff, 0xd8e1e6, 0x18272e, 0x526771)
        };
        let color = |rgb: u32| COLORREF((rgb & 0x00ff00) | ((rgb & 0xff) << 16) | (rgb >> 16));
        Self {
            background: color(background),
            outline: color(outline),
            title: color(title),
            detail: color(detail),
        }
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    let content = (GetWindowLongPtrW(window, GWLP_USERDATA) as *mut Content).as_mut();
    match (message, content) {
        (WM_PAINT, Some(content)) => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(window, &mut paint);
            content.draw(dc);
            let _ = EndPaint(window, &paint);
            LRESULT(0)
        }
        (WM_PRINT | WM_PRINTCLIENT, Some(content)) => {
            content.draw(HDC(wparam.0 as *mut _));
            LRESULT(0)
        }
        (WM_ERASEBKGND, _) => LRESULT(1),
        (WM_MOUSEACTIVATE, _) => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}
