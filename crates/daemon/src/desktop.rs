//! Shared Slint desktop host.

mod assets;
#[cfg_attr(target_os = "macos", path = "desktop/macos/focus.rs")]
mod focus;
mod instance;
#[cfg(target_os = "macos")]
#[path = "desktop/macos/native.rs"]
mod macos;
#[cfg(target_os = "macos")]
#[path = "desktop/macos/updates.rs"]
pub(super) mod macos_updates;
#[cfg_attr(target_os = "macos", path = "desktop/macos/platform.rs")]
mod platform;
mod prefs;
mod settings;
mod view;
#[cfg_attr(target_os = "macos", path = "desktop/macos/workspace.rs")]
mod workspace;

use std::cell::RefCell;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use self::assets::{Cache, Key, Visual};
use self::focus::Target;
use self::instance::Instance;
use self::view::View;
use crate::update_activity::{Activity, Operation, QuietPeriod, UpdateStatus};
use crate::{PreferenceState, SharedPreferences};
use rookieclip_core::clipboard;
use rookieclip_core::config::{Preferences, TrayClickAction};
use rookieclip_core::storage::{ClipOrigin, History, HistoryAction, HistoryEntry};
use slint::{CloseRequestResponse, ComponentHandle, SharedString, Timer, TimerMode};

slint::include_modules!();

pub(super) use self::instance::Launch;
const HISTORY: usize = 0;
const QUICK: usize = 1;
const PREVIEW_LIMIT: u32 = 50;
const REFRESH: Duration = Duration::from_secs(1);
const SEARCH_DELAY: Duration = Duration::from_millis(120);
#[cfg(windows)]
const RESTORE_INTERVAL: Duration = Duration::from_millis(50);
#[cfg(target_os = "macos")]
const RESTORE_INTERVAL: Duration = Duration::from_millis(150);
const QUICK_DEFAULT: (i32, i32) = (408, 552);

pub(super) fn run(
    path: PathBuf,
    networked: bool,
    launch: Launch,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    let mut report_ready = {
        match unsafe { macos::rc_resident_start(launch == Launch::Hidden, networked) } {
            1 => return Ok(()),
            0 => {}
            _ => return Err(io::Error::other("无法启动 RookieClip 桌面程序").into()),
        }
        let hosted = unsafe { macos::rc_resident_worker() };
        if hosted && path.is_file() && unsafe { macos::rc_resident_probing() } {
            History::check_update_schema(&path)?;
        }
        hosted
    };
    #[cfg(windows)]
    let mut probe = rookieclip_daemon::handoff::Probe::from_env().map(|probe| (probe, false));
    #[cfg(windows)]
    if probe.is_some() {
        History::check_update_schema(&path)?;
    }
    #[cfg(windows)]
    if probe.is_none() {
        let mode = match launch {
            Launch::Quick => "--popup",
            Launch::History => "--ui",
            Launch::Hidden => "--panel",
        };
        if rookieclip_daemon::resident::redirect_legacy_desktop(mode, networked)?
            || (!rookieclip_daemon::resident::active()
                && rookieclip_daemon::resident::start_if_installed(mode, networked)?)
        {
            return Ok(());
        }
    }
    #[cfg(windows)]
    let register_now = probe.is_none();
    #[cfg(target_os = "macos")]
    let register_now = true;
    let Some(instance_guard) = Instance::acquire(&path, launch)? else {
        return Ok(());
    };
    platform::prepare();
    let initial = History::preferences(&path)?;
    let shared = Arc::new(PreferenceState::new(initial.clone()));
    let override_hotkey = std::env::var("ROOKIECLIP_HOTKEY").ok();
    let hotkey = override_hotkey
        .clone()
        .unwrap_or_else(|| initial.hotkey.clone());
    let _ = parse_hotkey(&hotkey)?;
    #[cfg(windows)]
    let exit_probe = probe
        .as_ref()
        .is_some_and(|(probe, _)| probe.exit_after_update());
    #[cfg(windows)]
    let mut shell = workspace::Shell::new(exit_probe)?;
    #[cfg(target_os = "macos")]
    let mut shell = workspace::Shell::new()?;
    shell.set_private_mode(initial.private_mode);
    let manager = ManagerWindow::new()?;
    let quick = QuickWindow::new()?;
    let visuals = Rc::new(RefCell::new(Cache::new()));
    let panes = [
        Pane::new(View::manager(manager.clone_strong(), visuals.clone())),
        Pane::new(View::quick(quick.clone_strong(), visuals.clone())),
    ];
    panes[HISTORY].view.ui().set_pinned(initial.always_on_top);
    let dark = platform::apply_appearance(initial.appearance);
    let reduce_motion = platform::reduce_motion();
    for pane in &panes {
        pane.view.appearance(&initial, dark);
        pane.view.set_reduce_motion(reduce_motion);
    }
    let (hotkey, hotkey_ready) = if register_now {
        register_startup_hotkey(&mut shell, &hotkey, override_hotkey.is_none())
    } else {
        (hotkey, false)
    };
    if register_now && !hotkey_ready {
        tracing::warn!(%hotkey, "global hotkey unavailable; set ROOKIECLIP_HOTKEY to choose another");
    }
    tracing::info!(menu = shell.has_tray(), %hotkey, hotkey_ready, private = initial.private_mode, "desktop initialized");
    let (jobs, work) = mpsc::sync_channel(4);
    let (updates, events) = mpsc::sync_channel(12);
    let (image_jobs, image_work) = mpsc::sync_channel(24);
    let (image_updates, image_events) = mpsc::channel();
    let (requests, commands) = mpsc::channel();
    let report = Arc::new(Mutex::new(crate::sync::State::default()));
    let settings = settings::Page::new(
        manager.clone_strong(),
        path.clone(),
        report.clone(),
        requests,
        shared.clone(),
    )?;
    let preferences = prefs::Page::new(manager.clone_strong(), path.clone(), shared.clone())?;
    let work_updates = updates.clone();
    let work_path = path.clone();
    let work_preferences = shared.clone();
    thread::Builder::new()
        .name("history-ui-worker".into())
        .spawn(move || worker(&work_path, work, work_updates, work_preferences))?;
    #[cfg(windows)]
    let file_jobs = {
        let (jobs, work) = mpsc::sync_channel(12);
        let results = image_updates.clone();
        let database = path.clone();
        thread::Builder::new()
            .name("history-file-previews".into())
            .spawn(move || assets::file_worker(&database, work, results))?;
        jobs
    };
    let image_path = path.clone();
    thread::Builder::new()
        .name("history-visuals".into())
        .spawn(move || assets::worker(&image_path, image_work, image_updates))?;
    let capture_preferences = shared.clone();
    let update_activity = Activity::default();
    let capture_activity = update_activity.clone();
    let capture_ready = Arc::new(AtomicBool::new(false));
    let reader_ready = capture_ready.clone();
    thread::Builder::new()
        .name("history-ui-capture".into())
        .spawn(move || {
            if let Err(error) = super::capture_session(
                path,
                networked,
                capture_preferences,
                Some((commands, report.clone())),
                capture_activity,
                Some(reader_ready),
            ) {
                tracing::warn!(%error, "could not start clipboard capture");
                *report.lock().unwrap() = crate::sync::State::Failed(error.to_string());
                let _ = updates.try_send(Event::CaptureUnavailable(error.to_string()));
            }
        })?;
    let (tx, actions) = mpsc::channel();
    for (index, pane) in panes.iter().enumerate() {
        pane.connect(index, &tx);
    }
    for (window, pane) in [(manager.window(), HISTORY), (quick.window(), QUICK)] {
        let tx = tx.clone();
        window.on_close_requested(move || {
            let _ = tx.send(UiAction::Close(pane));
            CloseRequestResponse::KeepWindowShown
        });
    }
    let sender = tx.clone();
    manager.on_navigate(move |section| {
        let _ = sender.send(UiAction::Navigate(section as usize));
    });
    let sender = tx.clone();
    manager.global::<PreferencesUi>().on_edit(move |id, value| {
        let _ = sender.send(UiAction::PreferenceEdit(id, value));
    });
    let sender = tx.clone();
    manager.global::<PreferencesUi>().on_commit(move |id| {
        let _ = sender.send(UiAction::PreferenceCommit(id));
    });
    let sender = tx.clone();
    manager.global::<PreferencesUi>().on_action(move |name| {
        let _ = sender.send(UiAction::Preference(name));
    });
    let sender = tx.clone();
    manager.global::<PreferencesUi>().on_check_update(move || {
        let _ = sender.send(UiAction::CheckUpdate);
    });
    let sender = tx.clone();
    manager.global::<SyncUi>().on_select(move |index| {
        let _ = sender.send(UiAction::Device(index));
    });
    let sender = tx.clone();
    manager.global::<SyncUi>().on_action(move |name| {
        let _ = sender.send(UiAction::Sync(name));
    });

    let mut ui = Desktop {
        actions,
        #[cfg(target_os = "macos")]
        action_sender: tx,
        manager,
        panes,
        shell,
        settings,
        preferences,
        instance_guard,
        last_instance_check: Instant::now(),
        #[cfg(windows)]
        quick_frame: platform::WindowHandle::default(),
        #[cfg(target_os = "macos")]
        quick_needs_position: false,
        quick_size: initial.quick_panel_size.unwrap_or(QUICK_DEFAULT),
        quick_requested: None,
        shared,
        applied: initial,
        override_hotkey: override_hotkey.is_some(),
        registered_hotkey: hotkey_ready.then(|| hotkey.clone()),
        jobs,
        events,
        #[cfg(windows)]
        file_jobs,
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
        pending_delete: None,
        serial: 0,
        hotkey_ready,
        #[cfg(windows)]
        resident_dark: dark,
        update_activity,
        capture_ready,
        exit_requested: false,
        check_update: false,
        hotkey_note: if hotkey_ready {
            platform::display_hotkey(&hotkey)
        } else {
            format!("{} 已被占用", platform::display_hotkey(&hotkey))
        },
    };
    #[cfg(windows)]
    let updater = Rc::new(RefCell::new(if exit_probe {
        None
    } else {
        crate::updates::start(ui.applied.update_check_minutes)
    }));
    #[cfg(windows)]
    if probe.is_none() && updater.borrow().is_some() && ui.applied.start_on_login {
        if let Err(error) = prefs::set_startup(&ui.applied) {
            tracing::warn!(%error, "could not move the startup entry to the installed copy");
        }
    }
    let timer = Timer::default();
    let mut launch = Some(launch);
    #[cfg(windows)]
    let timer_updater = Rc::clone(&updater);
    #[cfg(windows)]
    let layout_migrating = Rc::new(std::cell::Cell::new(false));
    #[cfg(windows)]
    let timer_layout_migrating = Rc::clone(&layout_migrating);
    #[cfg(windows)]
    let mut needs_layout = rookieclip_daemon::resident::needs_layout_migration();
    #[cfg(target_os = "macos")]
    let updater = macos_updates::Updater::start(ui.applied.update_check_minutes);
    #[cfg(target_os = "macos")]
    let mut next_wait_log = Instant::now();
    let mut quiet = QuietPeriod::default();
    let mut restart = None;
    let mut last_update_status = None;
    let mut update_minutes = ui.applied.update_check_minutes;
    timer.start(TimerMode::Repeated, Duration::from_millis(20), move || {
        #[cfg(windows)]
        if restart.is_some() {
            return;
        }
        #[cfg(windows)]
        if let Some((handoff, reported)) = probe.as_mut() {
            if !*reported && ui.capture_ready.load(Ordering::Acquire) {
                *reported = handoff.ready().is_ok();
            }
            let Some(open_quick) = handoff.released() else {
                return;
            };
            if exit_probe {
                if handoff.accepted().is_ok() {
                    let _ = slint::quit_event_loop();
                }
                return;
            }
            let (registered, succeeded) =
                register_startup_hotkey(&mut ui.shell, &hotkey, !ui.override_hotkey);
            ui.hotkey_ready = succeeded;
            ui.hotkey_note = platform::display_hotkey(&registered);
            if !succeeded {
                ui.hotkey_note.push_str(" 已被占用");
            }
            ui.registered_hotkey = succeeded.then_some(registered);
            let _ = handoff.accepted();
            if open_quick {
                launch = Some(Launch::Quick);
            }
            probe = None;
        }
        #[cfg(target_os = "macos")]
        if report_ready
            && ui.capture_ready.load(Ordering::Acquire)
            && unsafe { macos::rc_resident_ready(networked) }
        {
            report_ready = false;
            if ui.applied.start_on_login {
                let _ = prefs::set_startup(&ui.applied);
            }
        }
        match launch.take() {
            Some(Launch::Quick) => ui.open_quick(QuickOpen::Show),
            Some(Launch::History) => ui.open_history(),
            Some(Launch::Hidden) if !ui.hotkey_ready && !ui.shell.has_tray() => ui.open_history(),
            _ => {}
        }
        ui.tick();
        #[cfg(windows)]
        ui.publish_resident_state();
        let check = std::mem::take(&mut ui.check_update);
        let interval = ui.applied.update_check_minutes;
        #[cfg(windows)]
        let (ready, status) = timer_updater.borrow_mut().as_mut().map_or(
            (false, UpdateStatus::Unavailable),
            |updater| {
                if update_minutes != interval {
                    updater.set_interval(interval);
                }
                if check {
                    updater.check_now();
                }
                (updater.ready(), updater.status())
            },
        );
        #[cfg(target_os = "macos")]
        let (ready, status) =
            updater
                .as_ref()
                .map_or((false, UpdateStatus::Unavailable), |updater| {
                    if update_minutes != interval {
                        updater.set_interval(interval);
                    }
                    if check {
                        updater.check_now();
                    }
                    (updater.ready(), updater.status())
                });
        update_minutes = interval;
        if last_update_status != Some(status) {
            let form = ui.manager.global::<PreferencesUi>();
            form.set_can_check_update(status.can_check());
            form.set_has_updater(status != UpdateStatus::Unavailable);
            form.set_update_status(status.message().into());
            last_update_status = Some(status);
        }
        #[cfg(target_os = "macos")]
        if restart.is_some() {
            if updater
                .as_ref()
                .is_some_and(macos_updates::Updater::installing)
            {
                return;
            }
            restart = None;
        }
        #[cfg(windows)]
        let ready_to_switch = ready || needs_layout;
        #[cfg(target_os = "macos")]
        let ready_to_switch = ready;
        let blocked = ready_to_switch.then(|| ui.update_blocker()).flatten();
        let sequence = (ready_to_switch && blocked.is_none()).then(clipboard::sequence);
        #[cfg(target_os = "macos")]
        if ready && Instant::now() >= next_wait_log {
            let reason = blocked.unwrap_or(c"clipboard idle or active transfers");
            unsafe { macos_updates::rc_macos_update_waiting(reason.as_ptr()) };
            next_wait_log = Instant::now() + Duration::from_secs(10);
        }
        if !quiet.elapsed(sequence, Instant::now()) {
            return;
        }
        let Some(reservation) = ui.update_activity.reserve_restart() else {
            return;
        };
        #[cfg(windows)]
        if std::mem::take(&mut needs_layout) {
            match rookieclip_daemon::resident::migrate_when_idle(networked) {
                Ok(true) => {
                    timer_layout_migrating.set(true);
                    restart = Some(reservation);
                    let _ = slint::quit_event_loop();
                    return;
                }
                Ok(false) => {}
                Err(error) => tracing::warn!(%error, "could not arrange Windows layout migration"),
            }
        }
        #[cfg(windows)]
        let handoff_hotkey = ui
            .registered_hotkey
            .as_deref()
            .and_then(|key| parse_hotkey(key).ok())
            .map(|key| (key.modifiers, key.key));
        #[cfg(windows)]
        if timer_updater.borrow_mut().as_mut().is_some_and(|updater| {
            updater.restart(
                networked,
                handoff_hotkey,
                platform::apply_appearance(ui.applied.appearance),
            )
        }) {
            restart = Some(reservation);
            let _ = slint::quit_event_loop();
        }
        #[cfg(target_os = "macos")]
        if updater
            .as_ref()
            .is_some_and(|updater| updater.install(networked))
        {
            restart = Some(reservation);
        }
    });
    slint::run_event_loop_until_quit()?;
    #[cfg(windows)]
    if !layout_migrating.get() {
        if let Some(updater) = updater.borrow_mut().as_mut() {
            updater.apply_on_exit();
        }
    }
    Ok(())
}

fn register_startup_hotkey(
    shell: &mut workspace::Shell,
    desired: &str,
    fallback: bool,
) -> (String, bool) {
    let Ok(key) = parse_hotkey(desired) else {
        return (desired.into(), false);
    };
    if shell.register_hotkey(key) {
        return (desired.into(), true);
    }
    if fallback && parse_hotkey("Alt+V").ok() == Some(key) {
        let alternate = "Alt+Shift+V";
        if parse_hotkey(alternate).is_ok_and(|key| shell.register_hotkey(key)) {
            return (alternate.into(), true);
        }
    }
    (desired.into(), false)
}

enum UiAction {
    Search(usize, SharedString),
    Category(usize, usize),
    Row(usize, usize, bool),
    Select(usize, usize),
    Copy(usize, bool),
    Command(usize, SharedString),
    Shortcut(usize, i32, bool),
    Navigate(usize),
    Close(usize),
    PreferenceEdit(i32, SharedString),
    PreferenceCommit(i32),
    Preference(SharedString),
    CheckUpdate,
    #[cfg(target_os = "macos")]
    DeleteHistory(usize, i64),
    Device(i32),
    Sync(SharedString),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hotkey {
    modifiers: u32,
    key: u32,
}

impl Hotkey {
    const ALT: u32 = 1;
    const CONTROL: u32 = 2;
    const SHIFT: u32 = 4;
    const SUPER: u32 = 8;
}

fn parse_hotkey(text: &str) -> io::Result<Hotkey> {
    let invalid = || io::Error::other("请使用修饰键加字母、数字或 F1–F11");
    let mut parts = text.split('+').map(str::trim).peekable();
    let mut modifiers = 0;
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
            return (modifiers != 0)
                .then_some(Hotkey { modifiers, key })
                .ok_or_else(invalid);
        }
        let modifier = match part.as_str() {
            "ALT" | "OPTION" | "⌥" => Hotkey::ALT,
            "CTRL" | "CONTROL" | "⌃" => Hotkey::CONTROL,
            "SHIFT" | "⇧" => Hotkey::SHIFT,
            "WIN" | "CMD" | "COMMAND" | "⌘" => Hotkey::SUPER,
            _ => return Err(invalid()),
        };
        if modifiers & modifier != 0 {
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
    CopyLatest(u32, Operation),
    CopyPairingCode {
        code: String,
        available: Arc<AtomicBool>,
        clipboard_sequence: u32,
        reply: Sender<Result<(), String>>,
    },
    Search {
        pane: usize,
        generation: u64,
        keyword: String,
    },
    Write {
        ticket: u64,
        target: WriteTarget,
        activity: Operation,
    },
    Manage(HistoryAction, Operation),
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

#[derive(Debug)]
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
        } => write_latest(path, sequence, || {
            !cancelled.load(Ordering::Acquire) && clipboard::sequence() == clipboard_sequence
        }),
    }
}

fn write_latest(
    path: &Path,
    sequence: u64,
    permitted: impl Fn() -> bool,
) -> Result<u32, WriteError> {
    if !permitted() {
        return Err(WriteError::Superseded);
    }
    let entry = History::latest_entry(path)?.ok_or(WriteError::Empty)?;
    let source = History::read_local_source(path)?;
    clipboard::writeback_if(&entry.content, &source, sequence, permitted)?
        .ok_or(WriteError::Superseded)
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
            Work::CopyLatest(clipboard_sequence, _activity) => {
                sequence = sequence.wrapping_add(1);
                match write_latest(path, sequence, || {
                    clipboard::sequence() == clipboard_sequence
                }) {
                    Ok(_) => tracing::info!("copied latest history entry from status icon"),
                    Err(error) => {
                        tracing::debug!(?error, "status icon copy did not write to the clipboard")
                    }
                }
                continue;
            }
            Work::CopyPairingCode {
                code,
                available,
                clipboard_sequence,
                reply,
            } => {
                let result = History::read_local_source(path).and_then(|source| {
                    let content = rookieclip_core::model::ClipboardContent::plain(code);
                    clipboard::writeback_if(&content, &source, 0, || {
                        available.load(Ordering::Acquire)
                            && clipboard::sequence() == clipboard_sequence
                    })
                });
                let result = match result {
                    Ok(Some(_)) => Ok(()),
                    Ok(None) => Err("未复制配对码。请确认配对仍在进行后重试。".into()),
                    Err(error) => {
                        tracing::debug!(%error, "could not copy pairing code");
                        Err("复制失败，请重试或手动输入配对码".into())
                    }
                };
                let _ = reply.send(result);
                continue;
            }
            Work::Manage(action, _activity) => Event::Managed(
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
            Work::Write {
                ticket,
                target,
                activity: _activity,
            } => {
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

    fn connect(&self, pane: usize, actions: &Sender<UiAction>) {
        let ui = self.view.ui();
        let tx = actions.clone();
        ui.on_search(move |text| {
            let _ = tx.send(UiAction::Search(pane, text));
        });
        let tx = actions.clone();
        ui.on_category(move |filter| {
            let _ = tx.send(UiAction::Category(pane, filter as usize));
        });
        let tx = actions.clone();
        ui.on_row_click(move |row| {
            let _ = tx.send(UiAction::Row(pane, row as usize, false));
        });
        let tx = actions.clone();
        ui.on_double_click(move |row| {
            let _ = tx.send(UiAction::Row(pane, row as usize, true));
        });
        let tx = actions.clone();
        ui.on_select(move |row| {
            let _ = tx.send(UiAction::Select(pane, row as usize));
        });
        let tx = actions.clone();
        ui.on_copy(move |paste| {
            let _ = tx.send(UiAction::Copy(pane, paste));
        });
        let tx = actions.clone();
        ui.on_command(move |name| {
            let _ = tx.send(UiAction::Command(pane, name));
        });
        let tx = actions.clone();

        ui.on_shortcut(move |key, control| {
            !platform::composing() && tx.send(UiAction::Shortcut(pane, key, control)).is_ok()
        });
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
        let at_top = self.view.at_top();
        let position = |id| rows.iter().position(|entry| entry.id == id);
        let top = if at_top {
            0
        } else {
            self.rows
                .get(previous_top)
                .and_then(|entry| position(entry.id))
                .unwrap_or_else(|| previous_top.min(rows.len().saturating_sub(1)))
        };
        let follow = at_top
            && self.rows.first().map(|row| (row.id, row.created_at))
                != rows.first().map(|row| (row.id, row.created_at));
        let next = if follow {
            0
        } else {
            selected.and_then(position).unwrap_or(top)
        };
        self.view.set_rows(&rows, next, top);
        self.rows = rows;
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
    leave_panel_open: bool,
    next: Instant,
    until: Instant,
    retries: u8,
    #[cfg(target_os = "macos")]
    host_reply: Option<Receiver<focus::PasteResult>>,
}

struct Desktop {
    actions: Receiver<UiAction>,
    #[cfg(target_os = "macos")]
    action_sender: Sender<UiAction>,
    manager: ManagerWindow,
    panes: [Pane; 2],
    shell: workspace::Shell,
    settings: settings::Page,
    preferences: prefs::Page,
    instance_guard: Instance,
    last_instance_check: Instant,
    #[cfg(windows)]
    quick_frame: platform::WindowHandle,
    #[cfg(target_os = "macos")]
    quick_needs_position: bool,
    quick_requested: Option<QuickOpen>,
    quick_size: (i32, i32),
    shared: SharedPreferences,
    applied: Preferences,

    override_hotkey: bool,
    registered_hotkey: Option<String>,
    jobs: SyncSender<Work>,
    events: Receiver<Event>,
    #[cfg(windows)]
    file_jobs: SyncSender<(Key, Option<assets::Stamp>)>,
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
    pending_delete: Option<(usize, i64)>,
    serial: u64,
    hotkey_ready: bool,
    hotkey_note: String,
    #[cfg(windows)]
    resident_dark: bool,
    update_activity: Activity,
    capture_ready: Arc<AtomicBool>,
    exit_requested: bool,
    check_update: bool,
}

impl Desktop {
    #[cfg(windows)]
    fn publish_resident_state(&mut self) {
        use rookieclip_daemon::resident;
        let mut state = 0;
        if self.applied.start_on_login {
            state |= resident::LOGIN;
        }
        if self.applied.private_mode {
            state |= resident::PRIVATE_MODE;
        }
        if self.resident_dark {
            state |= resident::DARK;
        }
        if self.preferences.private_available() {
            state |= resident::PRIVATE_READY;
        }
        if self.preferences.startup_available() {
            state |= resident::LOGIN_READY;
        }
        self.shell.publish(state);
    }

    fn update_blocker(&self) -> Option<&'static std::ffi::CStr> {
        if self.exit_requested {
            Some(c"exit")
        } else if !self.capture_ready.load(Ordering::Acquire) {
            Some(c"capture startup")
        } else if self.panes[HISTORY].view.blocks_update() {
            Some(c"manager window")
        } else if self.panes[QUICK].view.blocks_update() {
            Some(c"quick panel")
        } else if self.selecting.is_some()
            || self.restoring.is_some()
            || self.quick_requested.is_some()
        {
            Some(c"clipboard selection")
        } else if self.pending_delete.is_some() || !self.preferences.update_idle() {
            Some(c"pending edits")
        } else if !self.settings.update_idle() {
            Some(c"sync or pairing")
        } else {
            None
        }
    }

    fn platform_event(&mut self, event: workspace::Event) {
        match event {
            workspace::Event::Hotkey => self.open_quick(QuickOpen::Toggle),
            #[cfg(windows)]
            workspace::Event::Recreate => self.shell.recreate_tray(),
            #[cfg(windows)]
            workspace::Event::HostedAction(action) => {
                use rookieclip_daemon::resident;
                match action {
                    resident::HOTKEY => self.open_quick(QuickOpen::Toggle),
                    resident::QUICK => self.open_quick(QuickOpen::Show),
                    resident::TRAY_OPEN => self.tray_click(),
                    resident::HISTORY => self.open_history(),
                    resident::SETTINGS => self.tray_command(workspace::TrayCommand::Settings),
                    resident::STARTUP => self.tray_command(workspace::TrayCommand::Startup),
                    resident::PRIVATE => self.tray_command(workspace::TrayCommand::Private),
                    resident::QUIT => self.tray_command(workspace::TrayCommand::Exit),
                    _ => {}
                }
            }
            workspace::Event::QuickSize => {
                if let Some(size) = platform::quick_size(self.panes[QUICK].view.handle()) {
                    if size.0 > 0 && size.1 > 0 && size != self.quick_size {
                        self.quick_size = size;
                        self.preferences.remember_quick_size(size);
                    }
                }
            }
            #[cfg(windows)]
            workspace::Event::Tray(value) => match self.shell.tray_event(value) {
                Some(workspace::TrayEvent::Open) => self.tray_click(),
                Some(workspace::TrayEvent::Menu) => {
                    let startup = self.shared.read().unwrap().start_on_login;
                    if let Some(command) = self.shell.tray_menu(
                        startup,
                        self.preferences.startup_available(),
                        self.preferences.private_available(),
                    ) {
                        self.tray_command(command);
                    }
                }
                None => {}
            },
            #[cfg(target_os = "macos")]
            workspace::Event::TrayOpen => self.tray_click(),
            #[cfg(target_os = "macos")]
            workspace::Event::QuickDismiss => self.dismiss(),
            #[cfg(target_os = "macos")]
            workspace::Event::Command(command) => self.tray_command(command),
            #[cfg(target_os = "macos")]
            workspace::Event::Reopen if self.panes[HISTORY].view.visible() => {
                self.panes[HISTORY].view.show(true);
            }
            #[cfg(target_os = "macos")]
            workspace::Event::Reopen => self.open_quick(QuickOpen::Show),
            workspace::Event::AppearanceChanged => {
                #[cfg(windows)]
                self.shell.refresh_tray_appearance();
                let reduce_motion = platform::reduce_motion();
                for pane in &self.panes {
                    pane.view.set_reduce_motion(reduce_motion);
                }
                if self.applied.appearance == rookieclip_core::config::Appearance::System {
                    let dark = platform::effective_dark();
                    #[cfg(windows)]
                    {
                        self.resident_dark = dark;
                    }
                    for pane in &self.panes {
                        pane.view.set_dark(dark);
                    }
                }
            }
            workspace::Event::Exit => self.quit(),
        }
    }

    fn tray_command(&mut self, command: workspace::TrayCommand) {
        match command {
            workspace::TrayCommand::Settings => self.open_manager(2),
            workspace::TrayCommand::Startup => {
                let enabled = self.shared.read().unwrap().start_on_login;
                self.preferences.set_startup_from_tray(!enabled);
            }
            workspace::TrayCommand::Private => self.preferences.toggle_private(),
            workspace::TrayCommand::Exit => self.quit(),
        }
    }

    fn quit(&mut self) {
        while let Ok(event) = self.actions.try_recv() {
            if matches!(
                event,
                UiAction::PreferenceEdit(..)
                    | UiAction::PreferenceCommit(_)
                    | UiAction::Preference(_)
            ) {
                self.action(event);
            }
        }
        self.exit_requested = true;
        #[cfg(target_os = "macos")]
        unsafe {
            macos::rc_resident_stop()
        };
        #[cfg(windows)]
        rookieclip_daemon::resident::request_exit();
        let _ = slint::quit_event_loop();
    }

    fn action(&mut self, event: UiAction) {
        match event {
            UiAction::Search(pane, text) => self.search_changed(pane, &text),
            UiAction::Category(pane, filter) => self.category(pane, filter),
            UiAction::Select(pane, row) => self.panes[pane].view.select(row),
            UiAction::Row(pane, row, double) => {
                self.panes[pane].view.select(row);
                let (copy_on_click, paste_on_click) = if pane == QUICK {
                    let preferences = self.shared.read().unwrap();
                    (
                        preferences.quick_click_to_copy,
                        preferences.quick_click_to_paste,
                    )
                } else {
                    (false, false)
                };
                let act_on_click = copy_on_click || paste_on_click;
                if double && !act_on_click {
                    self.select(pane, pane == QUICK);
                } else if !double && act_on_click && self.panes[QUICK].view.visible() {
                    if self
                        .selecting
                        .as_ref()
                        .is_some_and(|work| work.auto_copy.is_some())
                    {
                        self.selecting = None;
                    }
                    self.select(pane, paste_on_click);
                }
            }
            UiAction::Copy(pane, paste) => self.select(pane, paste),
            UiAction::Command(pane, name) => self.command(pane, &name),
            UiAction::Shortcut(pane, key, control) => self.shortcut(pane, key, control),
            UiAction::Navigate(section) => self.open_section(section),
            UiAction::Close(HISTORY) => {
                self.preferences.close();
                self.panes[HISTORY].view.hide();
            }
            UiAction::Close(_) => self.dismiss(),
            UiAction::PreferenceEdit(id, value) => self.preferences.edit(id, value),
            UiAction::PreferenceCommit(id) => self.preferences.commit(id),
            UiAction::Preference(name) => self.preferences.action(&name),
            UiAction::CheckUpdate => self.check_update = true,
            #[cfg(target_os = "macos")]
            UiAction::DeleteHistory(pane, id) => self.manage(pane, HistoryAction::Delete(id)),
            UiAction::Device(index) => self.settings.select(index),
            UiAction::Sync(name) => self.settings.action(&name, &self.jobs),
        }
    }

    fn open_history(&mut self) {
        Self::result_status(&self.panes[HISTORY], HISTORY, &self.hotkey_note);
        self.open_manager(0);
    }

    fn open_manager(&mut self, section: usize) {
        self.quick_requested = None;
        self.restoring = None;
        self.target = None;
        self.dismiss();
        self.open_section(section);
        #[cfg(windows)]
        let target = Target::foreground();
        let view = &self.panes[HISTORY].view;
        view.show(true);
        #[cfg(windows)]
        focus::activate_panel(view.handle(), target);
    }

    fn open_section(&mut self, section: usize) {
        self.manager.set_section(section as i32);
        self.preferences.open(section);
        if section == 1 {
            self.settings.open();
        }
    }

    fn tray_click(&mut self) {
        let action = self.shared.read().unwrap().tray_click_action;
        match action {
            TrayClickAction::QuickPanel => self.toggle_tray_panel(),
            TrayClickAction::History => self.open_history(),
            TrayClickAction::TogglePrivate => self.preferences.toggle_private(),
            TrayClickAction::CopyLatest => {
                let sent = self.update_activity.begin().is_some_and(|activity| {
                    self.jobs
                        .try_send(Work::CopyLatest(clipboard::sequence(), activity))
                        .is_ok()
                });
                if !sent {
                    tracing::debug!("history worker unavailable for status icon copy");
                }
            }
        }
    }

    fn toggle_tray_panel(&mut self) {
        if self.panes[QUICK].view.visible() {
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

    fn open_quick(&mut self, open: QuickOpen) {
        let toggle = open == QuickOpen::Toggle;
        if toggle && self.applied.close_visible_quick_on_hotkey && self.panes[QUICK].view.visible()
        {
            self.quick_requested = None;
            self.restoring = None;
            self.dismiss();
            return;
        }
        if self.selecting.is_some() || self.restoring.is_some() {
            if !toggle {
                self.quick_requested = Some(open);
            }
            return;
        }
        self.quick_requested = None;
        let current = Target::foreground();
        let quick = self.panes[QUICK].view.handle();
        if self.panes[QUICK].view.visible() {
            if toggle && current.is_some_and(|target| target.is_window(quick)) {
                self.dismiss();
            } else {
                let view = &self.panes[QUICK].view;
                view.show(true);
                #[cfg(windows)]
                focus::activate_panel(quick, current);
            }
            return;
        }
        let clipboard_sequence = (open == QuickOpen::CopyLatest).then(clipboard::sequence);
        self.target = self.paste_target(current);
        let pane = &mut self.panes[QUICK];
        pane.generation = pane.generation.wrapping_add(1);
        pane.pending_search = None;
        pane.keyword.clear();
        pane.filter = 0;
        pane.view.filter(0);
        pane.view.ui().set_keyword("".into());
        pane.render(copy_previews(&self.recent, QUICK, pane.filter));
        pane.view.latest();
        pane.view.status(platform::QUICK_HINT);
        #[cfg(windows)]
        platform::position_quick(pane.view.window(), self.quick_size);
        pane.view.show(true);
        #[cfg(windows)]
        let hwnd = pane.view.handle();
        #[cfg(windows)]
        if hwnd != self.quick_frame {
            match self.shell.configure_quick(hwnd) {
                Ok(()) => self.quick_frame = hwnd,
                Err(error) => tracing::warn!(%error, "could not configure quick panel resize"),
            }
        }
        #[cfg(target_os = "macos")]
        {
            self.quick_needs_position = true;
            self.place_quick_when_ready();
        }
        #[cfg(windows)]
        focus::activate_panel(hwnd, current);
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
        self.handoff_panel(None, false);
        if self
            .selecting
            .as_ref()
            .is_some_and(|selection| selection.pane == QUICK)
        {
            self.selecting = None;
        }
    }

    fn paste_target(&self, target: Option<Target>) -> Option<Target> {
        target.filter(|target| {
            !target.is_window(self.panes[HISTORY].view.handle())
                && !target.is_window(self.panes[QUICK].view.handle())
                && !self.shell.owns_target(*target)
        })
    }

    fn command(&mut self, index: usize, name: &str) {
        match name {
            "latest" => {
                self.panes[index].view.latest();
            }
            "close" => self.dismiss(),
            "settings" => self.open_manager(2),
            "history" => self.open_history(),
            "copy" => self.select(index, false),
            "topmost" => {
                let view = &self.panes[HISTORY].view;
                let enabled = !view.ui().get_pinned();
                if platform::topmost(view.handle(), enabled) {
                    view.ui().set_pinned(enabled);
                }
            }
            "cancel-delete" | "confirm-delete" => {
                if let Some((pane, id)) = self.pending_delete.take() {
                    self.panes[pane].view.ui().set_confirm_delete(false);
                    if name == "confirm-delete" {
                        self.manage(pane, HistoryAction::Delete(id));
                    }
                }
            }
            "pin" | "favorite" | "delete" => {
                let pane = &self.panes[index];
                let Some(id) = pane
                    .view
                    .selection()
                    .and_then(|row| pane.rows.get(row))
                    .map(|row| row.id)
                else {
                    return;
                };
                match name {
                    "pin" => self.manage(index, HistoryAction::TogglePin(id)),
                    "favorite" => self.manage(index, HistoryAction::ToggleFavorite(id)),
                    _ => {
                        #[cfg(target_os = "macos")]
                        {
                            let send = self.action_sender.clone();
                            if platform::confirm(
                                pane.view.window(),
                                "删除这条剪贴板记录？",
                                "",
                                "删除记录",
                                move |accepted| {
                                    if accepted {
                                        let _ = send.send(UiAction::DeleteHistory(index, id));
                                    }
                                },
                            ) {
                                if let Some((pane, _)) = self.pending_delete.take() {
                                    self.panes[pane].view.ui().set_confirm_delete(false);
                                }
                                return;
                            }
                        }
                        if let Some((pane, _)) = self.pending_delete.replace((index, id)) {
                            self.panes[pane].view.ui().set_confirm_delete(false);
                        }
                        pane.view.ui().set_confirm_delete(true);
                    }
                }
            }
            _ => {}
        }
    }

    fn manage(&self, pane: usize, action: HistoryAction) {
        let sent = self
            .update_activity
            .begin()
            .is_some_and(|activity| self.jobs.try_send(Work::Manage(action, activity)).is_ok());
        if !sent {
            self.panes[pane].view.status("历史正在处理，请稍后重试");
        }
    }

    fn category(&mut self, index: usize, filter: usize) {
        let pane = &mut self.panes[index];
        pane.filter = filter;
        pane.view.filter(filter);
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

    fn search_changed(&mut self, index: usize, keyword: &str) {
        let pane = &mut self.panes[index];
        let keyword = keyword.trim().to_owned();
        if pane.keyword == keyword {
            return;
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

    fn shortcut(&mut self, pane: usize, key: i32, control: bool) {
        match key {
            0 if pane == QUICK => self.dismiss(),
            1 => {
                let keyword = self.panes[pane].view.ui().get_keyword();
                self.search_changed(pane, &keyword);
                self.select(pane, pane == QUICK && !control);
            }
            2..=5 => {
                let pane = &self.panes[pane];
                if pane.rows.is_empty() {
                    return;
                }
                let old = pane.view.selection().unwrap_or(0);
                let next = match key {
                    2 => old.saturating_sub(1),
                    3 => old + 1,
                    4 => old.saturating_sub(pane.view.page_size()),
                    _ => old + pane.view.page_size(),
                };
                pane.view.select(next.min(pane.rows.len() - 1));
            }
            _ => {}
        }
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
        let sent = self.update_activity.begin().is_some_and(|activity| {
            self.jobs
                .try_send(Work::Write {
                    ticket,
                    target,
                    activity,
                })
                .is_ok()
        });
        if sent {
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
        while let Ok(event) = self.shell.events.try_recv() {
            self.platform_event(event);
            if self.exit_requested {
                return;
            }
        }
        while let Ok(event) = self.actions.try_recv() {
            self.action(event);
        }
        while let Ok(event) = self.events.try_recv() {
            self.event(event);
        }
        #[cfg(target_os = "macos")]
        {
            self.place_quick_when_ready();
            for pane in &self.panes {
                pane.view.finish_show();
            }
            self.shell.update_tray_menu(
                self.shared.read().unwrap().start_on_login,
                self.preferences.startup_available(),
                self.preferences.private_available(),
            );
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
        self.settings
            .tick(self.manager.get_section() == 1 && self.panes[HISTORY].view.visible());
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
            // A panel left open after a paste can be used again from a different app.
            let quick = &self.panes[QUICK].view;
            if !self.applied.close_quick_after_paste
                && quick.visible()
                && !platform::is_active(quick.handle())
            {
                self.target = self.paste_target(Target::foreground());
            }
            if let Some(open) = self.quick_requested.take() {
                self.open_quick(open);
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn place_quick_when_ready(&mut self) {
        let view = &self.panes[QUICK].view;
        if !view.visible() {
            self.quick_needs_position = false;
        }
        if !self.quick_needs_position {
            return;
        }
        let Ok(handle) = platform::handle(view.window()) else {
            return;
        };
        self.quick_needs_position = false;
        match self.shell.configure_quick(handle) {
            Ok(native_toolbar) => view.set_native_quick_toolbar(native_toolbar),
            Err(error) => tracing::warn!(%error, "could not configure quick panel resize"),
        }
        platform::position_quick(view.window(), self.quick_size);
    }

    fn apply_preferences(&mut self) {
        let current = self.shared.read().unwrap().clone();
        if self.applied.private_mode != current.private_mode {
            self.shell.set_private_mode(current.private_mode);
        }
        if self.applied.appearance != current.appearance
            || self.applied.accent_rgb != current.accent_rgb
            || self.applied.ui_scale_percent != current.ui_scale_percent
        {
            let dark = platform::apply_appearance(current.appearance);
            #[cfg(windows)]
            {
                self.resident_dark = dark;
            }
            for pane in &self.panes {
                pane.view.appearance(&current, dark);
            }
        }
        let view = &self.panes[HISTORY].view;
        if self.applied.always_on_top != current.always_on_top {
            view.ui().set_pinned(current.always_on_top);
        }
        if !self.override_hotkey && self.applied.hotkey != current.hotkey {
            self.shell.clear_hotkey();
            let desired = platform::display_hotkey(&current.hotkey);
            let register = |shell: &mut workspace::Shell, text: &str| {
                parse_hotkey(text).is_ok_and(|key| shell.register_hotkey(key))
            };
            self.hotkey_ready = if register(&mut self.shell, &current.hotkey) {
                self.registered_hotkey = Some(current.hotkey.clone());
                self.hotkey_note = desired;
                true
            } else if let Some(old) = self
                .registered_hotkey
                .as_ref()
                .filter(|old| register(&mut self.shell, old))
            {
                self.hotkey_note = format!(
                    "{desired} 被占用 · 仍使用 {}",
                    platform::display_hotkey(old)
                );
                true
            } else {
                self.registered_hotkey = None;
                self.hotkey_note = format!("{desired} 已被占用");
                false
            };
        }
        self.applied = current;
    }

    fn update_visuals(&mut self, now: Instant) {
        let mut changed = HashSet::new();
        while let Ok((key, visual)) = self.image_events.try_recv() {
            self.images_pending.remove(&key);
            changed.insert(key.clone());
            self.visuals.borrow_mut().insert(key, visual);
        }
        if now.duration_since(self.last_repaint) >= Duration::from_secs(30) {
            for pane in &self.panes {
                pane.view.redraw_rows(None);
            }
            self.last_repaint = now;
        } else if !changed.is_empty() {
            for pane in &self.panes {
                pane.view.redraw_rows(Some(&changed));
            }
        }
        let cache = self.visuals.borrow();
        let mut request = |key: Key| {
            if self.images_pending.contains(&key) {
                return;
            }
            let queued = match &key {
                #[cfg(windows)]
                Key::File { .. } => assets::request_file(&key, cache.get(&key), &self.file_jobs),
                _ => cache.get(&key).is_none() && self.image_jobs.try_send(key.clone()).is_ok(),
            };
            if queued {
                self.images_pending.insert(key);
            }
        };
        for pane in &self.panes {
            let detail = pane
                .view
                .selection()
                .and_then(|index| pane.rows.get(index))
                .filter(|_| pane.view.has_detail())
                .and_then(|row| Key::preview(row, true));
            pane.view.detail(detail.as_ref());
            if let Some(key) = detail {
                request(key);
            }
            for row in &pane.rows[pane.view.visible_rows(pane.rows.len())] {
                if let ClipOrigin::App(path) = &row.origin {
                    request(Key::Application(path.clone()));
                }
                if let Some(key) = Key::preview(row, false) {
                    request(key);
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
                    } else if pane.view.visible_history() {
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
            platform::QUICK_HINT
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
        let leave_open = selection.paste && !self.applied.close_quick_after_paste;
        self.handoff_panel(selection.paste.then_some(clipboard_sequence), leave_open);
    }

    fn handoff_panel(&mut self, clipboard_sequence: Option<u32>, leave_panel_open: bool) {
        let quick = self.panes[QUICK].view.handle();
        let was_active = platform::is_active(quick);
        let target = self.target.take().filter(|_| was_active);
        // Hand off activation while the panel still owns it. Hiding first can
        // hand the foreground lock to an unrelated window in the Z order.
        if let Some(target) = target {
            target.restore();
        }
        if !leave_panel_open {
            self.panes[QUICK].view.hide();
        }
        if let Some(target) = target {
            if clipboard_sequence.is_some() || !target.ready() {
                let now = Instant::now();
                self.restoring = Some(Restore {
                    target,
                    clipboard_sequence,
                    leave_panel_open,
                    next: now,
                    // Remote keyboards can release Return/Option after focus changes.
                    // Never synthesize a paste until both keys and target are safe.
                    until: now
                        + Duration::from_millis(if cfg!(target_os = "macos") {
                            1800
                        } else {
                            1000
                        }),
                    retries: 0,
                    #[cfg(target_os = "macos")]
                    host_reply: None,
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
        #[cfg(target_os = "macos")]
        if let Some(reply) = &pending.host_reply {
            let pasted = match reply.try_recv() {
                Ok(focus::PasteResult::Sent) => true,
                Ok(focus::PasteResult::NeedsAccess) => {
                    self.restoring = None;
                    let panel = &self.panes[QUICK].view;
                    panel.status("请允许粘贴助手使用辅助功能，几秒后再试");
                    panel.show(false);
                    return;
                }
                Err(mpsc::TryRecvError::Empty) if now < pending.until => return,
                Ok(focus::PasteResult::Failed) | Err(_) => false,
            };
            let leave_open = pending.leave_panel_open;
            self.restoring = None;
            self.finish_automatic_paste(pasted, leave_open);
            return;
        }
        let automatic_paste = pending.clipboard_sequence.is_some();
        if pending
            .clipboard_sequence
            .is_some_and(|written| clipboard::sequence() != written)
        {
            self.restoring = None;
            let pane = &self.panes[QUICK].view;
            pane.status("剪贴板内容已变化，请重新选择");
            pane.show(false);
        } else if pending.target.ready() && (!automatic_paste || focus::keys_released()) {
            let target = pending.target;
            let leave_open = pending.leave_panel_open;
            #[cfg(target_os = "macos")]
            if let Some(sequence) = pending
                .clipboard_sequence
                .filter(|_| focus::uses_paste_host())
            {
                if let Some(reply) = focus::submit_paste(target, sequence) {
                    pending.host_reply = Some(reply);
                    pending.until = now + Duration::from_millis(650);
                } else {
                    self.restoring = None;
                    self.manual_paste();
                }
                return;
            }
            self.restoring = None;
            if automatic_paste {
                self.finish_automatic_paste(focus::paste(target), leave_open);
            }
        } else if now >= pending.until
            || (!pending.target.ready() && pending.retries >= 3 && now >= pending.next)
        {
            self.restoring = None;
            if automatic_paste {
                self.manual_paste();
            }
        } else if !pending.target.ready() && now >= pending.next {
            if focus::different_foreground(
                pending.target,
                self.panes[QUICK].view.handle(),
                self.panes[HISTORY].view.handle(),
            ) {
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

    fn finish_automatic_paste(&self, pasted: bool, leave_open: bool) {
        if pasted {
            tracing::info!("restored original focus and submitted paste");
            if leave_open {
                self.panes[QUICK].view.status("已粘贴到原窗口");
            }
        } else {
            self.manual_paste();
        }
    }

    fn manual_paste(&self) {
        tracing::info!("clipboard written; automatic paste could not be confirmed");
        let panel = &self.panes[QUICK].view;
        panel.status(platform::MANUAL_PASTE);
        panel.show(false);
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
            2 => entry.image.is_some() || Key::preview(entry, false).is_some(),
            3 => entry.file_count.is_some(),
            4 => view::is_link(entry),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_hotkey_accepts_the_default_and_a_temporary_alternative() -> io::Result<()> {
        assert_eq!(
            parse_hotkey("Alt+V")?,
            Hotkey {
                modifiers: Hotkey::ALT,
                key: u32::from(b'V')
            }
        );
        assert_eq!(
            parse_hotkey("Alt+Shift+V")?,
            Hotkey {
                modifiers: Hotkey::ALT | Hotkey::SHIFT,
                key: u32::from(b'V')
            }
        );
        assert_eq!(parse_hotkey("Option+V")?, parse_hotkey("Alt+V")?);
        assert_eq!(parse_hotkey("⌥+⇧+V")?, parse_hotkey("Alt+Shift+V")?);
        assert!(parse_hotkey("V").is_err());
        assert!(parse_hotkey("Alt+Alt+V").is_err());
        Ok(())
    }
}
