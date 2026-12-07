use std::cell::Cell;

use rookieclip_core::config::{Appearance, Preferences, DEFAULT_UI_SCALE};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_HOTLIGHT, ODS_SELECTED,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

use super::{brand, win};

thread_local! {
    static STYLE: Cell<(Appearance, u32)> = const { Cell::new((Appearance::Light, 0x0d6968)) };
    static UI_SCALE: Cell<u32> = const { Cell::new(DEFAULT_UI_SCALE) };
}

pub(super) fn apply(preferences: &Preferences) {
    STYLE.with(|setting| setting.set((preferences.appearance, preferences.accent_rgb)));
    UI_SCALE.set(preferences.ui_scale_percent);
}

pub(super) fn ui_scale() -> u32 {
    UI_SCALE.get()
}

pub(super) const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

#[derive(Clone, Copy)]
pub(super) struct Theme {
    pub base: COLORREF,
    pub paper: COLORREF,
    pub soft: COLORREF,
    pub line: COLORREF,
    pub text: COLORREF,
    pub muted: COLORREF,
    pub accent: COLORREF,
    pub on_accent: COLORREF,
    pub selection: COLORREF,
    pub positive: COLORREF,
}

impl Theme {
    pub fn system() -> Self {
        let mut contrast = HIGHCONTRASTW {
            cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let high_contrast = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                Some((&mut contrast as *mut HIGHCONTRASTW).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
                && contrast.dwFlags.0 & HCF_HIGHCONTRASTON.0 != 0
        };
        if high_contrast {
            let system = |color| COLORREF(unsafe { GetSysColor(color) });
            return Self {
                base: system(COLOR_WINDOW),
                paper: system(COLOR_WINDOW),
                soft: system(COLOR_WINDOW),
                line: system(COLOR_WINDOWTEXT),
                text: system(COLOR_WINDOWTEXT),
                muted: system(COLOR_WINDOWTEXT),
                accent: system(COLOR_HIGHLIGHT),
                on_accent: system(COLOR_HIGHLIGHTTEXT),
                selection: system(COLOR_WINDOW),
                positive: system(COLOR_WINDOWTEXT),
            };
        }
        let (appearance, value) = STYLE.with(Cell::get);
        let r = (value >> 16) as u8;
        let g = (value >> 8) as u8;
        let b = value as u8;
        // Neutral surfaces use the Fluent UI v9 grey ramp. Brand accents remain
        // selectable, and system high contrast takes precedence.
        if appearance == Appearance::Dark {
            let light = |channel: u8| ((u16::from(channel) * 65 + 255 * 35) / 100) as u8;
            return Self {
                base: rgb(20, 20, 20),
                paper: rgb(31, 31, 31),
                soft: rgb(46, 46, 46),
                line: rgb(61, 61, 61),
                text: rgb(245, 245, 245),
                muted: rgb(173, 173, 173),
                accent: rgb(light(r), light(g), light(b)),
                on_accent: rgb(12, 20, 26),
                selection: rgb(38, 61, 69),
                positive: rgb(120, 218, 171),
            };
        }
        Self {
            base: rgb(245, 245, 245),
            paper: rgb(255, 255, 255),
            soft: rgb(240, 240, 240),
            line: rgb(224, 224, 224),
            text: rgb(36, 36, 36),
            muted: rgb(87, 87, 87),
            accent: rgb(r, g, b),
            on_accent: rgb(255, 255, 255),
            selection: rgb(229, 246, 243),
            positive: rgb(0, 116, 84),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Button {
    Text,
    Normal,
    Accent,
    Selected,
    Settings,
}

pub(super) fn font(hwnd: HWND, height: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -win::scale(hwnd, height),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        )
    }
}

pub(super) fn fill(dc: HDC, rect: RECT, color: COLORREF) {
    unsafe {
        let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
        let old = SetDCBrushColor(dc, color);
        FillRect(dc, &rect, brush);
        SetDCBrushColor(dc, old);
    }
}

pub(super) fn card(dc: HDC, rect: RECT, radius: i32, fill: COLORREF, border: COLORREF) {
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    unsafe {
        let previous_brush = SelectObject(dc, GetStockObject(DC_BRUSH));
        let previous_pen = SelectObject(dc, GetStockObject(DC_PEN));
        let old_brush = SetDCBrushColor(dc, fill);
        let old_pen = SetDCPenColor(dc, border);
        let _ = RoundRect(
            dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SetDCBrushColor(dc, old_brush);
        SetDCPenColor(dc, old_pen);
        SelectObject(dc, previous_pen);
        SelectObject(dc, previous_brush);
    }
}

pub(super) fn text(
    dc: HDC,
    label: &str,
    mut bounds: RECT,
    font: HFONT,
    color: COLORREF,
    flags: DRAW_TEXT_FORMAT,
) {
    if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
        return;
    }
    let mut text = win::wide(label);
    text.pop();
    unsafe {
        let old_font = SelectObject(dc, font.into());
        let old_mode = SetBkMode(dc, TRANSPARENT);
        let old_color = SetTextColor(dc, color);
        DrawTextW(dc, &mut text, &mut bounds, flags | DT_NOPREFIX);
        SelectObject(dc, old_font);
        SetTextColor(dc, old_color);
        SetBkMode(dc, BACKGROUND_MODE(old_mode as u32));
    }
}

pub(super) fn button(
    hwnd: HWND,
    draw: &DRAWITEMSTRUCT,
    font: HFONT,
    style: Button,
    palette: Theme,
) {
    let flags = draw.itemState.0;
    let disabled = flags & ODS_DISABLED.0 != 0;
    let active = flags & (ODS_SELECTED.0 | ODS_HOTLIGHT.0) != 0;
    let focused = flags & ODS_FOCUS.0 != 0;
    let (fill_color, border, ink) = if disabled {
        (palette.soft, palette.line, palette.muted)
    } else {
        match style {
            Button::Accent => (palette.accent, palette.accent, palette.on_accent),
            Button::Selected => (palette.selection, palette.accent, palette.accent),
            Button::Text if !active => (palette.base, palette.base, palette.muted),
            Button::Normal | Button::Text | Button::Settings => (
                if active { palette.soft } else { palette.paper },
                palette.line,
                palette.text,
            ),
        }
    };
    let dc = draw.hDC;
    let bounds = draw.rcItem;
    fill(dc, bounds, palette.base);
    card(
        dc,
        bounds,
        win::scale(hwnd, 12),
        fill_color,
        if focused { palette.accent } else { border },
    );
    let dark =
        (fill_color.0 & 0xff) + ((fill_color.0 >> 8) & 0xff) + ((fill_color.0 >> 16) & 0xff) < 384;
    if !matches!(style, Button::Settings) || !brand::gear(dc, bounds, win::scale(hwnd, 17), dark) {
        let label = win::text(draw.hwndItem);
        text(
            dc,
            &label,
            bounds,
            font,
            ink,
            DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }
    if focused {
        let mut focus = bounds;
        focus.left += 3;
        focus.top += 3;
        focus.right -= 3;
        focus.bottom -= 3;
        let _ = unsafe { DrawFocusRect(dc, &focus) };
    }
}

fn stroke(dc: HDC, points: &[POINT], width: i32, color: COLORREF) {
    unsafe {
        let pen = CreatePen(PS_SOLID, width, color);
        let old = SelectObject(dc, pen.into());
        let _ = Polyline(dc, points);
        SelectObject(dc, old);
        let _ = DeleteObject(pen.into());
    }
}

pub(super) fn magnifier(hwnd: HWND, dc: HDC, bounds: RECT, palette: Theme) {
    let s = |px| win::scale(hwnd, px);
    let x = bounds.left + s(14);
    let y = bounds.top + s(13);
    unsafe {
        let pen = CreatePen(PS_SOLID, s(2), palette.muted);
        let old_pen = SelectObject(dc, pen.into());
        let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        let _ = Ellipse(dc, x, y, x + s(12), y + s(12));
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(pen.into());
    }
    stroke(
        dc,
        &[
            POINT {
                x: x + s(10),
                y: y + s(10),
            },
            POINT {
                x: x + s(15),
                y: y + s(15),
            },
        ],
        s(2),
        palette.muted,
    );
}
