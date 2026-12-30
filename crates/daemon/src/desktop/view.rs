//! History model shared by the management window and the quick panel.

#[cfg(target_os = "macos")]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use rookieclip_core::config::Preferences;
use rookieclip_core::storage::{ClipOrigin, HistoryEntry};
use slint::{Color, ComponentHandle, Model, ModelNotify, ModelTracker};

use super::assets::{Cache, Cached, Key};
use super::{platform, ClipRow, HistoryUi, ManagerWindow, QuickWindow, Theme};

enum Surface {
    Manager(ManagerWindow),
    Quick(QuickWindow),
}

struct Row {
    data: ClipRow,
    app: Option<Key>,
    image: Option<Key>,
    created_at: i64,
}

struct Rows {
    items: RefCell<Vec<Row>>,
    notify: ModelNotify,
    cache: Rc<RefCell<Cache>>,
}

impl Model for Rows {
    type Data = ClipRow;

    fn row_count(&self) -> usize {
        self.items.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<ClipRow> {
        let items = self.items.borrow();
        let item = items.get(row)?;
        let mut data = item.data.clone();
        let cache = self.cache.borrow();
        if let Some(Cached::App { name, icon }) = item.app.as_ref().and_then(|key| cache.get(key)) {
            data.origin = name.as_str().into();
            data.origin_icon = icon.clone();
        }
        match item.image.as_ref().and_then(|key| cache.get(key)) {
            Some(Cached::Image(image)) => data.thumbnail = image.clone(),
            #[cfg(windows)]
            Some(Cached::File(file)) => {
                data.thumbnail = file.image.clone().unwrap_or_default();
                data.summary = file.summary.as_str().into();
                data.unavailable = file.unavailable;
                data.detail = format!("{}\n\n{}", data.title, file.summary).into();
            }
            _ => {}
        }
        data.time = relative_time(item.created_at).into();
        Some(data)
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

pub struct View {
    surface: Surface,
    rows: Rc<Rows>,
    #[cfg(target_os = "macos")]
    pending_show: Cell<Option<bool>>,
}

impl View {
    pub fn manager(window: ManagerWindow, cache: Rc<RefCell<Cache>>) -> Self {
        Self::new(Surface::Manager(window), cache)
    }

    pub fn quick(window: QuickWindow, cache: Rc<RefCell<Cache>>) -> Self {
        Self::new(Surface::Quick(window), cache)
    }

    fn new(surface: Surface, cache: Rc<RefCell<Cache>>) -> Self {
        let rows = Rc::new(Rows {
            items: RefCell::new(Vec::new()),
            notify: ModelNotify::default(),
            cache,
        });
        let view = Self {
            surface,
            rows,
            #[cfg(target_os = "macos")]
            pending_show: Cell::new(None),
        };
        view.ui().set_rows(view.rows.clone().into());
        view
    }

    pub fn ui(&self) -> HistoryUi<'_> {
        match &self.surface {
            Surface::Manager(window) => window.global(),
            Surface::Quick(window) => window.global(),
        }
    }

    pub fn window(&self) -> &slint::Window {
        match &self.surface {
            Surface::Manager(window) => window.window(),
            Surface::Quick(window) => window.window(),
        }
    }

    pub fn handle(&self) -> platform::WindowHandle {
        platform::handle(self.window()).unwrap_or_default()
    }

    pub fn show(&self, active: bool) {
        match &self.surface {
            Surface::Quick(window) if !self.visible() => window.invoke_play_entrance(),
            _ => (),
        }
        if let Err(error) = self.window().show() {
            tracing::warn!(%error, "could not show RookieClip window");
            return;
        }
        #[cfg(windows)]
        self.apply_show(self.handle(), active);
        #[cfg(target_os = "macos")]
        {
            // The Mac tick configures the native quick toolbar and window
            // style before finish_show requests keyboard focus.
            self.pending_show.set(Some(active));
        }
    }

    fn apply_show(&self, handle: platform::WindowHandle, active: bool) {
        if active {
            platform::activate(handle);
            match &self.surface {
                Surface::Manager(window) => window.invoke_focus_search(),
                Surface::Quick(window) => window.invoke_focus_search(),
            };
        } else {
            platform::show_inactive(handle);
        }
    }

    #[cfg(target_os = "macos")]
    pub fn finish_show(&self) {
        if let (Some(active), Ok(handle)) =
            (self.pending_show.get(), platform::handle(self.window()))
        {
            self.pending_show.set(None);
            if matches!(&self.surface, Surface::Manager(_)) {
                platform::configure_titlebar(handle);
            }
            self.apply_show(handle, active);
        }
    }

    pub fn hide(&self) {
        #[cfg(target_os = "macos")]
        self.pending_show.set(None);
        if let Err(error) = self.window().hide() {
            tracing::warn!(%error, "could not hide RookieClip window");
            #[cfg(target_os = "macos")]
            return;
        }
        #[cfg(target_os = "macos")]
        if matches!(&self.surface, Surface::Manager(_)) {
            platform::prepare();
        }
    }

    pub fn visible(&self) -> bool {
        #[cfg(windows)]
        {
            platform::visible(self.handle())
        }
        #[cfg(target_os = "macos")]
        {
            self.window().is_visible()
        }
    }

    pub fn blocks_update(&self) -> bool {
        #[cfg(windows)]
        {
            self.visible()
        }
        #[cfg(target_os = "macos")]
        {
            self.pending_show.get().is_some()
                || (self.visible() && platform::blocks_update(self.handle()))
        }
    }

    pub fn visible_history(&self) -> bool {
        self.visible()
            && match &self.surface {
                Surface::Manager(window) => window.get_section() == 0,
                Surface::Quick(_) => true,
            }
    }

    fn theme(&self) -> Theme<'_> {
        match &self.surface {
            Surface::Manager(window) => window.global(),
            Surface::Quick(window) => window.global(),
        }
    }

    pub fn appearance(&self, pref: &Preferences, dark: bool) {
        let theme = self.theme();
        theme.set_macos(cfg!(target_os = "macos"));
        theme.set_dark(dark);
        theme.set_scale(pref.ui_scale_percent as f32 / 100.0);
        theme.set_accent(Color::from_rgb_u8(
            (pref.accent_rgb >> 16) as u8,
            (pref.accent_rgb >> 8) as u8,
            pref.accent_rgb as u8,
        ));
    }

    pub fn set_dark(&self, dark: bool) {
        self.theme().set_dark(dark);
    }

    pub fn set_reduce_motion(&self, reduce_motion: bool) {
        self.theme().set_reduce_motion(reduce_motion);
    }

    #[cfg(target_os = "macos")]
    pub fn set_native_quick_toolbar(&self, enabled: bool) {
        self.theme().set_native_quick_toolbar(enabled);
    }

    pub fn status(&self, message: &str) {
        self.ui().set_status(message.into());
    }
    pub fn empty(&self, message: &str) {
        self.ui().set_empty(message.into());
    }
    pub fn filter(&self, index: usize) {
        self.ui().set_filter(index as i32);
    }

    pub fn set_rows(&self, entries: &[HistoryEntry], selected: usize, top: usize) {
        let within_row = if self.at_top() {
            0.0
        } else {
            self.ui().get_offset().abs() - self.top() as f32 * self.row_height()
        };
        let rows = entries.iter().map(make_row).collect();
        *self.rows.items.borrow_mut() = rows;
        self.rows.notify.reset();
        self.ui().set_selection(if entries.is_empty() {
            -1
        } else {
            selected as i32
        });
        self.set_scroll_offset(top as f32 * self.row_height() + within_row);
    }

    pub fn redraw_rows(&self, changed_visuals: Option<&HashSet<Key>>) {
        for row in self.visible_rows(self.rows.row_count()) {
            if changed_visuals.is_none_or(|changed| {
                let rows = self.rows.items.borrow();
                let item = &rows[row];
                item.app
                    .iter()
                    .chain(&item.image)
                    .any(|key| changed.contains(key))
            }) {
                self.rows.notify.row_changed(row);
            }
        }
    }

    pub fn has_detail(&self) -> bool {
        self.visible_history()
            && match &self.surface {
                Surface::Manager(window) => window.get_history_has_detail(),
                Surface::Quick(_) => false,
            }
    }

    pub fn detail(&self, key: Option<&Key>) {
        let cache = self.rows.cache.borrow();
        let image = match key.and_then(|key| cache.get(key)) {
            Some(Cached::Image(image)) => image.clone(),
            #[cfg(windows)]
            Some(Cached::File(file)) => file.image.clone().unwrap_or_default(),
            _ => slint::Image::default(),
        };
        if self.ui().get_detail_image() != image {
            self.ui().set_detail_image(image);
        }
    }

    fn row_height(&self) -> f32 {
        let (base, theme): (f32, Theme<'_>) = match &self.surface {
            Surface::Manager(window) => (74.0, window.global()),
            Surface::Quick(window) => (68.0, window.global()),
        };
        base * theme.get_scale()
    }

    fn list_height(&self) -> f32 {
        match &self.surface {
            Surface::Manager(window) => window.get_history_list_height(),
            Surface::Quick(window) => window.get_history_list_height(),
        }
    }

    pub fn page_size(&self) -> usize {
        ((self.list_height() / self.row_height()).floor() as usize).max(1)
    }

    pub fn visible_rows(&self, count: usize) -> Range<usize> {
        if !self.visible_history() {
            return 0..0;
        }
        let start = self.top().min(count);
        start..(start + self.page_size() + 2).min(count)
    }

    pub fn top(&self) -> usize {
        ((-self.ui().get_offset()).max(0.0) / self.row_height()).floor() as usize
    }

    pub fn at_top(&self) -> bool {
        self.ui().get_offset() >= -0.5
    }

    fn set_offset(&self, row: usize) {
        self.set_scroll_offset(row as f32 * self.row_height());
    }

    fn set_scroll_offset(&self, offset: f32) {
        let maximum =
            (self.rows.row_count() as f32 * self.row_height() - self.list_height()).max(0.0);
        self.ui().set_offset(-offset.clamp(0.0, maximum));
    }

    pub fn latest(&self) {
        self.set_offset(0);
        self.ui()
            .set_selection(if self.rows.row_count() == 0 { -1 } else { 0 });
    }

    pub fn selection(&self) -> Option<usize> {
        usize::try_from(self.ui().get_selection()).ok()
    }

    pub fn select(&self, index: usize) {
        if index < self.rows.row_count() {
            self.ui().set_selection(index as i32);
            let top = self.top();
            let size = self.page_size();
            if index < top {
                self.set_offset(index);
            } else if index >= top + size {
                self.set_offset(index + 1 - size);
            }
        }
    }
}

pub(super) fn is_link(entry: &HistoryEntry) -> bool {
    entry
        .content
        .text
        .split_whitespace()
        .any(|word| word.starts_with("https://") || word.starts_with("http://"))
}

fn make_row(entry: &HistoryEntry) -> Row {
    let (kind, title, summary) = if let Some(size) = entry.image {
        (
            "图片",
            "剪贴板图片".into(),
            format!("{} × {}", size.width, size.height),
        )
    } else if let Some(count) = entry.file_count {
        let title = entry
            .content
            .text
            .lines()
            .next()
            .unwrap_or("文件")
            .to_owned();
        ("文件", title, format!("{count} 项"))
    } else {
        let kind = if entry.content.html.is_some() {
            "HTML"
        } else if is_link(entry) {
            "链接"
        } else {
            "文本"
        };
        let mut lines = entry
            .content
            .text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty());
        let title = lines.next().unwrap_or("无文字预览").into();
        let summary = lines.collect::<Vec<_>>().join(" ");
        (kind, title, summary)
    };
    let origin = match &entry.origin {
        ClipOrigin::App(path) => path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("来源未知"),
        ClipOrigin::Remote => "设备未记录",
        ClipOrigin::Device { name, .. } => name,
        ClipOrigin::Unknown => "本机",
    };
    Row {
        data: ClipRow {
            kind: kind.into(),
            title: title.into(),
            summary: summary.into(),
            origin: origin.into(),
            detail: entry.content.text.as_str().into(),
            pinned: entry.pinned,
            favorite: entry.favorite,
            ..Default::default()
        },
        app: match &entry.origin {
            ClipOrigin::App(path) => Some(Key::Application(path.clone())),
            _ => None,
        },
        image: Key::preview(entry, false),
        created_at: entry.created_at,
    }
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
