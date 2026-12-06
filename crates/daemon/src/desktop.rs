//! Native Windows history and the keyboard-operated quick panel.

mod focus;
mod win;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use rookieclip_core::clipboard;
use rookieclip_core::config::Settings;
use rookieclip_core::storage::{History, HistoryEntry};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_COMPSTR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use self::focus::Target;
use self::win::View;

const HISTORY: usize = 0;
const QUICK: usize = 1;
const HOTKEY_ID: i32 = 1;
const TIMER_ID: usize = 1;
const PREVIEW_LIMIT: u32 = 50;
const REFRESH: Duration = Duration::from_secs(1);
const SEARCH_DELAY: Duration = Duration::from_millis(120);
const RESTORE_INTERVAL: Duration = Duration::from_millis(50);
const MANUAL: &str = "已复制，请在原窗口手动 Ctrl+V";

pub(super) fn run(
    path: PathBuf,
    networked: bool,
    show_history: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let settings = Settings::default();
    let hotkey = std::env::var("ROOKIECLIP_HOTKEY").unwrap_or(settings.quick_panel_hotkey);
    let (modifiers, key) = parse_hotkey(&hotkey)?;
    let instance = win::register()?;
    let panes = [
        Pane::new(View::new(instance, false)?),
        Pane::new(View::new(instance, true)?),
    ];
    let window = panes[HISTORY].view.hwnd;
    let hotkey_error =
        unsafe { RegisterHotKey(Some(window), HOTKEY_ID, modifiers | MOD_NOREPEAT, key) }.err();
    if hotkey_error.is_some() {
        tracing::warn!(%hotkey, "global hotkey unavailable; set ROOKIECLIP_HOTKEY to choose another");
    }
    if unsafe { SetTimer(Some(window), TIMER_ID, 35, None) } == 0 {
        return Err(win::last_error("could not start Windows UI timer").into());
    }
    let registration = Registration {
        hwnd: window,
        hotkey: hotkey_error.is_none(),
    };
    let (jobs, work) = mpsc::sync_channel(4);
    let (updates, events) = mpsc::sync_channel(12);
    let work_updates = updates.clone();
    thread::Builder::new()
        .name("history-ui-worker".into())
        .spawn(move || worker(&path, work, work_updates, settings.max_history_entries))?;
    thread::Builder::new()
        .name("history-ui-capture".into())
        .spawn(move || {
            if let Err(error) = super::capture(networked) {
                tracing::warn!(%error, "could not start clipboard capture");
                let _ = updates.try_send(Event::CaptureUnavailable(error.to_string()));
            }
        })?;

    let mut ui = Desktop {
        panes,
        jobs,
        events,
        recent: Vec::new(),
        last_refresh: None,
        target: None,
        selecting: None,
        restoring: None,
        serial: 0,
        hotkey_note: hotkey_error
            .map(|_| format!("{hotkey} 已被占用。可用 ROOKIECLIP_HOTKEY 更改。")),
    };
    if show_history || ui.hotkey_note.is_some() {
        ui.open_history();
    }
    let result = ui.event_loop();
    drop(registration);
    result
}

struct Registration {
    hwnd: HWND,
    hotkey: bool,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if self.hotkey {
            let _ = unsafe { UnregisterHotKey(Some(self.hwnd), HOTKEY_ID) };
        }
        let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_ID) };
    }
}

fn parse_hotkey(text: &str) -> io::Result<(HOT_KEY_MODIFIERS, u32)> {
    let invalid =
        || io::Error::other("set ROOKIECLIP_HOTKEY to modifiers and a key, e.g. Alt+Shift+V");
    let mut parts = text.split('+').map(str::trim).peekable();
    let mut modifiers = HOT_KEY_MODIFIERS(0);
    while let Some(part) = parts.next() {
        let part = part.to_ascii_uppercase();
        if parts.peek().is_none() {
            let key = match part.as_bytes() {
                [key] if key.is_ascii_alphanumeric() => u32::from(*key),
                _ => {
                    let function = part
                        .strip_prefix('F')
                        .and_then(|n| n.parse::<u32>().ok())
                        .filter(|n| (1..=11).contains(n))
                        .ok_or_else(invalid)?;
                    0x6f + function
                }
            };
            return (modifiers.0 != 0)
                .then_some((modifiers, key))
                .ok_or_else(invalid);
        }
        let modifier = match part.as_str() {
            "ALT" => MOD_ALT,
            "CTRL" | "CONTROL" => MOD_CONTROL,
            "SHIFT" => MOD_SHIFT,
            "WIN" => MOD_WIN,
            _ => return Err(invalid()),
        };
        if modifiers.0 & modifier.0 != 0 {
            return Err(invalid());
        }
        modifiers |= modifier;
    }
    Err(invalid())
}

enum Work {
    Recent,
    Search {
        pane: usize,
        generation: u64,
        keyword: String,
    },
    Write {
        ticket: u64,
        id: i64,
    },
}

enum Event {
    Recent(Result<Vec<HistoryEntry>, String>),
    Search {
        pane: usize,
        generation: u64,
        entries: Result<Vec<HistoryEntry>, String>,
    },
    Wrote {
        ticket: u64,
        result: Result<u32, String>,
    },
    CaptureUnavailable(String),
}

fn worker(path: &Path, work: Receiver<Work>, events: SyncSender<Event>, history_limit: u32) {
    let mut sequence = 0u64;
    for job in work {
        let event = match job {
            Work::Recent => Event::Recent(
                History::summaries(path, "", history_limit).map_err(|err| err.to_string()),
            ),
            Work::Search {
                pane,
                generation,
                keyword,
            } => {
                let limit = if pane == QUICK {
                    PREVIEW_LIMIT
                } else {
                    history_limit
                };
                Event::Search {
                    pane,
                    generation,
                    entries: History::summaries(path, &keyword, limit)
                        .map_err(|err| err.to_string()),
                }
            }
            Work::Write { ticket, id } => {
                sequence = sequence.wrapping_add(1);
                let result = (|| -> rookieclip_core::Result<u32> {
                    let entry = History::entry(path, id)?
                        .ok_or_else(|| io::Error::other("历史条目已过期或被清理"))?;
                    let source = History::read_local_source(path)?;
                    clipboard::writeback_sequence(&entry.content, &source, sequence)
                })();
                Event::Wrote {
                    ticket,
                    result: result.map_err(|err| err.to_string()),
                }
            }
        };
        match events.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => tracing::debug!("history UI response queue is full"),
            Err(TrySendError::Disconnected(_)) => break,
        }
    }
}

struct Pane {
    view: View,
    rows: Vec<HistoryEntry>,
    keyword: String,
    generation: u64,
    pending_search: Option<Instant>,
}

impl Pane {
    fn new(view: View) -> Self {
        Self {
            view,
            rows: Vec::new(),
            keyword: String::new(),
            generation: 0,
            pending_search: None,
        }
    }

    fn render(&mut self, rows: Vec<HistoryEntry>) {
        if self.rows == rows {
            return;
        }
        let selected = self
            .view
            .selection()
            .and_then(|index| self.rows.get(index))
            .map(|entry| entry.id);
        let next = selected
            .and_then(|id| rows.iter().position(|entry| entry.id == id))
            .unwrap_or(0);
        self.view.set_rows(rows.iter().map(preview), next);
        self.rows = rows;
    }
}

fn preview(entry: &HistoryEntry) -> String {
    if let Some(size) = entry.image {
        return format!("图片  ·  {} × {}", size.width, size.height);
    }
    let text = entry
        .content
        .text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let kind = if entry.content.html.is_some() {
        "HTML"
    } else {
        "文本"
    };
    if text.is_empty() {
        format!("{kind}  ·  无文字预览")
    } else {
        format!("{kind}  ·  {text}")
    }
}

struct Selection {
    pane: usize,
    ticket: u64,
    paste: bool,
    target: Option<Target>,
    until: Instant,
}

struct Restore {
    target: Target,
    clipboard_sequence: Option<u32>,
    next: Instant,
    until: Instant,
    retries: u8,
}

struct Desktop {
    panes: [Pane; 2],
    jobs: SyncSender<Work>,
    events: Receiver<Event>,
    recent: Vec<HistoryEntry>,
    last_refresh: Option<Instant>,
    target: Option<Target>,
    selecting: Option<Selection>,
    restoring: Option<Restore>,
    serial: u64,
    hotkey_note: Option<String>,
}

impl Desktop {
    fn event_loop(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let mut message = MSG::default();
        loop {
            match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
                -1 => return Err(win::last_error("Windows message queue failed").into()),
                0 => return Ok(()),
                _ => {}
            }
            let pane = self
                .panes
                .iter()
                .position(|pane| pane.view.hwnd == message.hwnd);
            match message.message {
                WM_HOTKEY if message.wParam.0 == HOTKEY_ID as usize => self.hotkey(),
                WM_TIMER if pane == Some(HISTORY) && message.wParam.0 == TIMER_ID => self.tick(),
                win::CLOSE if pane == Some(HISTORY) => return Ok(()),
                win::CLOSE if pane == Some(QUICK) => self.dismiss(),
                win::COMMAND if pane.is_some() => self.command(pane.unwrap(), message.wParam.0),
                win::RESIZE if pane.is_some() => {
                    let view = &mut self.panes[pane.unwrap()].view;
                    if message.wParam.0 != 0 {
                        view.scale_fonts();
                    }
                    view.layout();
                }
                WM_KEYDOWN if self.key(&message) => {}
                _ => unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                },
            }
        }
    }

    fn open_history(&mut self) {
        let pane = &self.panes[HISTORY];
        pane.view.status(
            self.hotkey_note
                .as_deref()
                .unwrap_or("输入关键词搜索，Enter 复制选中项"),
        );
        pane.view.show();
    }

    fn hotkey(&mut self) {
        if self.selecting.is_some() || self.restoring.is_some() {
            return;
        }
        let current = Target::foreground();
        let quick = self.panes[QUICK].view.hwnd;
        if current.is_some_and(|target| target.hwnd == quick) {
            self.dismiss();
            return;
        }
        self.target = current.filter(|target| target.hwnd != self.panes[HISTORY].view.hwnd);
        let pane = &mut self.panes[QUICK];
        pane.generation = pane.generation.wrapping_add(1);
        pane.pending_search = None;
        pane.keyword.clear();
        win::set_text(pane.view.search, "");
        pane.render(copy_previews(&self.recent, QUICK));
        pane.view.select(0);
        pane.view.status("↑ ↓ 选择   Enter 粘贴   Ctrl+Enter 复制");
        pane.view.show_near_cursor();
        pane.view.show();
        focus::activate_panel(pane.view.hwnd, pane.view.search, current);
    }

    fn dismiss(&mut self) {
        self.close_panel(None);
        if self
            .selecting
            .as_ref()
            .is_some_and(|selection| selection.pane == QUICK)
        {
            self.selecting = None;
        }
    }

    fn command(&mut self, index: usize, word: usize) {
        let id = (word & 0xffff) as i32;
        let notice = (word >> 16) as u32;
        match (id, notice) {
            (win::SEARCH, EN_CHANGE) => self.search_changed(index),
            (win::LIST, LBN_DBLCLK) => self.select(index, index == QUICK),
            (win::ACTION, BN_CLICKED) if index == QUICK => {
                self.target = None;
                self.open_history();
                self.dismiss();
            }
            (win::ACTION, BN_CLICKED) => self.select(index, false),
            _ => {}
        }
    }

    fn search_changed(&mut self, index: usize) {
        let pane = &mut self.panes[index];
        let keyword = win::text(pane.view.search).trim().to_owned();
        if pane.keyword == keyword {
            return;
        }
        pane.keyword = keyword;
        pane.generation = pane.generation.wrapping_add(1);
        if pane.keyword.is_empty() {
            pane.pending_search = None;
            pane.render(copy_previews(&self.recent, index));
            Self::result_status(pane, index);
        } else {
            pane.render(Vec::new());
            pane.pending_search = Some(Instant::now() + SEARCH_DELAY);
            pane.view.status("搜索中…");
        }
    }

    fn key(&mut self, message: &MSG) -> bool {
        let root = win::root(message.hwnd);
        let Some(index) = self.panes.iter().position(|pane| pane.view.hwnd == root) else {
            return false;
        };
        let view = &self.panes[index].view;
        let key = message.wParam.0 as u16;
        if message.hwnd == view.search && composing(view.search) {
            return false;
        }
        match VIRTUAL_KEY(key) {
            VK_ESCAPE if index == QUICK => self.dismiss(),
            VK_RETURN => {
                if message.hwnd == view.action {
                    self.command(index, win::ACTION as usize);
                } else {
                    // A posted EN_CHANGE may not have been processed yet.
                    self.search_changed(index);
                    let ctrl = unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0;
                    self.select(index, index == QUICK && !ctrl);
                }
            }
            VK_UP | VK_DOWN if message.hwnd == view.search => {
                let count = self.panes[index].rows.len();
                if count != 0 {
                    let selection = view.selection().unwrap_or(0);
                    let next = if key == VK_DOWN.0 {
                        (selection + 1).min(count - 1)
                    } else {
                        selection.saturating_sub(1)
                    };
                    view.select(next);
                }
            }
            VK_TAB => {
                let reverse = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
                let controls = [view.search, view.list, view.action];
                let current = controls
                    .iter()
                    .position(|handle| *handle == message.hwnd)
                    .unwrap_or(0);
                let _ = unsafe {
                    SetFocus(Some(controls[(current + if reverse { 2 } else { 1 }) % 3]))
                };
            }
            _ => return false,
        }
        true
    }

    fn select(&mut self, index: usize, paste: bool) {
        if self.selecting.is_some() || self.restoring.is_some() {
            return;
        }
        let pane = &self.panes[index];
        let Some(id) = pane
            .view
            .selection()
            .and_then(|row| pane.rows.get(row))
            .map(|entry| entry.id)
        else {
            return;
        };
        self.serial = self.serial.wrapping_add(1);
        let ticket = self.serial;
        if self.jobs.try_send(Work::Write { ticket, id }).is_ok() {
            pane.view.status("正在写入剪贴板…");
            self.selecting = Some(Selection {
                pane: index,
                ticket,
                paste,
                target: self.target,
                until: Instant::now() + Duration::from_secs(5),
            });
        } else {
            pane.view.status("历史正在处理，请稍后再次选择");
        }
    }

    fn tick(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.event(event);
        }
        let now = Instant::now();
        if self
            .selecting
            .as_ref()
            .is_some_and(|selection| now >= selection.until)
        {
            let selection = self.selecting.take().unwrap();
            self.panes[selection.pane]
                .view
                .status("写入剪贴板超时，请重试");
        }
        for (index, pane) in self.panes.iter_mut().enumerate() {
            if pane.pending_search.is_some_and(|due| now >= due)
                && self
                    .jobs
                    .try_send(Work::Search {
                        pane: index,
                        generation: pane.generation,
                        keyword: pane.keyword.clone(),
                    })
                    .is_ok()
            {
                pane.pending_search = None;
            }
        }
        if self
            .last_refresh
            .is_none_or(|last| now.duration_since(last) >= REFRESH)
            && self.jobs.try_send(Work::Recent).is_ok()
        {
            self.last_refresh = Some(now);
        }
        self.restore_and_paste(now);
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Recent(Ok(rows)) if self.recent != rows => {
                self.recent = rows;
                for (index, pane) in self.panes.iter_mut().enumerate() {
                    if pane.keyword.is_empty() {
                        pane.render(copy_previews(&self.recent, index));
                        if !self
                            .selecting
                            .as_ref()
                            .is_some_and(|work| work.pane == index)
                            && (index != HISTORY || self.hotkey_note.is_none())
                        {
                            Self::result_status(pane, index);
                        }
                    }
                }
            }
            Event::Recent(Err(error)) => {
                tracing::debug!(%error, "could not refresh history previews")
            }
            Event::Recent(_) => {}
            Event::Search {
                pane,
                generation,
                entries,
            } => {
                let view = &mut self.panes[pane];
                if view.generation == generation && !view.keyword.is_empty() {
                    match entries {
                        Ok(rows) => {
                            view.render(rows);
                            Self::result_status(view, pane);
                        }
                        Err(error) => {
                            tracing::warn!(%error, "history search failed");
                            view.view.status("搜索失败，请重试");
                        }
                    }
                }
            }
            Event::CaptureUnavailable(error) => {
                tracing::warn!(%error, "history UI remains available");
                self.panes[HISTORY]
                    .view
                    .status("采集未启动，仍可浏览本机历史");
            }
            Event::Wrote { ticket, result } => self.wrote(ticket, result),
        }
    }

    fn result_status(pane: &Pane, index: usize) {
        let text = if pane.rows.is_empty() {
            if pane.keyword.is_empty() {
                "暂无剪贴板条目"
            } else {
                "没有匹配的条目"
            }
        } else if index == QUICK {
            "↑ ↓ 选择   Enter 粘贴   Ctrl+Enter 复制"
        } else {
            "Enter 复制选中项"
        };
        pane.view.status(text);
    }

    fn wrote(&mut self, ticket: u64, result: Result<u32, String>) {
        if !self
            .selecting
            .as_ref()
            .is_some_and(|work| work.ticket == ticket)
        {
            return;
        }
        let selection = self.selecting.take().unwrap();
        let pane = &self.panes[selection.pane];
        let clipboard_sequence = match result {
            Ok(sequence) => sequence,
            Err(error) => {
                tracing::warn!(%error, "history writeback failed");
                pane.view.status("复制失败，请重试");
                return;
            }
        };
        if selection.pane == HISTORY {
            pane.view.status("已复制到剪贴板");
            return;
        }
        self.target = selection.target;
        self.close_panel(selection.paste.then_some(clipboard_sequence));
    }

    fn close_panel(&mut self, clipboard_sequence: Option<u32>) {
        let quick = self.panes[QUICK].view.hwnd;
        let was_active = unsafe { GetForegroundWindow() } == quick;
        let target = self.target.take().filter(|_| was_active);
        // Hand off activation while the panel still owns it. Hiding first can
        // hand the foreground lock to an unrelated window in the Z order.
        if let Some(target) = target {
            target.restore();
        }
        let _ = unsafe { ShowWindow(quick, SW_HIDE) };
        if let Some(target) = target {
            if clipboard_sequence.is_some() || !target.ready() {
                let now = Instant::now();
                self.restoring = Some(Restore {
                    target,
                    clipboard_sequence,
                    next: now,
                    until: now + Duration::from_secs(1),
                    retries: 0,
                });
            }
        } else if clipboard_sequence.is_some() && was_active {
            self.manual_paste();
        }
    }

    fn restore_and_paste(&mut self, now: Instant) {
        let Some(pending) = &mut self.restoring else {
            return;
        };
        let automatic_paste = pending.clipboard_sequence.is_some();
        if pending
            .clipboard_sequence
            .is_some_and(|written| clipboard::sequence() != written)
        {
            self.restoring = None;
            let pane = &self.panes[QUICK].view;
            pane.status("剪贴板内容已变化，请重新选择");
            let _ = unsafe { ShowWindow(pane.hwnd, SW_SHOWNOACTIVATE) };
        } else if pending.target.ready() && (!automatic_paste || focus::keys_released()) {
            let target = pending.target;
            self.restoring = None;
            if automatic_paste {
                if focus::paste(target) {
                    tracing::info!("restored original focus and submitted Ctrl+V");
                } else {
                    self.manual_paste();
                }
            }
        } else if now >= pending.until
            || (!pending.target.ready() && pending.retries >= 3 && now >= pending.next)
        {
            self.restoring = None;
            if automatic_paste {
                self.manual_paste();
            }
        } else if !pending.target.ready() && now >= pending.next {
            let foreground = unsafe { GetForegroundWindow() };
            if !foreground.0.is_null()
                && foreground != self.panes[QUICK].view.hwnd
                && foreground != pending.target.hwnd
                && foreground != self.panes[HISTORY].view.hwnd
            {
                self.restoring = None;
                if automatic_paste {
                    self.manual_paste();
                }
                return;
            }
            pending.target.restore();
            pending.retries += 1;
            pending.next = now + RESTORE_INTERVAL;
        }
    }

    fn manual_paste(&self) {
        tracing::info!("clipboard written; automatic paste could not be confirmed");
        let panel = &self.panes[QUICK].view;
        panel.status(MANUAL);
        let _ = unsafe { ShowWindow(panel.hwnd, SW_SHOWNOACTIVATE) };
    }
}

fn copy_previews(entries: &[HistoryEntry], pane: usize) -> Vec<HistoryEntry> {
    let limit = if pane == QUICK {
        PREVIEW_LIMIT as usize
    } else {
        entries.len()
    };
    entries
        .iter()
        .take(limit)
        .map(|item| HistoryEntry {
            id: item.id,
            image: item.image,
            content: rookieclip_core::model::ClipboardContent {
                text: item.content.text.clone(),
                html: item.content.html.clone(),
                image: None,
                files: None,
            },
        })
        .collect()
}

fn composing(hwnd: HWND) -> bool {
    unsafe {
        let context = ImmGetContext(hwnd);
        if context.0.is_null() {
            return false;
        }
        let compositing = ImmGetCompositionStringW(context, GCS_COMPSTR, None, 0) > 0;
        let _ = ImmReleaseContext(hwnd, context);
        compositing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_hotkey_accepts_the_default_and_a_temporary_alternative() -> io::Result<()> {
        assert_eq!(parse_hotkey("Alt+V")?, (MOD_ALT, u32::from(b'V')));
        assert_eq!(
            parse_hotkey("Alt+Shift+V")?,
            (MOD_ALT | MOD_SHIFT, u32::from(b'V'))
        );
        assert!(parse_hotkey("V").is_err());
        assert!(parse_hotkey("Alt+Alt+V").is_err());
        Ok(())
    }
}
