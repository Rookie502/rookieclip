//! Native Windows views. The window procedure lays out children synchronously,
//! including while Windows owns the interactive move and resize message loop.

use std::cell::{Cell, RefCell};
use std::io;
use std::mem::size_of;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use rookieclip_core::storage::ClipOrigin;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::{SS_CENTER, SS_ENDELLIPSIS};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, SetScrollInfo, DRAWITEMSTRUCT, ICC_STANDARD_CLASSES,
    INITCOMMONCONTROLSEX, ODS_FOCUS, ODS_SELECTED,
};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::assets::{Bitmap, Cache, Key, Visual};
use super::{layout, theme};
use theme::{Button, Theme};

pub(super) const CLASS: PCWSTR = w!("RookieClip.Desktop.v2");
pub(super) const COMMAND: u32 = WM_APP + 11;
pub(super) const CLOSE: u32 = WM_APP + 12;
pub(super) const QUICK_RESIZED: u32 = WM_APP + 13;
pub(super) const QUICK_CLICK: u32 = WM_APP + 14;
pub(super) const SEARCH: i32 = 101;
pub(super) const LIST: i32 = 102;
pub(super) const ACTION: i32 = 103;
pub(super) const SETTINGS: i32 = 106;
pub(super) const PIN: i32 = 107;
pub(super) const LATEST: i32 = 108;
pub(super) const FIRST_FILTER: i32 = 110;
pub(super) const FILTER_LABELS: [&str; layout::FILTERS] =
    ["全部", "文本", "图片", "文件", "链接", "收藏"];
pub(super) const DISMISS: i32 = 116;
pub(super) const OWNER_BUTTON: WINDOW_STYLE = WINDOW_STYLE(BS_OWNERDRAW as u32);
pub(super) const OWNER_LIST: WINDOW_STYLE =
    WINDOW_STYLE((LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS) as u32);
const TITLE: i32 = 104;
const STATUS: i32 = 105;
const EMPTY: i32 = 109;
const EDIT_LIMIT: u32 = 0x00c5;
const EDIT_MARGINS: u32 = 0x00d3;
const QUICK_DEFAULT_SIZE: (i32, i32) = (458, 540);

#[derive(Clone, Copy)]
struct HistoryControls {
    title: HWND,
    search: HWND,
    filters: [HWND; layout::FILTERS],
    list: HWND,
    empty: HWND,
    status: HWND,
    pin: Option<HWND>,
    latest: HWND,
    action: HWND,
    settings: HWND,
    dismiss: Option<HWND>,
}

#[derive(Clone, Copy)]
pub(super) struct SettingsControls {
    pub title: HWND,
    pub devices_label: HWND,
    pub tailnet: HWND,
    pub devices: HWND,
    pub devices_empty: HWND,
    pub discover: HWND,
    pub alias: HWND,
    pub rename: HWND,
    pub unpair: HWND,
    pub refresh: HWND,
    pub host: HWND,
    pub code: HWND,
    pub join: HWND,
    pub confirm: HWND,
    pub cancel: HWND,
    pub notice: HWND,
    pub sync_label: HWND,
    pub pair_label: HWND,
    pub status: HWND,
    pub toggle: HWND,
    pub activity: HWND,
}

enum Controls {
    History { items: HistoryControls, quick: bool },
    Settings(SettingsControls),
}

#[derive(Clone, Copy)]
pub(super) enum ClipType {
    Text,
    Image,
    File,
    Link,
}

impl ClipType {
    fn label(self) -> &'static str {
        match self {
            Self::Text => "文本",
            Self::Image => "图片",
            Self::File => "文件",
            Self::Link => "链接",
        }
    }
}

pub(super) struct Row {
    pub id: i64,
    pub origin: ClipOrigin,
    pub caption: String,
    pub created_at: i64,
    pub image: Option<[u8; 32]>,
    pub kind: ClipType,
    pub pinned: bool,
    pub favorite: bool,
}

pub(super) struct DeviceRow {
    pub name: String,
    pub address: String,
    pub online: bool,
    pub paired: bool,
}

pub(super) struct Frame {
    hwnd: HWND,
    controls: Controls,
    palette: Cell<Theme>,
    fonts: Cell<[HFONT; 4]>,
    filter: Cell<usize>,
    pinned: Cell<bool>,
    positioning: Cell<bool>,
    sizing: Cell<bool>,
    quick_size: Cell<(i32, i32)>,
    pressed_row: Cell<Option<i64>>,
    clicked_row: Cell<Option<i64>>,
    cards: Cell<(i32, i32)>,
    scroll: Cell<i32>,
    selected: Cell<Option<usize>>,
    rows: RefCell<Vec<Row>>,
    devices: RefCell<Vec<DeviceRow>>,
    assets: Option<Rc<RefCell<Cache>>>,
}

impl Frame {
    fn attach(hwnd: HWND, controls: Controls, assets: Option<Rc<RefCell<Cache>>>) -> Box<Self> {
        let frame = Box::new(Self {
            hwnd,
            controls,
            palette: Cell::new(Theme::system()),
            fonts: Cell::new([HFONT::default(); 4]),
            filter: Cell::new(0),
            pinned: Cell::new(true),
            positioning: Cell::new(false),
            sizing: Cell::new(false),
            quick_size: Cell::new(QUICK_DEFAULT_SIZE),
            pressed_row: Cell::new(None),
            clicked_row: Cell::new(None),
            cards: Cell::new((0, 0)),
            scroll: Cell::new(0),
            selected: Cell::new(None),
            rows: RefCell::new(Vec::new()),
            devices: RefCell::new(Vec::new()),
            assets,
        });
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&*frame as *const Self) as isize) };
        frame.update_fonts();
        frame.layout();
        frame
    }

    pub fn settings(hwnd: HWND, items: SettingsControls) -> Box<Self> {
        Self::attach(hwnd, Controls::Settings(items), None)
    }

    fn min_size(&self) -> (i32, i32) {
        match self.controls {
            Controls::History { .. } => layout::HISTORY_MIN,
            Controls::Settings(_) => layout::SETTINGS_MIN,
        }
    }

    fn is_quick(&self) -> bool {
        matches!(self.controls, Controls::History { quick: true, .. })
    }

    fn list(&self) -> HWND {
        match self.controls {
            Controls::History { items, .. } => items.list,
            Controls::Settings(items) => items.devices,
        }
    }

    fn update_fonts(&self) {
        let hwnd = self.hwnd;
        let quick = self.is_quick();
        let fonts = [
            theme::font(hwnd, if quick { 19 } else { 25 }, 650),
            theme::font(hwnd, 15, 400),
            theme::font(hwnd, 15, 600),
            theme::font(hwnd, if quick { 12 } else { 13 }, 400),
        ];
        let old = self.fonts.replace(fonts);
        let assign = |item, role| set_font(item, fonts[role]);
        let list_height = match self.controls {
            Controls::History { items, .. } => {
                assign(items.title, 0);
                assign(items.search, 1);
                assign(items.list, 1);
                assign(items.empty, 1);
                assign(items.status, 3);
                layout::ROW_HEIGHT
            }
            Controls::Settings(items) => {
                assign(items.title, 0);
                assign(items.devices_label, 2);
                assign(items.devices_empty, 3);
                assign(items.tailnet, 3);
                assign(items.code, 1);
                assign(items.alias, 1);
                assign(items.notice, 3);
                assign(items.sync_label, 2);
                assign(items.pair_label, 2);
                assign(items.status, 1);
                assign(items.activity, 3);
                layout::DEVICE_HEIGHT
            }
        };
        let list = self.list();
        let top = list_value(list, LB_GETTOPINDEX);
        unsafe {
            SendMessageW(
                list,
                LB_SETITEMHEIGHT,
                Some(WPARAM(0)),
                Some(LPARAM(scale(hwnd, list_height) as isize)),
            );
            SendMessageW(list, LB_SETTOPINDEX, Some(WPARAM(top)), None);
        }
        delete_fonts(old);
    }

    fn layout(&self) {
        let (width, height) = client_size(self.hwnd);
        if width <= 0 || height <= 0 {
            return;
        }
        self.cards.set((width, height));
        let mut positions = Vec::with_capacity(28);
        let display_height = if matches!(self.controls, Controls::Settings(_)) {
            height.max(455)
        } else {
            height
        };
        let offset = self.scroll.get().clamp(0, display_height - height);
        self.scroll.set(offset);
        let mut place = |child, mut rect: layout::Rect| {
            rect[1] -= offset;
            positions.push((child, rect));
        };
        match self.controls {
            Controls::History { items, quick } => {
                let geo = layout::history(width, height, quick);
                for (child, rect) in [
                    (items.title, geo.title),
                    (items.search, geo.search),
                    (items.list, geo.list),
                    (items.empty, geo.empty),
                    (items.status, geo.status),
                    (items.latest, geo.latest),
                    (items.action, geo.action),
                    (items.settings, geo.settings),
                ]
                .into_iter()
                .chain(items.filters.into_iter().zip(geo.tabs))
                {
                    place(child, rect);
                }
                if let Some(pin) = items.pin {
                    place(pin, geo.pin);
                }
                if let Some(dismiss) = items.dismiss {
                    place(dismiss, geo.dismiss);
                }
            }
            Controls::Settings(items) => {
                let geo = layout::settings(width, display_height);
                set_scrollbar(self.hwnd, display_height, height, offset);
                for (child, rect) in [
                    (items.title, geo.title),
                    (items.devices_label, geo.devices_label),
                    (items.tailnet, geo.tailnet),
                    (items.devices, geo.devices),
                    (items.devices_empty, geo.devices_empty),
                    (items.discover, geo.discover),
                    (items.alias, geo.alias),
                    (items.rename, geo.rename),
                    (items.unpair, geo.unpair),
                    (items.refresh, geo.refresh),
                    (items.host, geo.host),
                    (items.code, geo.code),
                    (items.join, geo.join),
                    (items.confirm, geo.confirm),
                    (items.cancel, geo.cancel),
                    (items.notice, geo.notice),
                    (items.sync_label, geo.sync_label),
                    (items.pair_label, geo.pair_label),
                    (items.status, geo.status),
                    (items.toggle, geo.toggle),
                    (items.activity, geo.activity),
                ] {
                    place(child, rect);
                }
            }
        }
        layout_batch(self.hwnd, &positions);
    }

    fn position(&self, monitor: HMONITOR, width: i32, height: i32, bottom_right: bool) {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            return;
        }
        let dpi = monitor_dpi(monitor, self.hwnd);
        let margin = layout::scale(18, dpi);
        let work = info.rcWork;
        let (outer_width, outer_height) = full_size(self.hwnd, width, height, dpi);
        let width = outer_width.min((work.right - work.left - margin * 2).max(1));
        let height = outer_height.min((work.bottom - work.top - margin * 2).max(1));
        let (x, y) = if bottom_right {
            (work.right - margin - width, work.bottom - margin - height)
        } else {
            (
                (work.left + work.right - width) / 2,
                (work.top + work.bottom - height) / 2,
            )
        };
        self.positioning.set(true);
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                None,
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
            )
        };
        self.positioning.set(false);
        self.layout();
    }

    fn initial_size(&self, width: i32, height: i32) {
        let owner = unsafe { GetWindow(self.hwnd, GW_OWNER) }.unwrap_or(self.hwnd);
        let monitor = unsafe { MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST) };
        self.position(monitor, width, height, false);
    }

    fn paint(&self, dc: HDC, bounds: RECT) {
        let palette = self.palette.get();
        theme::fill(dc, bounds, palette.base);
        let (width, height) = self.cards.get();
        let dpi = content_dpi(self.hwnd);
        let rect = |mut geo: layout::Rect| {
            geo[1] -= self.scroll.get();
            pixels(geo, dpi)
        };
        let shell = |geo| {
            theme::card(
                dc,
                rect(geo),
                scale(self.hwnd, 14),
                palette.paper,
                palette.line,
            )
        };
        match self.controls {
            Controls::History { quick, .. } => {
                let geo = layout::history(width, height, quick);
                super::brand::badge(dc, rect(geo.brand));
                shell(geo.search_card);
                shell(geo.list_card);
                if let Some(detail) = geo.detail {
                    shell(detail);
                    self.paint_detail(dc, rect(detail), palette);
                }
                theme::magnifier(self.hwnd, dc, rect(geo.search_card), palette);
            }
            Controls::Settings(_) => {
                let geo = layout::settings(width, height.max(455));
                super::brand::badge(dc, rect(geo.brand));
                shell(geo.device_card);
                shell(geo.pair_card);
                shell(geo.code_card);
                shell(geo.sync_card);
                shell([geo.alias[0] - 5, geo.alias[1] - 6, geo.alias[2] + 12, 31]);
            }
        }
    }

    fn paint_detail(&self, dc: HDC, bounds: RECT, palette: Theme) {
        let s = |value| scale(self.hwnd, value);
        let fonts = self.fonts.get();
        let left = bounds.left + s(16);
        let right = bounds.right - s(16);
        let label = |top: i32, height: i32| RECT {
            left,
            right,
            top: bounds.top + s(top),
            bottom: (bounds.top + s(top + height)).min(bounds.bottom),
        };
        let rows = self.rows.borrow();
        let Some(row) = self.selected.get().and_then(|index| rows.get(index)) else {
            theme::text(
                dc,
                "选中一条记录以预览",
                label(18, 42),
                fonts[1],
                palette.muted,
                DT_SINGLELINE,
            );
            return;
        };
        let origin = match &row.origin {
            ClipOrigin::App(path) => path
                .file_name()
                .and_then(|p| p.to_str())
                .unwrap_or("来源未知"),
            ClipOrigin::Device { name, .. } => name,
            ClipOrigin::Remote => "设备未记录",
            ClipOrigin::Unknown => "来源未知",
        };
        theme::text(
            dc,
            origin,
            label(16, 24),
            fonts[2],
            palette.text,
            DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        let summary = format!(
            "{}  ·  {}{}{}",
            row.kind.label(),
            relative_time(row.created_at),
            if row.pinned { "  ·  已置顶" } else { "" },
            if row.favorite { "  ·  已收藏" } else { "" }
        );
        theme::text(
            dc,
            &summary,
            label(45, 23),
            fonts[3],
            palette.muted,
            DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        let separator = bounds.top + s(74);
        theme::fill(
            dc,
            RECT {
                left,
                right,
                top: separator,
                bottom: separator + 1,
            },
            palette.line,
        );
        let mut body = label(89, 700);
        if let (Some(hash), Some(cache)) = (&row.image, self.assets.as_ref()) {
            let cache = cache.borrow();
            if let Some(Visual::Bitmap(bitmap)) = cache
                .get(&Key::Detail(*hash))
                .or_else(|| cache.get(&Key::Image(*hash)))
            {
                let available = body.bottom - body.top - s(32);
                if available > s(25) {
                    let preview = RECT {
                        bottom: body.top + available.min(s(266)),
                        ..body
                    };
                    draw_bitmap(dc, bitmap, preview, (preview.right - preview.left).max(1));
                    body.top = preview.bottom + s(8);
                }
            }
        }
        theme::text(
            dc,
            &row.caption,
            body,
            fonts[1],
            palette.text,
            DT_WORDBREAK | DT_EDITCONTROL | DT_END_ELLIPSIS,
        );
    }

    fn draw(&self, item: &DRAWITEMSTRUCT) {
        let palette = self.palette.get();
        let fonts = self.fonts.get();
        match self.controls {
            Controls::History { items, .. } if item.hwndItem == items.list => {
                self.draw_clip(item, palette, fonts);
            }
            Controls::Settings(items) if item.hwndItem == items.devices => {
                self.draw_device(item, palette, fonts);
            }
            Controls::History { items, quick } => {
                let role = match item.CtlID as i32 {
                    ACTION => Button::Accent,
                    PIN if self.pinned.get() => Button::Selected,
                    SETTINGS if quick => Button::Settings,
                    PIN | SETTINGS => Button::Normal,
                    id if id == FIRST_FILTER + self.filter.get() as i32 => Button::Selected,
                    _ => Button::Text,
                };
                if item.hwndItem != items.empty {
                    theme::button(self.hwnd, item, fonts[2], role, palette);
                }
            }
            Controls::Settings(items) => {
                let role = if [items.host, items.toggle, items.confirm].contains(&item.hwndItem) {
                    Button::Accent
                } else {
                    Button::Normal
                };
                theme::button(self.hwnd, item, fonts[2], role, palette);
            }
        }
    }

    fn row_background(&self, item: &DRAWITEMSTRUCT, palette: Theme) {
        let bound = item.rcItem;
        let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
        theme::fill(item.hDC, bound, palette.paper);
        if selected {
            let pad = scale(self.hwnd, 4);
            theme::card(
                item.hDC,
                RECT {
                    left: bound.left + pad,
                    top: bound.top + pad,
                    right: bound.right - pad,
                    bottom: bound.bottom - pad,
                },
                scale(self.hwnd, 13),
                palette.selection,
                palette.accent,
            );
        } else {
            theme::fill(
                item.hDC,
                RECT {
                    left: bound.left + scale(self.hwnd, 13),
                    right: bound.right - scale(self.hwnd, 13),
                    top: bound.bottom - 1,
                    bottom: bound.bottom,
                },
                palette.line,
            );
        }
        if item.itemState.0 & ODS_FOCUS.0 != 0 {
            let focus = RECT {
                left: bound.left + 6,
                top: bound.top + 6,
                right: bound.right - 6,
                bottom: bound.bottom - 6,
            };
            let _ = unsafe { DrawFocusRect(item.hDC, &focus) };
        }
    }

    fn draw_clip(&self, item: &DRAWITEMSTRUCT, palette: Theme, fonts: [HFONT; 4]) {
        let rows = self.rows.borrow();
        let rect = item.rcItem;
        let dc = item.hDC;
        let Some(row) = rows.get(item.itemID as usize) else {
            theme::fill(dc, rect, palette.paper);
            return;
        };
        self.row_background(item, palette);
        let quick = self.is_quick();
        let s = |px| scale(self.hwnd, px);
        let assets = self.assets.as_ref().map(|cache| cache.borrow());
        let app = match (&row.origin, &assets) {
            (ClipOrigin::App(path), Some(cache)) => {
                match cache.get(&Key::Application(path.clone())) {
                    Some(Visual::App(app)) => Some(app),
                    _ => None,
                }
            }
            _ => None,
        };
        let name = match (&row.origin, app) {
            (_, Some(app)) => app.name.as_str(),
            (ClipOrigin::App(path), None) => path
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or(row.kind.label()),
            (ClipOrigin::Remote, _) => "设备未记录",
            (ClipOrigin::Device { name, .. }, _) => name.as_str(),
            _ => row.kind.label(),
        };
        let icon_box = RECT {
            left: rect.left + s(14),
            top: rect.top + s(14),
            right: rect.left + s(48),
            bottom: rect.top + s(48),
        };
        theme::card(dc, icon_box, s(11), palette.soft, palette.soft);
        if let Some(icon) = app.map(|app| app.icon()).filter(|icon| !icon.is_invalid()) {
            let _ = unsafe {
                DrawIconEx(
                    dc,
                    icon_box.left + s(6),
                    icon_box.top + s(6),
                    icon,
                    s(22),
                    s(22),
                    0,
                    None,
                    DI_NORMAL,
                )
            };
        } else {
            theme::text(
                dc,
                row.kind.label(),
                icon_box,
                fonts[3],
                palette.accent,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
        let left = rect.left + s(58);
        let right = rect.right - s(16);
        let top = rect.top + s(12);
        theme::text(
            dc,
            name,
            RECT {
                left,
                top,
                right: right - s(86),
                bottom: top + s(21),
            },
            fonts[if quick { 3 } else { 2 }],
            palette.text,
            DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        theme::text(
            dc,
            &relative_time(row.created_at),
            RECT {
                left: right - s(86),
                right,
                top,
                bottom: top + s(20),
            },
            fonts[3],
            palette.muted,
            DT_RIGHT | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        let mut body = RECT {
            left,
            right,
            top: rect.top + s(35),
            bottom: rect.bottom - s(10),
        };
        if let (Some(hash), Some(cache)) = (&row.image, assets.as_ref()) {
            if let Some(Visual::Bitmap(bitmap)) = cache.get(&Key::Image(*hash)) {
                let size = draw_bitmap(dc, bitmap, body, s(if quick { 64 } else { 116 }));
                body.left += size + s(12);
                if !quick {
                    body.top += s(7);
                }
            }
        }
        let compact_image = quick && matches!(row.kind, ClipType::Image);
        theme::text(
            dc,
            &row.caption,
            body,
            fonts[if compact_image { 3 } else { 1 }],
            palette.muted,
            if compact_image {
                DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS
            } else {
                DT_WORDBREAK | DT_END_ELLIPSIS | DT_EDITCONTROL
            },
        );
    }

    fn draw_device(&self, item: &DRAWITEMSTRUCT, palette: Theme, fonts: [HFONT; 4]) {
        let devices = self.devices.borrow();
        let rect = item.rcItem;
        let dc = item.hDC;
        let Some(device) = devices.get(item.itemID as usize) else {
            theme::fill(dc, rect, palette.paper);
            return;
        };
        self.row_background(item, palette);
        let s = |px| scale(self.hwnd, px);
        let left = rect.left + s(16);
        let right = rect.right - s(16);
        let name_top = rect.top + s(7);
        let name_end = right - s(110);
        theme::text(
            dc,
            &device.name,
            RECT {
                left,
                right: name_end,
                top: name_top,
                bottom: name_top + s(21),
            },
            fonts[2],
            palette.text,
            DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        theme::text(
            dc,
            &device.address,
            RECT {
                left,
                right: name_end,
                top: name_top + s(22),
                bottom: rect.bottom - s(3),
            },
            fonts[3],
            palette.muted,
            DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        let badge = RECT {
            left: right - s(109),
            right,
            top: rect.top + s(13),
            bottom: rect.bottom - s(13),
        };
        let status = match (device.online, device.paired) {
            (true, true) => "在线 · 已配对",
            (true, false) => "在线 · 未配对",
            (false, true) => "离线 · 已配对",
            (false, false) => "离线",
        };
        let (fill, ink) = if device.online {
            (palette.selection, palette.positive)
        } else {
            (palette.soft, palette.muted)
        };
        theme::card(dc, badge, s(12), fill, fill);
        theme::text(
            dc,
            status,
            badge,
            fonts[3],
            ink,
            DT_SINGLELINE | DT_CENTER | DT_VCENTER,
        );
    }

    pub fn set_devices(&self, rows: Vec<DeviceRow>, selected: Option<usize>) {
        let empty = rows.is_empty();
        let strings: Vec<_> = rows
            .iter()
            .map(|item| wide(&format!("{} {}", item.name, item.address)))
            .collect();
        self.devices.replace(rows);
        set_list(self.list(), strings, selected, 0);
        if let Controls::Settings(items) = self.controls {
            let _ =
                unsafe { ShowWindow(items.devices_empty, if empty { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    pub fn refresh_theme(&self) {
        self.palette.set(Theme::system());
        invalidate_family(self.hwnd);
    }

    pub fn refresh_scale(&self) {
        self.update_fonts();
        self.layout();
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        delete_fonts(self.fonts.get());
    }
}

pub(super) struct View {
    pub hwnd: HWND,
    pub search: HWND,
    pub list: HWND,
    controls: HistoryControls,
    frame: Box<Frame>,
}

impl View {
    pub(super) fn new(
        instance: HINSTANCE,
        quick: bool,
        assets: Rc<RefCell<Cache>>,
        parent: Option<HWND>,
    ) -> windows::core::Result<Self> {
        let (caption, extended, style) = if parent.is_some() {
            (w!("剪贴板历史"), WS_EX_CONTROLPARENT, WS_CHILD)
        } else if quick {
            (
                w!("RookieClip 快捷面板"),
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                WS_POPUP | WS_THICKFRAME,
            )
        } else {
            (
                w!("RookieClip 剪贴板历史"),
                WS_EX_APPWINDOW | WS_EX_TOPMOST,
                WS_OVERLAPPEDWINDOW,
            )
        };
        let hwnd = unsafe {
            CreateWindowExW(
                extended,
                CLASS,
                caption,
                style | WS_CLIPCHILDREN,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                680,
                610,
                parent,
                None,
                Some(instance),
                None,
            )?
        };
        let create = || -> windows::core::Result<_> {
            let child =
                |class, label, style, id| make_control(hwnd, instance, class, label, style, id);
            let button = |label, id| child(w!("BUTTON"), label, OWNER_BUTTON | WS_TABSTOP, id);
            let title = child(
                w!("STATIC"),
                if quick {
                    w!("RookieClip")
                } else {
                    w!("剪贴板历史")
                },
                WINDOW_STYLE(SS_ENDELLIPSIS.0),
                TITLE,
            )?;
            let search = child(
                w!("EDIT"),
                w!(""),
                WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                SEARCH,
            )?;
            let list = child(
                w!("LISTBOX"),
                w!(""),
                WS_TABSTOP | WS_VSCROLL | OWNER_LIST,
                LIST,
            )?;
            let status = child(w!("STATIC"), w!(""), WINDOW_STYLE(SS_ENDELLIPSIS.0), STATUS)?;
            let empty = child(
                w!("STATIC"),
                w!("暂无剪贴板条目"),
                WINDOW_STYLE(SS_CENTER.0),
                EMPTY,
            )?;
            let action = button(
                if quick {
                    w!("全部历史")
                } else {
                    w!("复制选中项")
                },
                ACTION,
            )?;
            let settings = button(if quick { w!("设置") } else { w!("操作") }, SETTINGS)?;
            let latest = button(w!("最新"), LATEST)?;
            let pin = if quick {
                None
            } else {
                Some(button(w!("已置顶"), PIN)?)
            };
            let dismiss = if quick {
                Some(button(w!("×"), DISMISS)?)
            } else {
                None
            };
            let mut filters = [HWND::default(); layout::FILTERS];
            for (index, (handle, label)) in filters.iter_mut().zip(FILTER_LABELS).enumerate() {
                let label = wide(label);
                *handle = button(PCWSTR(label.as_ptr()), FIRST_FILTER + index as i32)?;
            }
            let controls = HistoryControls {
                title,
                search,
                list,
                status,
                empty,
                action,
                settings,
                latest,
                pin,
                dismiss,
                filters,
            };
            unsafe {
                SendMessageW(search, EDIT_LIMIT, Some(WPARAM(256)), None);
                SendMessageW(search, EDIT_MARGINS, Some(WPARAM(3)), Some(LPARAM(0)));
            }
            cue(search, w!("搜索剪贴板历史"));
            if quick
                && !unsafe { SetWindowSubclass(list, Some(quick_list_click), 1, hwnd.0 as usize) }
                    .as_bool()
            {
                return Err(windows::core::Error::from_thread());
            }
            let frame = Frame::attach(
                hwnd,
                Controls::History {
                    items: controls,
                    quick,
                },
                Some(assets),
            );
            if !quick && parent.is_none() {
                frame.initial_size(690, 595);
            }
            let _ = unsafe { EnableWindow(latest, false) };
            let _ = unsafe { EnableWindow(action, quick) };
            Ok(Self {
                hwnd,
                search,
                list,
                controls,
                frame,
            })
        };
        let view = create();
        if view.is_err() {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        view
    }

    pub fn show_near_cursor(&self) {
        let mut point = POINT::default();
        let _ = unsafe { GetCursorPos(&mut point) };
        let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
        let (width, height) = self.quick_size();
        self.frame.position(monitor, width, height, true);
    }

    pub fn quick_size(&self) -> (i32, i32) {
        self.frame.quick_size.get()
    }

    pub fn take_quick_click(&self) -> Option<i64> {
        self.frame.clicked_row.take()
    }

    pub fn set_quick_size(&self, size: Option<(i32, i32)>) {
        if let Some((width, height)) = size {
            let (min_width, min_height) = layout::HISTORY_MIN;
            self.frame.quick_size.set((
                width.clamp(min_width, 16384),
                height.clamp(min_height, 16384),
            ));
        }
    }

    pub fn show(&self) {
        show_foreground(self.hwnd, self.search);
    }

    pub fn status(&self, message: &str) {
        set_text(self.controls.status, message);
    }

    pub fn empty(&self, message: &str) {
        set_text(self.controls.empty, message);
    }

    pub fn set_rows(&self, rows: Vec<Row>, selection: usize, top: usize) {
        let count = rows.len();
        let strings: Vec<_> = rows.iter().map(|row| wide(&row.caption)).collect();
        self.frame.rows.replace(rows);
        let _ = unsafe {
            ShowWindow(
                self.controls.empty,
                if count == 0 { SW_SHOWNA } else { SW_HIDE },
            )
        };
        let _ = unsafe {
            EnableWindow(
                self.controls.action,
                count > 0 || self.controls.dismiss.is_some(),
            )
        };
        set_list(self.list, strings, (count > 0).then_some(selection), top);
        self.update_selection();
        self.refresh_scroll_ui();
    }

    pub fn filter(&self, index: usize) {
        self.frame.filter.set(index);
        for filter in self.controls.filters {
            redraw(filter);
        }
    }

    pub fn toggle_pin(&self) {
        let Some(pin) = self.controls.pin else { return };
        let pinned = !self.frame.pinned.get();
        let ok = unsafe {
            SetWindowPos(
                root(self.hwnd),
                Some(if pinned { HWND_TOPMOST } else { HWND_NOTOPMOST }),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        }
        .is_ok();
        if ok {
            self.frame.pinned.set(pinned);
            set_text(pin, if pinned { "已置顶" } else { "置顶" });
            redraw(pin);
        }
    }

    pub fn set_pin(&self, enabled: bool) {
        self.frame.pinned.set(enabled);
        if let Some(pin) = self.controls.pin {
            set_text(pin, if enabled { "已置顶" } else { "置顶" });
            redraw(pin);
        }
    }

    pub fn refresh_theme(&self) {
        self.frame.refresh_theme();
    }

    pub fn refresh_scale(&self) {
        self.frame.refresh_scale();
    }

    pub fn tab_controls(&self) -> impl Iterator<Item = HWND> {
        [self.search, self.list]
            .into_iter()
            .chain(self.controls.filters)
            .chain([
                self.controls.latest,
                self.controls.action,
                self.controls.settings,
            ])
            .chain(self.controls.pin)
            .chain(self.controls.dismiss)
            .filter(|item| {
                unsafe { windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(*item) }
                    .as_bool()
            })
    }

    pub fn button_id(&self, hwnd: HWND) -> Option<i32> {
        self.tab_controls()
            .filter(|item| *item != self.search && *item != self.list)
            .find(|item| *item == hwnd)
            .map(|item| unsafe { GetDlgCtrlID(item) })
    }

    pub fn visible_rows(&self, count: usize) -> std::ops::Range<usize> {
        if !unsafe { IsWindowVisible(self.hwnd) }.as_bool()
            || unsafe { IsIconic(self.hwnd) }.as_bool()
        {
            return 0..0;
        }
        let top = self.top();
        top.min(count)..(top + self.page_size() + 2).min(count)
    }

    pub fn redraw_rows(&self) {
        redraw(self.list);
        if self.has_detail() {
            redraw(self.hwnd);
        }
    }

    pub fn has_detail(&self) -> bool {
        let (width, height) = self.frame.cards.get();
        layout::history(width, height, self.controls.dismiss.is_some())
            .detail
            .is_some()
            && unsafe { IsWindowVisible(self.hwnd) }.as_bool()
    }

    pub fn update_selection(&self) {
        self.frame.selected.set(self.selection());
        if self.has_detail() {
            redraw(self.hwnd);
        }
    }

    pub fn refresh_scroll_ui(&self) {
        let enabled = unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(self.controls.latest)
        }
        .as_bool();
        let should_enable = self.top() > 0;
        if enabled != should_enable {
            let _ = unsafe { EnableWindow(self.controls.latest, should_enable) };
        }
    }

    pub fn top(&self) -> usize {
        list_value(self.list, LB_GETTOPINDEX)
    }

    pub fn scroll_rows(&self, rows: isize, count: usize) {
        if rows == 0 || count == 0 {
            return;
        }
        let current = self.top();
        let last_page = count.saturating_sub(self.page_size()).max(current);
        let next = current.saturating_add_signed(rows).min(last_page);
        if next != current {
            list_index(self.list, LB_SETTOPINDEX, next);
            self.refresh_scroll_ui();
        }
    }

    pub fn latest(&self) {
        self.select(0);
        list_index(self.list, LB_SETTOPINDEX, 0);
        self.refresh_scroll_ui();
    }

    pub fn page_size(&self) -> usize {
        let mut bounds = RECT::default();
        let _ = unsafe { GetClientRect(self.list, &mut bounds) };
        (bounds.bottom.max(0) / scale(self.hwnd, layout::ROW_HEIGHT).max(1)).max(1) as usize
    }

    pub fn selection(&self) -> Option<usize> {
        usize::try_from(unsafe { SendMessageW(self.list, LB_GETCURSEL, None, None) }.0).ok()
    }

    pub fn select(&self, index: usize) {
        list_index(self.list, LB_SETCURSEL, index);
        self.update_selection();
        let top = self.top();
        let page = self.page_size();
        if index < top || index >= top + page {
            let next = if index < top { index } else { index + 1 - page };
            list_index(self.list, LB_SETTOPINDEX, next);
        }
        self.refresh_scroll_ui();
    }
}

impl Drop for View {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

fn list_index(list: HWND, message: u32, value: usize) {
    unsafe { SendMessageW(list, message, Some(WPARAM(value)), None) };
}

fn list_value(list: HWND, message: u32) -> usize {
    unsafe { SendMessageW(list, message, None, None) }.0.max(0) as usize
}

fn set_list(list: HWND, strings: Vec<Vec<u16>>, selected: Option<usize>, top: usize) {
    unsafe {
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(0)), None);
        SendMessageW(list, LB_RESETCONTENT, None, None);
        for item in strings {
            SendMessageW(
                list,
                LB_ADDSTRING,
                None,
                Some(LPARAM(item.as_ptr() as isize)),
            );
        }
        if let Some(selected) = selected {
            list_index(list, LB_SETCURSEL, selected);
            list_index(list, LB_SETTOPINDEX, top);
        }
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(1)), None);
    }
    redraw(list);
}

fn set_font(item: HWND, font: HFONT) {
    unsafe {
        SendMessageW(
            item,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        )
    };
}

fn delete_fonts(fonts: [HFONT; 4]) {
    for font in fonts.into_iter().filter(|font| !font.is_invalid()) {
        let _ = unsafe { DeleteObject(font.into()) };
    }
}

fn draw_bitmap(dc: HDC, bitmap: &Bitmap, rect: RECT, max_width: i32) -> i32 {
    let height = (rect.bottom - rect.top).max(1).min(bitmap.height);
    let width = max_width.min((height * bitmap.width / bitmap.height).max(1));
    let shown_height = ((width * bitmap.height / bitmap.width).max(1)).min(height);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bitmap.width,
            biHeight: -bitmap.height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        StretchDIBits(
            dc,
            rect.left,
            rect.top,
            width,
            shown_height,
            0,
            0,
            bitmap.width,
            bitmap.height,
            Some(bitmap.pixels.as_ptr().cast()),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
    width
}

fn relative_time(created_at: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let minutes = now.saturating_sub(created_at).max(0) / 60_000;
    match minutes {
        0 => "刚刚".into(),
        1..=59 => format!("{minutes} 分钟前"),
        60..=1439 => format!("{} 小时前", minutes / 60),
        _ => format!("{} 天前", minutes / 1440),
    }
}

pub(super) fn register() -> windows::core::Result<HINSTANCE> {
    let controls = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_STANDARD_CLASSES,
    };
    let _ = unsafe { InitCommonControlsEx(&controls) };
    let instance = HINSTANCE(unsafe { GetModuleHandleW(PCWSTR::null())? }.0);
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hIcon: super::brand::app_icon(32)?,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        lpszClassName: CLASS,
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(instance)
}

pub(super) fn make_control(
    parent: HWND,
    instance: HINSTANCE,
    class: PCWSTR,
    label: PCWSTR,
    style: WINDOW_STYLE,
    id: i32,
) -> windows::core::Result<HWND> {
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            label,
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(id as usize as *mut _)),
            Some(instance),
            None,
        )
    }
}

pub(super) fn cue(edit: HWND, label: PCWSTR) {
    // Both callers supply static wide literals that outlive the edit control.
    unsafe {
        if !SetWindowSubclass(edit, Some(paint_cue), 1, label.0 as usize).as_bool() {
            SendMessageW(
                edit,
                0x1501,
                Some(WPARAM(1)),
                Some(LPARAM(label.0 as isize)),
            );
        }
    }
}

unsafe extern "system" fn quick_list_click(
    list: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass: usize,
    owner: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(list, Some(quick_list_click), subclass);
    } else {
        let parent = HWND(owner as *mut _);
        let frame = (GetWindowLongPtrW(parent, GWLP_USERDATA) as *const Frame).as_ref();
        if let Some(frame) = frame {
            let row_at_pointer = || {
                let hit = SendMessageW(list, LB_ITEMFROMPOINT, None, Some(lparam)).0 as u32;
                if hit >> 16 != 0 {
                    return None;
                }
                let index = (hit & 0xffff) as usize;
                let mut rect = RECT::default();
                let result = SendMessageW(
                    list,
                    LB_GETITEMRECT,
                    Some(WPARAM(index)),
                    Some(LPARAM(&mut rect as *mut RECT as isize)),
                );
                let x = lparam.0 as i16 as i32;
                let y = (lparam.0 >> 16) as i16 as i32;
                if result.0 < 0
                    || !(rect.left..rect.right).contains(&x)
                    || !(rect.top..rect.bottom).contains(&y)
                {
                    return None;
                }
                frame.rows.borrow().get(index).map(|row| row.id)
            };
            match message {
                WM_LBUTTONDOWN => frame.pressed_row.set(row_at_pointer()),
                WM_LBUTTONUP => {
                    if let Some(id) = frame
                        .pressed_row
                        .take()
                        .filter(|id| Some(*id) == row_at_pointer())
                    {
                        frame.clicked_row.set(Some(id));
                        let _ = PostMessageW(Some(parent), QUICK_CLICK, WPARAM(0), LPARAM(0));
                    }
                }
                WM_LBUTTONDBLCLK | WM_CAPTURECHANGED | WM_CANCELMODE => frame.pressed_row.set(None),
                _ => {}
            }
        }
    }
    DefSubclassProc(list, message, wparam, lparam)
}

unsafe extern "system" fn paint_cue(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    label: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(hwnd, Some(paint_cue), id);
    }
    let result = DefSubclassProc(hwnd, message, wparam, lparam);
    if matches!(message, WM_PAINT | WM_PRINTCLIENT) && GetWindowTextLengthW(hwnd) == 0 {
        let dc = if message == WM_PRINTCLIENT {
            HDC(wparam.0 as *mut _)
        } else {
            GetDC(Some(hwnd))
        };
        if !dc.is_invalid() {
            let font = HFONT(SendMessageW(hwnd, WM_GETFONT, None, None).0 as *mut _);
            let mut bounds = RECT::default();
            let _ = GetClientRect(hwnd, &mut bounds);
            let placeholder = PCWSTR(label as *const u16).to_string().unwrap_or_default();
            theme::text(
                dc,
                &placeholder,
                bounds,
                font,
                Theme::system().muted,
                DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );
            if message == WM_PAINT {
                let _ = ReleaseDC(Some(hwnd), dc);
            }
        }
    }
    result
}

fn place_control(hwnd: HWND, rect: layout::Rect, dpi: u32) {
    let [x, y, width, height] = layout::coordinates(rect, dpi);
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            width.max(0),
            height.max(0),
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    };
}

fn pixels(rect: layout::Rect, dpi: u32) -> RECT {
    let [x, y, width, height] = layout::coordinates(rect, dpi);
    RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    }
}

pub(super) fn full_size(hwnd: HWND, width: i32, height: i32, dpi: u32) -> (i32, i32) {
    let style = WINDOW_STYLE(unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32);
    let extended = WINDOW_EX_STYLE(unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32);
    let mut bounds = pixels(
        [0, 0, width, height],
        layout::content_dpi(dpi, theme::ui_scale()),
    );
    let _ = unsafe { AdjustWindowRectExForDpi(&mut bounds, style, false, extended, dpi) };
    (bounds.right - bounds.left, bounds.bottom - bounds.top)
}

pub(super) fn window_dpi(hwnd: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        96
    } else {
        dpi
    }
}

pub(super) fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut bounds = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut bounds) };
    let dpi = content_dpi(hwnd) as i32;
    (
        (bounds.right * 96 + dpi / 2) / dpi,
        (bounds.bottom * 96 + dpi / 2) / dpi,
    )
}

fn monitor_dpi(monitor: HMONITOR, fallback: HWND) -> u32 {
    let (mut x, mut y) = (0, 0);
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) }.is_ok() && x > 0 {
        x
    } else {
        window_dpi(fallback)
    }
}

pub(super) fn scale(hwnd: HWND, pixels: i32) -> i32 {
    layout::scale(pixels, content_dpi(hwnd))
}

fn content_dpi(hwnd: HWND) -> u32 {
    layout::content_dpi(window_dpi(hwnd), theme::ui_scale())
}

pub(super) fn redraw(hwnd: HWND) {
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
}

pub(super) fn invalidate_family(hwnd: HWND) {
    let _ = unsafe {
        RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
        )
    };
}

pub(super) fn layout_batch(parent: HWND, positions: &[(HWND, layout::Rect)]) {
    let dpi = content_dpi(parent);
    let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOREDRAW;
    let mut batch = unsafe { BeginDeferWindowPos(positions.len() as i32) }.ok();
    for (child, rect) in positions {
        if let Some(handle) = batch {
            let [x, y, width, height] = layout::coordinates(*rect, dpi);
            batch = unsafe {
                DeferWindowPos(
                    handle,
                    *child,
                    None,
                    x,
                    y,
                    width.max(0),
                    height.max(0),
                    flags,
                )
            }
            .ok();
        }
    }
    if !batch.is_some_and(|handle| unsafe { EndDeferWindowPos(handle) }.is_ok()) {
        for (child, rect) in positions {
            place_control(*child, *rect, dpi);
        }
    }
    invalidate_family(parent);
}

pub(super) fn contains(parent: HWND, hwnd: HWND) -> bool {
    parent == hwnd || unsafe { IsChild(parent, hwnd) }.as_bool()
}

pub(super) fn select_all_edit(hwnd: HWND) -> bool {
    let mut name = [0u16; 16];
    let len = unsafe { GetClassNameW(hwnd, &mut name) }.max(0) as usize;
    if String::from_utf16_lossy(&name[..len]) != "Edit" {
        return false;
    }
    unsafe { SendMessageW(hwnd, 0x00b1, Some(WPARAM(0)), Some(LPARAM(-1))) };
    true
}

pub(super) fn set_scrollbar(hwnd: HWND, total: i32, page: i32, offset: i32) {
    let info = SCROLLINFO {
        cbSize: size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
        nMin: 0,
        nMax: (total - 1).max(0),
        nPage: page.max(1) as u32,
        nPos: offset,
        ..Default::default()
    };
    unsafe { SetScrollInfo(hwnd, SB_VERT, &info, true) };
}

pub(super) fn scrollbar_target(hwnd: HWND, command: usize, current: i32, page: i32) -> i32 {
    match SCROLLBAR_COMMAND((command & 0xffff) as i32) {
        SB_LINEUP => current - 28,
        SB_LINEDOWN => current + 28,
        SB_PAGEUP => current - page,
        SB_PAGEDOWN => current + page,
        SB_TOP => 0,
        SB_BOTTOM => i32::MAX,
        SB_THUMBTRACK | SB_THUMBPOSITION => {
            let mut info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_TRACKPOS,
                ..Default::default()
            };
            let _ = unsafe { GetScrollInfo(hwnd, SB_VERT, &mut info) };
            info.nTrackPos
        }
        _ => current,
    }
}

pub(super) fn show_foreground(hwnd: HWND, focus: HWND) {
    unsafe {
        let _ = ShowWindow(
            hwnd,
            if IsIconic(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );
        let _ = SetForegroundWindow(hwnd);
        if GetForegroundWindow() == hwnd {
            let _ = SetFocus(Some(focus));
        }
    }
}

pub(super) fn wheel(list: HWND, message: &MSG) {
    unsafe {
        SendMessageW(
            list,
            WM_MOUSEWHEEL,
            Some(message.wParam),
            Some(message.lParam),
        )
    };
}

pub(super) fn text(hwnd: HWND) -> String {
    let capacity = unsafe { GetWindowTextLengthW(hwnd) }.clamp(0, 4096) as usize + 1;
    let mut units = vec![0u16; capacity];
    let length = unsafe { GetWindowTextW(hwnd, &mut units) }.max(0) as usize;
    String::from_utf16_lossy(&units[..length])
}

pub(super) fn set_text(hwnd: HWND, label: &str) {
    let label = wide(label);
    let _ = unsafe { SetWindowTextW(hwnd, PCWSTR(label.as_ptr())) };
}

pub(super) fn root(hwnd: HWND) -> HWND {
    unsafe { GetAncestor(hwnd, GA_ROOT) }
}

pub(super) fn last_error(message: &str) -> io::Error {
    io::Error::other(format!(
        "{message}: {}",
        windows::core::Error::from_thread()
    ))
}

pub(super) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16()
        .map(|unit| if unit == 0 { 0xfffd } else { unit })
        .chain(std::iter::once(0))
        .collect()
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let frame = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Frame).as_ref();
    match msg {
        WM_COMMAND => {
            let _ = PostMessageW(Some(hwnd), COMMAND, wparam, lparam);
        }
        WM_CLOSE => {
            let _ = PostMessageW(Some(hwnd), CLOSE, WPARAM(0), LPARAM(0));
        }
        WM_SIZE if frame.is_some() => {
            if wparam.0 != SIZE_MINIMIZED as usize {
                frame.unwrap().layout();
            }
        }
        WM_SIZING if frame.is_some_and(Frame::is_quick) => {
            frame.unwrap().sizing.set(true);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        WM_EXITSIZEMOVE if frame.is_some_and(Frame::is_quick) => {
            let frame = frame.unwrap();
            if frame.sizing.replace(false) {
                let size = client_size(hwnd);
                if size != frame.quick_size.get() {
                    frame.quick_size.set(size);
                    let _ = PostMessageW(Some(hwnd), QUICK_RESIZED, WPARAM(0), LPARAM(0));
                }
            }
        }
        WM_DPICHANGED if frame.is_some() && lparam.0 != 0 => {
            let frame = frame.unwrap();
            frame.update_fonts();
            if !frame.positioning.get() {
                let bounds = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    bounds.left,
                    bounds.top,
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            frame.layout();
        }
        WM_DPICHANGED_AFTERPARENT if frame.is_some() => {
            let frame = frame.unwrap();
            frame.update_fonts();
            frame.layout();
        }
        WM_GETMINMAXINFO if frame.is_some() && lparam.0 != 0 => {
            let _ = DefWindowProcW(hwnd, msg, wparam, lparam);
            let (w, h) = frame.unwrap().min_size();
            let (w, h) = full_size(hwnd, w, h, window_dpi(hwnd));
            let limits = &mut *(lparam.0 as *mut MINMAXINFO);
            limits.ptMinTrackSize = POINT { x: w, y: h };
        }
        WM_VSCROLL | WM_MOUSEWHEEL
            if frame.is_some_and(|f| matches!(f.controls, Controls::Settings(_))) =>
        {
            let frame = frame.unwrap();
            let old = frame.scroll.get();
            let height = frame.cards.get().1;
            let next = if msg == WM_MOUSEWHEEL {
                old - ((wparam.0 >> 16) as i16 as i32) / 3
            } else {
                scrollbar_target(hwnd, wparam.0, old, height)
            };
            let next = next.clamp(0, (455 - height).max(0));
            if next != old {
                frame.scroll.set(next);
                frame.layout();
            }
        }
        WM_ERASEBKGND if frame.is_some() => return LRESULT(1),
        WM_PAINT if frame.is_some() => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if !dc.is_invalid() {
                frame.unwrap().paint(dc, ps.rcPaint);
            }
            let _ = EndPaint(hwnd, &ps);
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE if frame.is_some() => {
            let frame = frame.unwrap();
            frame.palette.set(Theme::system());
            redraw(hwnd);
            redraw(frame.list());
        }
        WM_DRAWITEM if frame.is_some() && lparam.0 != 0 => {
            frame.unwrap().draw(&*(lparam.0 as *const DRAWITEMSTRUCT));
            return LRESULT(1);
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX if frame.is_some() => {
            let frame = frame.unwrap();
            let palette = frame.palette.get();
            let dc = HDC(wparam.0 as *mut _);
            let control = HWND(lparam.0 as *mut _);
            let id = GetDlgCtrlID(control);
            let (background, muted) = if msg != WM_CTLCOLORSTATIC {
                (palette.paper, false)
            } else {
                match frame.controls {
                    Controls::History { .. } => (
                        if id == EMPTY {
                            palette.paper
                        } else {
                            palette.base
                        },
                        id == STATUS || id == EMPTY,
                    ),
                    Controls::Settings(items) => {
                        let card = [
                            items.sync_label,
                            items.pair_label,
                            items.status,
                            items.activity,
                            items.devices_empty,
                        ]
                        .contains(&control)
                            || (control == items.notice && {
                                let (width, height) = frame.cards.get();
                                layout::settings(width, height).pair_card[2] > 0
                            });
                        (
                            if card { palette.paper } else { palette.base },
                            [
                                items.tailnet,
                                items.activity,
                                items.notice,
                                items.devices_empty,
                            ]
                            .contains(&control),
                        )
                    }
                }
            };
            SetTextColor(dc, if muted { palette.muted } else { palette.text });
            SetBkColor(dc, background);
            SetBkMode(dc, OPAQUE);
            SetDCBrushColor(dc, background);
            return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
        }
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resizing_a_history_window_moves_its_list_without_pumping_posted_messages(
    ) -> windows::core::Result<()> {
        let instance = register()?;
        let window = View::new(instance, false, Rc::new(RefCell::new(Cache::new())), None)?;
        let before = client_size(window.list);
        let (w, h) = full_size(window.hwnd, 850, 735, window_dpi(window.hwnd));
        unsafe {
            SetWindowPos(
                window.hwnd,
                None,
                0,
                0,
                w,
                h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
        }
        let after = client_size(window.list);
        assert!(after.0 > before.0 && after.1 > before.1);
        let parent = client_size(window.hwnd);
        assert!(after.0 >= parent.0 - 48);
        for (width, height) in [
            (560, 510),
            (1150, 770),
            (350, 360),
            (920, 600),
            (1200, 800),
            (390, 340),
        ] {
            let dpi = window_dpi(window.hwnd);
            let (w, h) = full_size(window.hwnd, width, height, dpi);
            unsafe {
                SetWindowPos(
                    window.hwnd,
                    None,
                    0,
                    0,
                    w,
                    h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                )?;
            }
            let (width, height) = client_size(window.hwnd);
            let expected = layout::history(width, height, false).list;
            let (actual_width, actual_height) = client_size(window.list);
            assert!((actual_width - expected[2]).abs() <= 2);
            assert!((actual_height - expected[3]).abs() <= 2);
        }
        Ok(())
    }
}
