//! Window geometry in device-independent pixels. Windows supplies the actual
//! client size and DPI at the moment layout is applied.

pub(super) type Rect = [i32; 4];

pub(super) const HISTORY_MIN: (i32, i32) = (340, 305);
pub(super) const SETTINGS_MIN: (i32, i32) = (410, 415);
pub(super) const ROW_HEIGHT: i32 = 84;
pub(super) const DEVICE_HEIGHT: i32 = 50;
pub(super) const FILTERS: usize = 6;

pub(super) struct History {
    pub brand: Rect,
    pub title: Rect,
    pub pin: Rect,
    pub dismiss: Rect,
    pub search_card: Rect,
    pub search: Rect,
    pub tabs: [Rect; FILTERS],
    pub latest: Rect,
    pub list_card: Rect,
    pub list: Rect,
    pub detail: Option<Rect>,
    pub empty: Rect,
    pub status: Rect,
    pub action: Rect,
    pub settings: Rect,
}

pub(super) fn history(width: i32, height: i32, quick: bool) -> History {
    let p = if quick || width < 460 { 14 } else { 22 };
    let right = width - p;
    let body = (width - 2 * p).max(1);
    let split = !quick && body >= 865;
    let list_width = if split { body * 55 / 100 } else { body };
    let footer = (height - 55).max(182);
    let search_top = 62;
    let tabs_top = search_top + 53;
    let list_top = tabs_top + 39;
    let list_height = (footer - list_top - 4).max(1);
    let action = if quick { 92 } else { 100 };
    let button = if quick { 0 } else { 57 };
    let latest_width = if list_width >= 425 { 74 } else { 48 };
    let tab_width =
        ((list_width - latest_width - FILTERS as i32 * 4) / FILTERS as i32).clamp(30, 56);
    let dismiss_width = if quick { 30 } else { 0 };

    History {
        brand: [p, 16, 34, 34],
        title: [p + 45, 16, (body - 45 - 104 - dismiss_width).max(1), 34],
        pin: [right - 82 - dismiss_width, 18, 76, 30],
        dismiss: [right - 29, 18, 29, 30],
        search_card: [p, search_top, body, 43],
        search: [p + 38, search_top + 10, (body - 52).max(1), 24],
        tabs: std::array::from_fn(|index| {
            [p + (tab_width + 4) * index as i32, tabs_top, tab_width, 30]
        }),
        latest: [p + list_width - latest_width, tabs_top, latest_width, 30],
        list_card: [p, list_top, list_width, list_height],
        list: [
            p + 1,
            list_top + 1,
            (list_width - 2).max(1),
            (list_height - 2).max(1),
        ],
        empty: [
            p + 12,
            list_top + (list_height / 2 - 12).max(2),
            (list_width - 24).max(1),
            23,
        ],
        status: [p, footer + 14, (body - action - button - 20).max(1), 24],
        action: [right - action - button - 8, footer + 9, action, 34],
        settings: if quick {
            [right - 68, 18, 33, 30]
        } else {
            [right - button, footer + 9, button, 34]
        },
        detail: split.then_some([
            p + list_width + 13,
            list_top,
            body - list_width - 13,
            list_height,
        ]),
    }
}

pub(super) struct Settings {
    pub brand: Rect,
    pub title: Rect,
    pub refresh: Rect,
    pub devices_label: Rect,
    pub tailnet: Rect,
    pub device_card: Rect,
    pub devices: Rect,
    pub devices_empty: Rect,
    pub discover: Rect,
    pub alias: Rect,
    pub rename: Rect,
    pub unpair: Rect,
    pub host: Rect,
    pub code_card: Rect,
    pub code: Rect,
    pub pair_card: Rect,
    pub pair_label: Rect,
    pub join: Rect,
    pub confirm: Rect,
    pub cancel: Rect,
    pub notice: Rect,
    pub sync_card: Rect,
    pub sync_label: Rect,
    pub status: Rect,
    pub toggle: Rect,
    pub activity: Rect,
}

pub(super) fn settings(width: i32, height: i32) -> Settings {
    let p = if width < 470 { 16 } else { 22 };
    let right = width - p;
    let body = width - p * 2;
    let wide = width >= 755 && height >= 430;
    let sync_width = if wide {
        (body / 3).clamp(244, 310)
    } else {
        body
    };
    let left_width = if wide { body - sync_width - 16 } else { body };
    let sync_x = right - sync_width;
    let sync_y = if wide { 66 } else { height - 112 };
    let sync_height = if wide { 136 } else { 96 };
    let device_top = 122;
    let list_end = if wide { height - 56 } else { sync_y - 148 };
    let list_height = (list_end - device_top).max(42);
    let alias_y = device_top + list_height + 7;
    let pair_y = alias_y + 36;
    let action_w = ((left_width - 80) / 2).min(138);
    let small = (left_width - 240).clamp(67, 88);
    let alternate_y = pair_y + 36;
    let notice_start = p + small * 2 + 16;
    let pair_x = sync_x + 12;
    let pair_card_top = sync_y + sync_height + 12;
    let pair_col = sync_width - 24;
    let (host, code_card, code, join, confirm, cancel, notice) = if wide {
        (
            [pair_x, pair_card_top + 37, pair_col, 32],
            [pair_x, pair_card_top + 75, 75, 32],
            [pair_x + 7, pair_card_top + 81, 62, 21],
            [pair_x + 82, pair_card_top + 75, pair_col - 82, 32],
            [pair_x, pair_card_top + 113, 91, 32],
            [pair_x + 98, pair_card_top + 113, 69, 32],
            [pair_x, pair_card_top + 151, pair_col, 44],
        )
    } else {
        (
            [p, pair_y, action_w, 32],
            [p + action_w + 6, pair_y, 72, 32],
            [p + action_w + 13, pair_y + 6, 58, 21],
            [
                p + action_w + 84,
                pair_y,
                (left_width - action_w - 84).min(132),
                32,
            ],
            [p, alternate_y, small, 32],
            [p + small + 6, alternate_y, small, 32],
            [
                notice_start,
                alternate_y + 2,
                p + left_width - notice_start,
                44,
            ],
        )
    };

    Settings {
        brand: [p, 16, 34, 34],
        title: [p + 45, 16, body - 147, 34],
        refresh: [right - 94, 18, 94, 33],
        devices_label: [p, 65, left_width, 22],
        tailnet: [p, 85, left_width, 35],
        device_card: [p, device_top, left_width, list_height],
        devices: [p + 1, device_top + 1, left_width - 2, list_height - 2],
        devices_empty: [
            p + 10,
            device_top + (list_height / 2 - 12).max(2),
            left_width - 20,
            23,
        ],
        discover: [p + left_width - 125, 87, 125, 31],
        alias: [p + 5, alias_y + 6, (left_width - 174).max(60), 21],
        rename: [p + left_width - 160, alias_y, 83, 31],
        unpair: [p + left_width - 70, alias_y, 70, 31],
        host,
        code_card,
        code,
        join,
        confirm,
        cancel,
        notice,
        pair_card: if wide {
            [sync_x, pair_card_top, sync_width, 203]
        } else {
            [0, 0, 0, 0]
        },
        pair_label: if wide {
            [pair_x, pair_card_top + 9, pair_col, 24]
        } else {
            [0, 0, 0, 0]
        },
        sync_card: [sync_x, sync_y, sync_width, sync_height],
        sync_label: [sync_x + 13, sync_y + 10, sync_width - 106, 25],
        status: [sync_x + 13, sync_y + 35, sync_width - 26, 24],
        toggle: [sync_x + sync_width - 95, sync_y + 8, 84, 31],
        activity: [
            sync_x + 13,
            sync_y + 56,
            sync_width - 26,
            (sync_height - 58).max(30),
        ],
    }
}

pub(super) fn scale(value: i32, dpi: u32) -> i32 {
    (value * dpi as i32 + 48) / 96
}

pub(super) fn content_dpi(monitor_dpi: u32, percent: u32) -> u32 {
    (monitor_dpi * percent + 50) / 100
}

pub(super) fn coordinates([x, y, w, h]: Rect, dpi: u32) -> Rect {
    let s = |value| scale(value, dpi);
    [s(x), s(y), s(x + w) - s(x), s(y + h) - s(y)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panels_fill_available_width_and_keep_controls_inside_at_common_dpis() {
        fn within(rect: Rect, width: i32, height: i32, dpi: u32) {
            let [x, y, w, h] = coordinates(rect, dpi);
            assert!(x >= 0 && y >= 0 && w >= 0 && h >= 0);
            assert!(
                x + w <= scale(width, dpi) && y + h <= scale(height, dpi),
                "{rect:?} in {width}x{height}"
            );
        }
        use rookieclip_core::config::UI_SCALE_OPTIONS;
        let densities = [96, 120, 144, 192]
            .into_iter()
            .flat_map(|monitor| UI_SCALE_OPTIONS.map(|percent| content_dpi(monitor, percent)));
        for dpi in densities {
            for (w, h) in [(340, 305), (456, 550), (960, 605), (1350, 720)] {
                let layout = history(w, h, false);
                for rect in [
                    layout.title,
                    layout.pin,
                    layout.search,
                    layout.list,
                    layout.action,
                    layout.settings,
                ] {
                    within(rect, w, h, dpi);
                }
                let detail_width = layout.detail.map_or(0, |rect| rect[2] + 13);
                assert!(layout.list[2] + detail_width >= w - 46);
                assert!(
                    layout.tabs[FILTERS - 1][0] + layout.tabs[FILTERS - 1][2] <= layout.latest[0]
                );
            }
            for (w, h) in [(410, 415), (660, 558), (790, 445), (1150, 770)] {
                let layout = settings(w, h);
                for rect in [
                    layout.refresh,
                    layout.devices,
                    layout.join,
                    layout.notice,
                    layout.activity,
                ] {
                    within(rect, w, h, dpi);
                }
                assert!(layout.devices[3] >= 40);
                if w < 755 {
                    assert!(layout.notice[1] + layout.notice[3] <= layout.sync_card[1] + 16);
                }
            }
        }
    }
}
