//! Native Windows history and the keyboard-operated quick panel.

mod assets;
mod brand;
mod focus;
mod instance;
mod layout;
mod prefs;
mod settings;
mod theme;
mod wheel;
mod win;
mod workspace;

use std::cell::RefCell;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use rookieclip_core::clipboard;
use rookieclip_core::config::Preferences;
use rookieclip_core::storage::{ClipOrigin, History, HistoryAction, HistoryEntry};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_COMPSTR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use self::assets::{Cache, Key, Visual};
use self::focus::Target;
use self::instance::Instance;
use self::win::View;
use crate::SharedPreferences;

pub(super) use self::instance::Launch;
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
    launch: Launch,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(instance_guard) = Instance::acquire(&path, launch)? else {
        return Ok(());
    };
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // Explorer can allocate a console for this dual CLI/desktop executable.
    // Keep a shared terminal visible for people who launched it there.
    let mut attached = [0; 2];
    if unsafe { GetConsoleProcessList(&mut attached) } == 1 {
        let console = unsafe { GetConsoleWindow() };
        if !console.0.is_null() {
            let _ = unsafe { ShowWindow(console, SW_HIDE) };
        }
    }
    let initial = History::preferences(&path)?;
    let shared = Arc::new(RwLock::new(initial.clone()));
    theme::apply(&initial);
    let override_hotkey = std::env::var("ROOKIECLIP_HOTKEY").ok();
    let mut hotkey = override_hotkey
        .clone()
        .unwrap_or_else(|| initial.hotkey.clone());
    let (modifiers, key) = parse_hotkey(&hotkey)?;
    let instance = win::register()?;
    let shell = workspace::Shell::new(instance)?;
    let visuals = Rc::new(RefCell::new(Cache::new()));
    let panes = [
        Pane::new(View::new(
            instance,
            false,
            visuals.clone(),
            Some(shell.hwnd),
        )?),
        Pane::new(View::new(instance, true, visuals.clone(), None)?),
    ];
    let window = shell.hwnd;
    panes[QUICK].view.set_quick_size(initial.quick_panel_size);
    let _ = shell.set_topmost(initial.always_on_top);
    panes[HISTORY].view.set_pin(initial.always_on_top);
    let mut hotkey_error =
        unsafe { RegisterHotKey(Some(window), HOTKEY_ID, modifiers | MOD_NOREPEAT, key) }.err();
    if hotkey_error.is_some() && override_hotkey.is_none() && hotkey == "Alt+V" {
        let fallback = "Alt+Shift+V";
        let (modifiers, key) = parse_hotkey(fallback)?;
        if unsafe { RegisterHotKey(Some(window), HOTKEY_ID, modifiers | MOD_NOREPEAT, key) }.is_ok()
        {
            hotkey = fallback.into();
            hotkey_error = None;
        }
    }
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
    let (image_jobs, image_work) = mpsc::sync_channel(24);
    let (image_updates, image_events) = mpsc::channel();
    let (requests, commands) = mpsc::channel();
    let report = Arc::new(Mutex::new(crate::sync::State::default()));
    let settings_page =
        settings::Page::new(instance, window, path.clone(), report.clone(), requests)?;
    let preferences = prefs::Page::new(instance, window, path.clone(), shared.clone())?;
    shell.attach(
        panes[HISTORY].view.hwnd,
        settings_page.hwnd,
        preferences.hwnd,
    );
    let work_updates = updates.clone();
    let work_path = path.clone();
    let work_preferences = shared.clone();
    thread::Builder::new()
        .name("history-ui-worker".into())
        .spawn(move || worker(&work_path, work, work_updates, work_preferences))?;
    let image_path = path.clone();
    let capture_preferences = shared.clone();
    thread::Builder::new()
        .name("history-visuals".into())
        .spawn(move || assets::worker(&image_path, image_work, image_updates))?;
    thread::Builder::new()
        .name("history-ui-capture".into())
        .spawn(move || {
            if let Err(error) = super::capture_session(
                path,
                networked,
                capture_preferences,
                Some((commands, report.clone())),
            ) {
                tracing::warn!(%error, "could not start clipboard capture");
                *report.lock().unwrap() = crate::sync::State::Failed(error.to_string());
                let _ = updates.try_send(Event::CaptureUnavailable(error.to_string()));
            }
        })?;

    let mut ui = Desktop {
        panes,
        shell,
        settings: settings_page,
        preferences,
        instance_guard,
        last_instance_check: Instant::now(),
        quick_wheel: wheel::QuickWheel::default(),
        quick_requested: None,
        shared,
        applied: initial,
        registration,
        override_hotkey: override_hotkey.is_some(),
        registered_hotkey: hotkey_error.is_none().then(|| hotkey.clone()),
        jobs,
        events,
        image_jobs,
        image_events,
        visuals,
        images_pending: HashSet::new(),
        last_repaint: Instant::now(),
        recent: Vec::new(),
        last_refresh: None,
        target: None,
        selecting: None,
        restoring: None,
        serial: 0,
        hotkey_ready: hotkey_error.is_none(),
        hotkey_note: if hotkey_error.is_some() {
            format!("{hotkey} 已被占用")
        } else {
            hotkey
        },
    };
    match launch {
        Launch::Quick => ui.open_quick(QuickOpen::Show),
        Launch::History => ui.open_history(),
        Launch::Hidden if !ui.hotkey_ready && !ui.shell.has_tray() => ui.open_history(),
        Launch::Hidden => {}
    }
    ui.event_loop()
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum QuickOpen {
    Show,
    Toggle,
    CopyLatest,
}

enum WriteTarget {
    Selected(i64),
    Latest {
        clipboard_sequence: u32,
        cancelled: Arc<AtomicBool>,
    },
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
        target: WriteTarget,
    },
    Manage(HistoryAction),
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
        result: Result<u32, WriteError>,
    },
    CaptureUnavailable(String),
    Managed(Result<(), String>),
}

enum WriteError {
    Empty,
    Superseded,
    FileUnavailable,
    Other(String),
}

impl From<rookieclip_core::Error> for WriteError {
    fn from(error: rookieclip_core::Error) -> Self {
        match error {
            rookieclip_core::Error::HistoryFileUnavailable => Self::FileUnavailable,
            _ => Self::Other(error.to_string()),
        }
    }
}

fn write_entry(path: &Path, target: WriteTarget, sequence: u64) -> Result<u32, WriteError> {
    match target {
        WriteTarget::Selected(id) => {
            let entry = History::entry(path, id)?
                .ok_or_else(|| WriteError::Other("历史条目已过期或被清理".into()))?;
            let source = History::read_local_source(path)?;
            Ok(clipboard::writeback_sequence(
                &entry.content,
                &source,
                sequence,
            )?)
        }
        WriteTarget::Latest {
            clipboard_sequence,
            cancelled,
        } => {
            let permitted = || {
                !cancelled.load(Ordering::Acquire) && clipboard::sequence() == clipboard_sequence
            };
            if !permitted() {
                return Err(WriteError::Superseded);
            }
            let entry = History::latest_entry(path)?.ok_or(WriteError::Empty)?;
            let source = History::read_local_source(path)?;
            clipboard::writeback_if(&entry.content, &source, sequence, permitted)?
                .ok_or(WriteError::Superseded)
        }
    }
}

fn worker(
    path: &Path,
    work: Receiver<Work>,
    events: SyncSender<Event>,
    preferences: SharedPreferences,
) {
    let mut sequence = 0u64;
    for job in work {
        let history_limit = preferences.read().unwrap().history_entries.min(2500);
        let event = match job {
            Work::Manage(action) => Event::Managed(
                History::open(path)
                    .and_then(|h| h.apply_history_action(action))
                    .map_err(|error| error.to_string()),
            ),
            Work::Recent => Event::Recent(
                History::summaries(path, "", history_limit).map_err(|err| err.to_string()),
            ),
            Work::Search {
                pane,
                generation,
                keyword,
            } => Event::Search {
                pane,
                generation,
                entries: History::summaries(path, &keyword, history_limit)
                    .map_err(|err| err.to_string()),
            },
            Work::Write { ticket, target } => {
                sequence = sequence.wrapping_add(1);
                Event::Wrote {
                    ticket,
                    result: write_entry(path, target, sequence),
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
    filter: usize,
}

impl Pane {
    fn new(view: View) -> Self {
        Self {
            view,
            rows: Vec::new(),
            keyword: String::new(),
            generation: 0,
            pending_search: None,
            filter: 0,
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
        let previous_top = self.view.top();
        let position = |id| rows.iter().position(|entry| entry.id == id);
        let top = if previous_top == 0 {
            0
        } else {
            self.rows
                .get(previous_top)
                .and_then(|entry| position(entry.id))
                .unwrap_or_else(|| previous_top.min(rows.len().saturating_sub(1)))
        };
        let follow = previous_top == 0
            && self.rows.first().map(|row| (row.id, row.created_at))
                != rows.first().map(|row| (row.id, row.created_at));
        let next = if follow {
            0
        } else {
            selected.and_then(position).unwrap_or(top)
        };
        self.view.set_rows(
            rows.iter()
                .map(|entry| win::Row {
                    id: entry.id,
                    origin: entry.origin.clone(),
                    caption: preview(entry),
                    created_at: entry.created_at,
                    image: entry.image_hash,
                    kind: clip_type(entry),
                    pinned: entry.pinned,
                    favorite: entry.favorite,
                })
                .collect(),
            next,
            top,
        );
        self.rows = rows;
    }
}

fn preview(entry: &HistoryEntry) -> String {
    if let Some(size) = entry.image {
        return format!("图片  ·  {} × {}", size.width, size.height);
    }
    if let Some(count) = entry.file_count {
        let files = entry
            .content
            .text
            .lines()
            .filter(|name| !name.is_empty())
            .collect::<Vec<_>>()
            .join("  ·  ");
        return if count > 1 {
            format!("{count} 项  ·  {files}")
        } else {
            files
        };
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
        text
    }
}

fn clip_type(entry: &HistoryEntry) -> win::ClipType {
    if entry.file_count.is_some() {
        win::ClipType::File
    } else if entry.image.is_some() {
        win::ClipType::Image
    } else if entry
        .content
        .text
        .split_whitespace()
        .any(|word| word.starts_with("https://") || word.starts_with("http://"))
    {
        win::ClipType::Link
    } else {
        win::ClipType::Text
    }
}

struct Selection {
    pane: usize,
    ticket: u64,
    paste: bool,
    target: Option<Target>,
    until: Instant,
    auto_copy: Option<Arc<AtomicBool>>,
}

impl Drop for Selection {
    fn drop(&mut self) {
        if let Some(cancelled) = &self.auto_copy {
            cancelled.store(true, Ordering::Release);
        }
    }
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
    shell: workspace::Shell,
    settings: settings::Page,
    preferences: prefs::Page,
    instance_guard: Instance,
    last_instance_check: Instant,
    quick_wheel: wheel::QuickWheel,
    quick_requested: Option<QuickOpen>,
    shared: SharedPreferences,
    applied: Preferences,
    registration: Registration,
    override_hotkey: bool,
    registered_hotkey: Option<String>,
    jobs: SyncSender<Work>,
    events: Receiver<Event>,
    image_jobs: SyncSender<Key>,
    image_events: Receiver<(Key, Visual)>,
    visuals: Rc<RefCell<Cache>>,
    images_pending: HashSet<Key>,
    last_repaint: Instant,
    recent: Vec<HistoryEntry>,
    last_refresh: Option<Instant>,
    target: Option<Target>,
    selecting: Option<Selection>,
    restoring: Option<Restore>,
    serial: u64,
    hotkey_ready: bool,
    hotkey_note: String,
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
                WM_HOTKEY if message.wParam.0 == HOTKEY_ID as usize => {
                    self.open_quick(QuickOpen::Toggle)
                }
                WM_TIMER if message.hwnd == self.shell.hwnd && message.wParam.0 == TIMER_ID => {
                    self.tick()
                }
                win::CLOSE if message.hwnd == self.shell.hwnd => {
                    if message.wParam.0 == 1 {
                        return Ok(());
                    }
                    let _ = unsafe { ShowWindow(self.shell.hwnd, SW_HIDE) };
                }
                win::CLOSE if pane == Some(QUICK) => self.dismiss(),
                win::QUICK_RESIZED if pane == Some(QUICK) => self
                    .preferences
                    .remember_quick_size(self.panes[QUICK].view.quick_size()),
                win::QUICK_CLICK if pane == Some(QUICK) => {
                    let view = &self.panes[QUICK].view;
                    if let Some(id) = view.take_quick_click() {
                        let enabled = self.shared.read().unwrap().quick_click_to_copy;
                        if enabled && unsafe { IsWindowVisible(view.hwnd) }.as_bool() {
                            if self
                                .selecting
                                .as_ref()
                                .is_some_and(|work| work.auto_copy.is_some())
                            {
                                self.selecting = None;
                            }
                            self.select_entry(QUICK, false, id);
                        }
                    }
                }
                win::CLOSE if message.hwnd == self.settings.hwnd => self.settings.close(),
                win::COMMAND if message.hwnd == self.settings.hwnd => {
                    self.settings.command(message.wParam.0)
                }
                win::COMMAND if message.hwnd == self.preferences.hwnd => {
                    self.preferences.command(message.wParam.0)
                }
                win::COMMAND if message.hwnd == self.shell.hwnd => {
                    let id = (message.wParam.0 & 0xffff) as i32;
                    if (workspace::FIRST_TAB..workspace::FIRST_TAB + 6).contains(&id) {
                        self.open_section((id - workspace::FIRST_TAB) as usize);
                    }
                }
                win::COMMAND if pane.is_some() => self.command(pane.unwrap(), message.wParam.0),
                workspace::TRAY if message.hwnd == self.shell.hwnd => {
                    match self.shell.tray_event(message.lParam) {
                        Some(workspace::TrayEvent::Open) => self.toggle_tray_panel(),
                        Some(workspace::TrayEvent::Menu) => {
                            let startup = self.shared.read().unwrap().start_on_login;
                            match self
                                .shell
                                .tray_menu(startup, self.preferences.startup_available())
                            {
                                Some(workspace::TrayCommand::Settings) => self.open_settings(),
                                Some(workspace::TrayCommand::Startup) => {
                                    self.preferences.set_startup_from_tray(!startup)
                                }
                                Some(workspace::TrayCommand::Exit) => return Ok(()),
                                None => {}
                            }
                        }
                        None => {}
                    }
                }
                WM_MOUSEWHEEL if self.scroll(&message) => {}
                WM_KEYDOWN if self.key(&message) => {}
                workspace::TRAY_RECREATE if message.hwnd == self.shell.hwnd => {
                    self.shell.recreate_tray();
                }
                _ if self.shell.section() != 0
                    && win::contains(self.shell.hwnd, message.hwnd)
                    && unsafe { IsDialogMessageW(self.shell.hwnd, &message) }.as_bool() => {}
                _ => unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                },
            }
        }
    }

    fn open_history(&mut self) {
        Self::result_status(&self.panes[HISTORY], HISTORY, &self.hotkey_note);
        self.open_manager(0);
    }

    fn open_manager(&mut self, section: usize) {
        self.open_section(section);
        let control = if section == 0 {
            self.panes[HISTORY].view.search
        } else {
            self.shell.nav_control(section)
        };
        let target = Target::foreground();
        win::show_foreground(self.shell.hwnd, control);
        focus::activate_panel(self.shell.hwnd, control, target);
    }

    fn open_section(&mut self, index: usize) {
        if index >= 2 {
            self.preferences.open(index);
        }
        self.shell.show_section(index);
        if index == 1 {
            self.settings.open();
        }
    }

    fn open_settings(&mut self) {
        self.quick_requested = None;
        self.restoring = None;
        self.target = None;
        self.dismiss();
        self.open_manager(2);
    }

    fn toggle_tray_panel(&mut self) {
        if unsafe { IsWindowVisible(self.panes[QUICK].view.hwnd) }.as_bool() {
            self.quick_requested = None;
            self.restoring = None;
            self.dismiss();
        } else if self.quick_requested.take().is_none() {
            let open = if self.shared.read().unwrap().copy_latest_on_tray_open {
                QuickOpen::CopyLatest
            } else {
                QuickOpen::Show
            };
            self.open_quick(open);
        }
    }

    fn scroll(&mut self, message: &MSG) -> bool {
        let quick = &self.panes[QUICK];
        if win::contains(quick.view.hwnd, message.hwnd) {
            let delta = (message.wParam.0 >> 16) as i16;
            let rows = self.quick_wheel.scroll_rows(delta);
            quick.view.scroll_rows(rows, quick.rows.len());
            return true;
        }
        if win::contains(self.settings.hwnd, message.hwnd) {
            return self.settings.scroll(message);
        }
        if win::contains(self.preferences.hwnd, message.hwnd)
            && message.hwnd != self.preferences.hwnd
        {
            win::wheel(self.preferences.hwnd, message);
            return true;
        }
        if let Some(pane) = self.panes.iter().find(|pane| {
            win::contains(pane.view.hwnd, message.hwnd) && message.hwnd != pane.view.list
        }) {
            win::wheel(pane.view.list, message);
            return true;
        }
        false
    }

    fn open_quick(&mut self, open: QuickOpen) {
        let toggle = open == QuickOpen::Toggle;
        if self.selecting.is_some() || self.restoring.is_some() {
            if !toggle {
                self.quick_requested = Some(open);
            }
            return;
        }
        self.quick_requested = None;
        let current = Target::foreground();
        let quick = self.panes[QUICK].view.hwnd;
        if unsafe { IsWindowVisible(quick) }.as_bool() {
            if toggle && current.is_some_and(|target| target.hwnd == quick) {
                self.dismiss();
            } else {
                let view = &self.panes[QUICK].view;
                view.show();
                focus::activate_panel(quick, view.search, current);
            }
            return;
        }
        let clipboard_sequence = (open == QuickOpen::CopyLatest).then(clipboard::sequence);
        self.target = current.filter(|target| target.hwnd != self.shell.hwnd);
        self.quick_wheel.reset();
        let pane = &mut self.panes[QUICK];
        pane.generation = pane.generation.wrapping_add(1);
        pane.pending_search = None;
        pane.keyword.clear();
        pane.filter = 0;
        pane.view.filter(0);
        win::set_text(pane.view.search, "");
        pane.render(copy_previews(&self.recent, QUICK, pane.filter));
        pane.view.latest();
        pane.view.status("↑ ↓ 选择   Enter 粘贴   Ctrl+Enter 复制");
        pane.view.show_near_cursor();
        pane.view.show();
        focus::activate_panel(pane.view.hwnd, pane.view.search, current);
        if let Some(clipboard_sequence) = clipboard_sequence {
            self.queue_write(
                QUICK,
                false,
                WriteTarget::Latest {
                    clipboard_sequence,
                    cancelled: Arc::new(AtomicBool::new(false)),
                },
            );
        }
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
            (win::LIST, LBN_SELCHANGE) => self.panes[index].view.update_selection(),
            (win::LIST, LBN_DBLCLK)
                if index != QUICK || !self.shared.read().unwrap().quick_click_to_copy =>
            {
                self.select(index, index == QUICK);
            }
            (win::PIN, BN_CLICKED) => self.panes[index].view.toggle_pin(),
            (win::LATEST, BN_CLICKED) => {
                if index == QUICK {
                    self.quick_wheel.reset();
                }
                self.panes[index].view.latest();
            }
            (win::SETTINGS, BN_CLICKED) if index == HISTORY => self.history_menu(),
            (win::SETTINGS, BN_CLICKED) => self.open_settings(),
            (win::DISMISS, BN_CLICKED) if index == QUICK => self.dismiss(),
            (id, BN_CLICKED)
                if (win::FIRST_FILTER..win::FIRST_FILTER + win::FILTER_LABELS.len() as i32)
                    .contains(&id) =>
            {
                if index == QUICK {
                    self.quick_wheel.reset();
                }
                let pane = &mut self.panes[index];
                pane.filter = (id - win::FIRST_FILTER) as usize;
                pane.view.filter(pane.filter);
                pane.view.latest();
                if pane.keyword.is_empty() {
                    pane.render(copy_previews(&self.recent, index, pane.filter));
                    Self::result_status(pane, index, &self.hotkey_note);
                } else {
                    pane.generation = pane.generation.wrapping_add(1);
                    pane.pending_search = Some(Instant::now());
                    pane.render(Vec::new());
                    pane.view.empty("搜索中…");
                }
            }
            (win::ACTION, BN_CLICKED) if index == QUICK => {
                self.target = None;
                self.dismiss();
                self.open_history();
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
        if index == QUICK {
            self.quick_wheel.reset();
        }
        pane.keyword = keyword;
        pane.view.latest();
        pane.generation = pane.generation.wrapping_add(1);
        if pane.keyword.is_empty() {
            pane.pending_search = None;
            pane.render(copy_previews(&self.recent, index, pane.filter));
            Self::result_status(pane, index, &self.hotkey_note);
        } else {
            pane.render(Vec::new());
            pane.view.empty("搜索中…");
            pane.pending_search = Some(Instant::now() + SEARCH_DELAY);
            pane.view.status("搜索中…");
        }
    }

    fn history_menu(&self) {
        let pane = &self.panes[HISTORY];
        let Some(entry) = pane.view.selection().and_then(|index| pane.rows.get(index)) else {
            return;
        };
        let choice = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                1,
                if entry.pinned {
                    windows::core::w!("取消置顶记录")
                } else {
                    windows::core::w!("置顶记录")
                },
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                2,
                if entry.favorite {
                    windows::core::w!("取消收藏")
                } else {
                    windows::core::w!("收藏记录")
                },
            );
            let _ = AppendMenuW(menu, MF_STRING, 3, windows::core::w!("删除记录"));
            let mut mouse = windows::Win32::Foundation::POINT::default();
            let _ = GetCursorPos(&mut mouse);
            let picked = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY,
                mouse.x,
                mouse.y,
                None,
                self.shell.hwnd,
                None,
            )
            .0;
            let _ = DestroyMenu(menu);
            picked
        };
        let action = match choice {
            1 => HistoryAction::TogglePin(entry.id),
            2 => HistoryAction::ToggleFavorite(entry.id),
            3 if unsafe {
                MessageBoxW(
                    Some(self.shell.hwnd),
                    windows::core::w!("删除这条剪贴板记录？"),
                    windows::core::w!("删除记录"),
                    MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                )
            } == IDYES =>
            {
                HistoryAction::Delete(entry.id)
            }
            _ => return,
        };
        let _ = self.jobs.try_send(Work::Manage(action));
    }

    fn key(&mut self, message: &MSG) -> bool {
        if message.wParam.0 == b'A' as usize
            && unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0
            && (win::contains(self.shell.hwnd, message.hwnd)
                || win::contains(self.panes[QUICK].view.hwnd, message.hwnd))
            && win::select_all_edit(message.hwnd)
        {
            return true;
        }
        if let Some(tab) = self.shell.nav_button(message.hwnd) {
            if message.wParam.0 == VK_RETURN.0 as usize {
                self.open_section(tab);
                return true;
            }
        }
        let Some(index) = self
            .panes
            .iter()
            .position(|pane| win::contains(pane.view.hwnd, message.hwnd))
        else {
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
                if let Some(id) = view.button_id(message.hwnd) {
                    self.command(index, id as usize);
                } else {
                    // A posted EN_CHANGE may not have been processed yet.
                    self.search_changed(index);
                    let ctrl = unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0;
                    self.select(index, index == QUICK && !ctrl);
                }
            }
            VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT if message.hwnd == view.search => {
                let count = self.panes[index].rows.len();
                if count != 0 {
                    let selection = view.selection().unwrap_or(0);
                    let next = match VIRTUAL_KEY(key) {
                        VK_DOWN => (selection + 1).min(count - 1),
                        VK_UP => selection.saturating_sub(1),
                        VK_NEXT => (selection + view.page_size()).min(count - 1),
                        _ => selection.saturating_sub(view.page_size()),
                    };
                    view.select(next);
                }
            }
            VK_TAB => {
                let reverse = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
                let controls: Vec<_> = if index == HISTORY {
                    self.shell
                        .nav_controls()
                        .chain(view.tab_controls())
                        .collect()
                } else {
                    view.tab_controls().collect()
                };
                let current = controls
                    .iter()
                    .position(|handle| *handle == message.hwnd)
                    .unwrap_or(0);
                let step = if reverse { controls.len() - 1 } else { 1 };
                let _ = unsafe { SetFocus(Some(controls[(current + step) % controls.len()])) };
            }
            _ => return false,
        }
        true
    }

    fn select(&mut self, index: usize, paste: bool) {
        let pane = &self.panes[index];
        let Some(id) = pane
            .view
            .selection()
            .and_then(|row| pane.rows.get(row))
            .map(|entry| entry.id)
        else {
            return;
        };
        self.select_entry(index, paste, id);
    }

    fn select_entry(&mut self, index: usize, paste: bool, id: i64) {
        if self.selecting.is_none() && self.restoring.is_none() {
            self.queue_write(index, paste, WriteTarget::Selected(id));
        }
    }

    fn queue_write(&mut self, index: usize, paste: bool, target: WriteTarget) {
        self.serial = self.serial.wrapping_add(1);
        let ticket = self.serial;
        let auto_copy = match &target {
            WriteTarget::Selected(_) => None,
            WriteTarget::Latest { cancelled, .. } => Some(Arc::clone(cancelled)),
        };
        let pane = &self.panes[index];
        if self.jobs.try_send(Work::Write { ticket, target }).is_ok() {
            pane.view.status("正在写入剪贴板…");
            self.selecting = Some(Selection {
                pane: index,
                ticket,
                paste,
                target: self.target,
                until: Instant::now() + Duration::from_secs(5),
                auto_copy,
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
        if self.selecting.is_none()
            && self.restoring.is_none()
            && now.duration_since(self.last_instance_check) >= Duration::from_millis(200)
        {
            self.last_instance_check = now;
            match self.instance_guard.take_request() {
                Ok(Some(Launch::Quick)) => self.open_quick(QuickOpen::Show),
                Ok(Some(Launch::History)) => self.open_history(),
                Ok(_) => {}
                Err(error) => tracing::debug!(%error, "could not consume desktop activation"),
            }
        }
        self.settings.tick();
        if self.preferences.tick() {
            self.apply_preferences();
            self.last_refresh = None;
            for pane in &mut self.panes {
                if !pane.keyword.is_empty() {
                    pane.pending_search = Some(now);
                }
            }
        }
        self.update_visuals(now);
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
            pane.view.refresh_scroll_ui();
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
        if self.selecting.is_none() && self.restoring.is_none() {
            if let Some(open) = self.quick_requested.take() {
                self.open_quick(open);
            }
        }
    }

    fn apply_preferences(&mut self) {
        let current = self.shared.read().unwrap().clone();
        let scale_changed = self.applied.ui_scale_percent != current.ui_scale_percent;
        let colors_changed = self.applied.appearance != current.appearance
            || self.applied.accent_rgb != current.accent_rgb;
        if scale_changed || colors_changed {
            theme::apply(&current);
        }
        if scale_changed {
            self.shell.refresh_scale();
            self.settings.refresh_scale();
            self.preferences.refresh_scale();
            for pane in &self.panes {
                pane.view.refresh_scale();
            }
        }
        if colors_changed {
            self.shell.refresh();
            self.settings.refresh_theme();
            self.preferences.refresh_theme();
            for pane in &self.panes {
                pane.view.refresh_theme();
            }
        }
        if self.applied.always_on_top != current.always_on_top
            && self.shell.set_topmost(current.always_on_top)
        {
            self.panes[HISTORY].view.set_pin(current.always_on_top);
        }
        if !self.override_hotkey && self.applied.hotkey != current.hotkey {
            if self.registration.hotkey {
                let _ = unsafe { UnregisterHotKey(Some(self.shell.hwnd), HOTKEY_ID) };
                self.registration.hotkey = false;
            }
            let register = |text: &str| {
                parse_hotkey(text).is_ok_and(|(modifiers, key)| {
                    unsafe {
                        RegisterHotKey(
                            Some(self.shell.hwnd),
                            HOTKEY_ID,
                            modifiers | MOD_NOREPEAT,
                            key,
                        )
                    }
                    .is_ok()
                })
            };
            if register(&current.hotkey) {
                self.registered_hotkey = Some(current.hotkey.clone());
                self.registration.hotkey = true;
                self.hotkey_note = current.hotkey.clone();
            } else if let Some(old) = self.registered_hotkey.as_ref().filter(|old| register(old)) {
                self.registration.hotkey = true;
                self.hotkey_note = format!("{} 被占用 · 仍使用 {old}", current.hotkey);
            } else {
                self.registered_hotkey = None;
                self.hotkey_note = format!("{} 已被占用", current.hotkey);
            }
            self.hotkey_ready = self.registration.hotkey;
        }
        self.applied = current;
    }

    fn update_visuals(&mut self, now: Instant) {
        let mut changed = false;
        while let Ok((key, visual)) = self.image_events.try_recv() {
            self.images_pending.remove(&key);
            self.visuals.borrow_mut().insert(key, visual);
            changed = true;
        }
        if changed || self.last_repaint.elapsed() >= Duration::from_secs(30) {
            for pane in &self.panes {
                pane.view.redraw_rows();
            }
            self.last_repaint = now;
        }
        let cache = self.visuals.borrow();
        for pane in &self.panes {
            for row in &pane.rows[pane.view.visible_rows(pane.rows.len())] {
                let app = match &row.origin {
                    ClipOrigin::App(path) => Some(Key::Application(path.clone())),
                    _ => None,
                };
                for key in app.into_iter().chain(row.image_hash.map(Key::Image)) {
                    if !self.images_pending.contains(&key)
                        && cache.get(&key).is_none()
                        && self.image_jobs.try_send(key.clone()).is_ok()
                    {
                        self.images_pending.insert(key);
                    }
                }
            }
            if let Some(hash) = pane
                .view
                .selection()
                .and_then(|index| pane.rows.get(index))
                .and_then(|row| row.image_hash)
                .filter(|_| pane.view.has_detail())
            {
                let key = Key::Detail(hash);
                if !self.images_pending.contains(&key)
                    && cache.get(&key).is_none()
                    && self.image_jobs.try_send(key.clone()).is_ok()
                {
                    self.images_pending.insert(key);
                }
            }
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Recent(Ok(rows)) if self.recent != rows => {
                self.recent = rows;
                for (index, pane) in self.panes.iter_mut().enumerate() {
                    if pane.keyword.is_empty() {
                        pane.render(copy_previews(&self.recent, index, pane.filter));
                        if !self
                            .selecting
                            .as_ref()
                            .is_some_and(|work| work.pane == index)
                        {
                            Self::result_status(pane, index, &self.hotkey_note);
                        }
                    } else if unsafe { IsWindowVisible(pane.view.hwnd) }.as_bool() {
                        pane.pending_search
                            .get_or_insert_with(|| Instant::now() + SEARCH_DELAY);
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
                            view.render(copy_previews(&rows, pane, view.filter));
                            Self::result_status(view, pane, &self.hotkey_note);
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
            Event::Managed(result) => {
                self.last_refresh = None;
                if let Err(error) = result {
                    self.panes[HISTORY].view.status(&error);
                }
            }
        }
    }

    fn result_status(pane: &Pane, index: usize, hotkey: &str) {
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
        pane.view.empty(if pane.keyword.is_empty() {
            "暂无剪贴板条目"
        } else {
            "没有匹配的条目"
        });
        let status = if index == HISTORY {
            format!("{} 条记录  ·  {hotkey}", pane.rows.len())
        } else {
            text.into()
        };
        pane.view.status(&status);
    }

    fn wrote(&mut self, ticket: u64, result: Result<u32, WriteError>) {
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
            Err(WriteError::Empty) => {
                pane.view.status("暂无可复制的记录");
                return;
            }
            Err(WriteError::Superseded) => {
                pane.view.status("剪贴板内容已变化，可手动选择复制");
                return;
            }
            Err(WriteError::FileUnavailable) => {
                pane.view.status("文件已移动、删除，或缓存已清理");
                return;
            }
            Err(WriteError::Other(error)) => {
                tracing::warn!(%error, "history writeback failed");
                pane.view.status("复制失败，请重试");
                return;
            }
        };
        if selection.auto_copy.is_some() {
            pane.view.status("已复制最新一条到本机剪贴板");
            return;
        }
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
                && foreground != self.shell.hwnd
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

fn copy_previews(entries: &[HistoryEntry], pane: usize, filter: usize) -> Vec<HistoryEntry> {
    let limit = if pane == QUICK {
        PREVIEW_LIMIT as usize
    } else {
        entries.len()
    };
    entries
        .iter()
        .filter(|entry| match filter {
            1 => entry.image.is_none() && entry.file_count.is_none(),
            2 => entry.image.is_some(),
            3 => entry.file_count.is_some(),
            4 => matches!(clip_type(entry), win::ClipType::Link),
            5 => entry.favorite,
            _ => true,
        })
        .take(limit)
        .map(|item| HistoryEntry {
            id: item.id,
            image: item.image,
            pinned: item.pinned,
            favorite: item.favorite,
            file_count: item.file_count,
            created_at: item.created_at,
            origin: item.origin.clone(),
            image_hash: item.image_hash,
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
