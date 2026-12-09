//! Slint preference model and serialized persistence jobs.

use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use rookieclip_core::config::{
    Appearance as ColorMode, Preferences, DEFAULT_UI_SCALE, MIB, UI_SCALE_OPTIONS,
};
use rookieclip_core::storage::{History, HistoryAction, Usage};
use slint::{ComponentHandle, Model, SharedString, VecModel};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, SW_SHOWNORMAL};

use super::{platform, ManagerWindow, PreferencesUi, SettingRow};
use crate::SharedPreferences;

const GENERAL: usize = 2;
const STORAGE: usize = 3;
const PRIVACY: usize = 4;
const ABOUT: usize = 5;

#[repr(usize)]
#[derive(Clone, Copy)]
enum Field {
    Login,
    Hidden,
    CopyLatest,
    QuickClick,
    UiScale,
    Top,
    Hotkey,
    Appearance,
    Accent,
    Days,
    Count,
    Space,
    SaveImages,
    ImageSize,
    SaveFiles,
    HistoryFileSize,
    SyncImages,
    SyncFiles,
    FileTransfer,
    Mask,
    Local,
    Managers,
    Apps,
    Duplicates,
    Short,
    Private,
}
use Field::*;

#[derive(Clone, Copy)]
enum Input {
    Check,
    Number,
    Text,
    Appearance,
    Accent,
    Scale,
    Apps,
}

struct Spec(Field, usize, &'static str, &'static str, Input);

const SPECS: &[Spec] = &[
    Spec(
        Login,
        GENERAL,
        "登录时启动",
        "随 Windows 登录启动 RookieClip",
        Input::Check,
    ),
    Spec(
        Hidden,
        GENERAL,
        "登录启动时仅显示托盘",
        "双击托盘图标打开历史",
        Input::Check,
    ),
    Spec(
        CopyLatest,
        GENERAL,
        "从托盘打开时复制最新记录",
        "将最新历史复制到本机剪贴板",
        Input::Check,
    ),
    Spec(
        QuickClick,
        GENERAL,
        "单击条目后复制并收起",
        "在快捷面板里单击条目，复制成功后收起面板",
        Input::Check,
    ),
    Spec(
        UiScale,
        GENERAL,
        "界面缩放",
        "应用于快捷面板、历史和设置",
        Input::Scale,
    ),
    Spec(
        Top,
        GENERAL,
        "历史窗口默认置顶",
        "也可以用历史页右上角的按钮临时切换",
        Input::Check,
    ),
    Spec(
        Hotkey,
        GENERAL,
        "快捷面板热键",
        "例如 Alt+Shift+V",
        Input::Text,
    ),
    Spec(
        Appearance,
        GENERAL,
        "主题",
        "设置 RookieClip 窗口的明暗",
        Input::Appearance,
    ),
    Spec(
        Accent,
        GENERAL,
        "强调色",
        "用于选中条目和主要操作",
        Input::Accent,
    ),
    Spec(
        Days,
        STORAGE,
        "最大保留天数",
        "超期的未置顶记录会自动清理",
        Input::Number,
    ),
    Spec(
        Count,
        STORAGE,
        "最大保留条数",
        "范围 1–50000 条",
        Input::Number,
    ),
    Spec(
        Space,
        STORAGE,
        "历史空间上限（MiB）",
        "按内容占用清理，压缩数据库可回收空闲页",
        Input::Number,
    ),
    Spec(
        SaveImages,
        STORAGE,
        "保存图片",
        "将复制的图片加入历史",
        Input::Check,
    ),
    Spec(
        ImageSize,
        STORAGE,
        "图片大小上限（MiB）",
        "保存和同步各按此限制，范围 1–20",
        Input::Number,
    ),
    Spec(
        SaveFiles,
        STORAGE,
        "保存文件路径",
        "将文件和文件夹加入历史",
        Input::Check,
    ),
    Spec(
        HistoryFileSize,
        STORAGE,
        "单个文件记录上限（MiB）",
        "检查直接选中的文件，文件夹仍以路径记录",
        Input::Number,
    ),
    Spec(
        SyncImages,
        STORAGE,
        "同步图片",
        "允许向已配对设备收发图片",
        Input::Check,
    ),
    Spec(
        SyncFiles,
        STORAGE,
        "同步文件",
        "允许向已配对设备收发文件和文件夹",
        Input::Check,
    ),
    Spec(
        FileTransfer,
        STORAGE,
        "单次文件同步上限（MiB）",
        "双向生效，按文件与文件夹合计，范围 1–2048",
        Input::Number,
    ),
    Spec(
        Mask,
        PRIVACY,
        "在历史中遮掩敏感文本",
        "检测常见密钥格式、带标签的密码和卡号",
        Input::Check,
    ),
    Spec(
        Local,
        PRIVACY,
        "敏感文本仅限本机",
        "跳过检测到的敏感文本，不向其他设备发送",
        Input::Check,
    ),
    Spec(
        Managers,
        PRIVACY,
        "忽略密码管理器",
        "按可识别的进程名称排除常用密码管理器",
        Input::Check,
    ),
    Spec(
        Apps,
        PRIVACY,
        "忽略应用",
        "填写进程文件名，以逗号分隔，例如 example.exe",
        Input::Apps,
    ),
    Spec(
        Duplicates,
        PRIVACY,
        "忽略连续重复",
        "连续复制相同内容时，跳过后续采集与发送",
        Input::Check,
    ),
    Spec(
        Short,
        PRIVACY,
        "文本最少字符数",
        "0 表示允许短文本",
        Input::Number,
    ),
    Spec(
        Private,
        PRIVACY,
        "隐身模式",
        "暂停新内容的保存、发送及接收写回",
        Input::Check,
    ),
];

const ACCENTS: [(&str, u32); 6] = [
    ("青绿", 0x0d6968),
    ("海蓝", 0x255eb0),
    ("蓝紫", 0x5d52ad),
    ("莓红", 0x9b365f),
    ("赤陶", 0xa34c28),
    ("岩灰", 0x4d5f72),
];

enum Job {
    Save(Box<Preferences>),
    QuickSize((i32, i32)),
    Startup(bool),
    Usage,
    History(HistoryAction),
    Quit,
}
enum Reply {
    Saved(Result<Box<Preferences>, String>),
    Startup(Result<bool, String>),
    Usage(Result<Usage, String>),
    History(Result<(), String>),
}

pub struct Page {
    ui: ManagerWindow,
    path: PathBuf,
    shared: SharedPreferences,
    rows: Rc<VecModel<SettingRow>>,
    section: usize,
    jobs: Sender<Job>,
    worker: Option<thread::JoinHandle<()>>,
    replies: Receiver<Reply>,
    stats_at: Option<Instant>,
    pending: bool,
    retention: Option<Preferences>,
}

impl Page {
    pub fn new(ui: ManagerWindow, path: PathBuf, shared: SharedPreferences) -> io::Result<Self> {
        let (jobs, job_rx) = mpsc::channel();
        let (reply_tx, replies) = mpsc::channel();
        let worker_path = path.clone();
        let live = shared.clone();
        let worker = thread::Builder::new()
            .name("preferences-ui".into())
            .spawn(move || worker(worker_path, live, job_rx, reply_tx))?;
        let rows = Rc::new(VecModel::default());
        let form = ui.global::<PreferencesUi>();
        form.set_fields(rows.clone().into());
        form.set_version(env!("CARGO_PKG_VERSION").into());
        if let Some(folder) = path.parent() {
            form.set_data_path(folder.to_string_lossy().as_ref().into());
        }
        Ok(Self {
            ui,
            path,
            shared,
            rows,
            section: 0,
            jobs,
            worker: Some(worker),
            replies,
            stats_at: None,
            pending: false,
            retention: None,
        })
    }

    fn form(&self) -> PreferencesUi<'_> {
        self.ui.global::<PreferencesUi>()
    }

    pub fn open(&mut self, section: usize) {
        if self.section != section {
            self.section = section;
            self.retention = None;
            self.form().set_confirm_retention(false);
            self.form().set_status("".into());
            self.populate(&self.shared.read().unwrap());
            if section == STORAGE {
                self.stats_at = None;
            }
        }
    }

    pub fn edit(&mut self, id: i32, value: SharedString) {
        if self.pending {
            return;
        }
        for (index, mut row) in self.rows.iter().enumerate() {
            if row.id != id {
                continue;
            }
            row.choice = row
                .choices
                .iter()
                .position(|choice| choice == value)
                .unwrap_or(0) as i32;
            row.value = value;
            self.rows.set_row_data(index, row);
            return;
        }
    }

    pub fn action(&mut self, name: &str) {
        let job = match name {
            "save" if !self.pending => match self.draft() {
                Ok(preferences) => {
                    let old = self.shared.read().unwrap();
                    let trims = preferences.history_entries < old.history_entries
                        || preferences.history_mib < old.history_mib
                        || preferences.retention_days < old.retention_days;
                    drop(old);
                    if trims {
                        self.retention = Some(preferences);
                        self.form().set_confirm_retention(true);
                        return;
                    }
                    Job::Save(Box::new(preferences))
                }
                Err(error) => {
                    self.form().set_status(error.to_string().into());
                    return;
                }
            },
            "confirm-save" => {
                self.form().set_confirm_retention(false);
                let Some(pref) = self.retention.take() else {
                    return;
                };
                Job::Save(Box::new(pref))
            }
            "cancel-save" => {
                self.retention = None;
                self.form().set_confirm_retention(false);
                return;
            }
            "compact" => Job::History(HistoryAction::Compact),
            "clear" => Job::History(HistoryAction::Clear),
            "folder" if self.section == ABOUT => {
                if let Some(path) = self.path.parent() {
                    self.open_path(&path.to_string_lossy());
                }
                return;
            }
            "project" => return self.open_path(env!("CARGO_PKG_REPOSITORY")),
            _ => return,
        };
        self.submit(job);
    }

    pub fn startup_available(&self) -> bool {
        !self.pending
    }

    pub fn set_startup_from_tray(&mut self, enabled: bool) {
        self.submit(Job::Startup(enabled));
    }

    fn submit(&mut self, job: Job) {
        if !self.pending && self.jobs.send(job).is_ok() {
            self.pending = true;
            self.form().set_busy(true);
            self.form().set_status("正在处理…".into());
        }
    }

    fn open_path(&self, target: &str) {
        let path = platform::wide(target);
        let result = unsafe {
            ShellExecuteW(
                platform::hwnd(self.ui.window()).ok(),
                w!("open"),
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if result.0 as isize <= 32 {
            self.form().set_status("无法打开目标".into());
        }
    }

    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        while let Ok(reply) = self.replies.try_recv() {
            let status = match reply {
                Reply::Saved(result) => match result {
                    Ok(pref) => {
                        self.populate(&pref);
                        changed = true;
                        self.stats_at = None;
                        "已保存".into()
                    }
                    Err(error) => error,
                },
                Reply::Startup(result) => match result {
                    Ok(enabled) => {
                        if let Some(index) = self.rows.iter().position(|row| row.id == Login as i32)
                        {
                            let mut row = self.rows.row_data(index).unwrap();
                            row.value = enabled.to_string().into();
                            self.rows.set_row_data(index, row);
                        }
                        changed = true;
                        if enabled {
                            "已开启开机自启动"
                        } else {
                            "已关闭开机自启动"
                        }
                        .into()
                    }
                    Err(error) => error,
                },
                Reply::History(result) => {
                    changed |= result.is_ok();
                    self.stats_at = None;
                    result.err().unwrap_or_else(|| "已完成".into())
                }
                Reply::Usage(result) => {
                    self.update_usage(result);
                    continue;
                }
            };
            self.pending = false;
            self.form().set_busy(false);
            self.form().set_status(status.into());
        }
        if self.section == STORAGE
            && platform::hwnd(self.ui.window())
                .is_ok_and(|hwnd| unsafe { IsWindowVisible(hwnd) }.as_bool())
            && self
                .stats_at
                .is_none_or(|t| t.elapsed() > Duration::from_secs(4))
        {
            let _ = self.jobs.send(Job::Usage);
            self.stats_at = Some(Instant::now());
        }
        changed
    }

    fn update_usage(&self, result: Result<Usage, String>) {
        let form = self.form();
        let Ok(usage) = result else {
            form.set_content_value("无法读取储存用量".into());
            form.set_count_value("".into());
            form.set_physical_size(result.unwrap_err().into());
            form.set_content_fraction(0.0);
            form.set_count_fraction(0.0);
            return;
        };
        let pref = self.shared.read().unwrap();
        let mib = |bytes| bytes as f64 / MIB as f64;
        let (space, ratio, limited) =
            usage_label(mib(usage.history_bytes), pref.history_mib, "MiB", 1);
        let (count, count_ratio, count_limited) =
            usage_label(usage.entries as f64, pref.history_entries, "条", 0);
        form.set_content_value(space.into());
        form.set_content_fraction(ratio);
        form.set_content_limited(limited);
        form.set_count_value(count.into());
        form.set_count_fraction(count_ratio);
        form.set_count_limited(count_limited);
        form.set_physical_size(
            format!(
                "SQLite  {:.2} MiB    WAL  {:.2} MiB",
                mib(usage.database_bytes.saturating_sub(usage.wal_bytes)),
                mib(usage.wal_bytes)
            )
            .into(),
        );
    }

    pub fn remember_quick_size(&self, size: (i32, i32)) {
        let _ = self.jobs.send(Job::QuickSize(size));
    }

    fn populate(&self, p: &Preferences) {
        let scales = || {
            UI_SCALE_OPTIONS
                .iter()
                .map(|value| format!("{value}%").into())
                .collect::<Vec<SharedString>>()
        };
        let value = |field| match field {
            Login => p.start_on_login.to_string(),
            Hidden => p.start_hidden.to_string(),
            CopyLatest => p.copy_latest_on_tray_open.to_string(),
            QuickClick => p.quick_click_to_copy.to_string(),
            Top => p.always_on_top.to_string(),
            SaveImages => p.save_images.to_string(),
            SaveFiles => p.save_files.to_string(),
            SyncImages => p.sync_images.to_string(),
            SyncFiles => p.sync_files.to_string(),
            Mask => p.hide_sensitive.to_string(),
            Local => p.keep_sensitive_local.to_string(),
            Managers => p.ignore_password_managers.to_string(),
            Duplicates => p.ignore_duplicates.to_string(),
            Private => p.private_mode.to_string(),
            Days => p.retention_days.to_string(),
            Count => p.history_entries.to_string(),
            Space => p.history_mib.to_string(),
            ImageSize => p.image_mib.to_string(),
            HistoryFileSize => p.file_history_mib.to_string(),
            FileTransfer => p.file_sync_mib.to_string(),
            Short => p.min_text_chars.to_string(),
            Hotkey => p.hotkey.clone(),
            Apps => p.ignored_apps.join(", "),
            UiScale => format!("{}%", p.ui_scale_percent),
            Appearance => if p.appearance == ColorMode::Dark {
                "深色"
            } else {
                "浅色"
            }
            .into(),
            Accent => ACCENTS
                .iter()
                .find(|(_, color)| *color == p.accent_rgb)
                .map_or("青绿", |(name, _)| name)
                .to_string(),
        };
        self.rows.set_vec(
            SPECS
                .iter()
                .filter(|spec| spec.1 == self.section)
                .map(|&Spec(field, section, label, description, input)| {
                    let options: Vec<SharedString> = match input {
                        Input::Appearance => vec!["浅色".into(), "深色".into()],
                        Input::Accent => ACCENTS.iter().map(|(label, _)| (*label).into()).collect(),
                        Input::Scale => scales(),
                        _ => Vec::new(),
                    };
                    let value: SharedString = value(field).into();
                    let choice = options
                        .iter()
                        .position(|option| *option == value)
                        .unwrap_or(0);
                    SettingRow {
                        id: field as i32,
                        section: section as i32,
                        label: label.into(),
                        description: description.into(),
                        value,
                        choice: choice as i32,
                        editor: match input {
                            Input::Check => 0,
                            Input::Number | Input::Text | Input::Apps => 1,
                            _ => 2,
                        },
                        choices: Rc::new(VecModel::from(options)).into(),
                    }
                })
                .collect::<Vec<_>>(),
        );
    }

    fn draft(&self) -> rookieclip_core::Result<Preferences> {
        let mut p = self.shared.read().unwrap().clone();
        for row in self.rows.iter() {
            let value = row.value.trim();
            let checked = value == "true";
            let number = || {
                value
                    .parse::<u32>()
                    .map_err(|_| io::Error::other(format!("{}需要填写整数", row.label)))
            };
            match SPECS[row.id as usize].0 {
                Login => p.start_on_login = checked,
                Hidden => p.start_hidden = checked,
                CopyLatest => p.copy_latest_on_tray_open = checked,
                QuickClick => p.quick_click_to_copy = checked,
                Top => p.always_on_top = checked,
                SaveImages => p.save_images = checked,
                SaveFiles => p.save_files = checked,
                SyncImages => p.sync_images = checked,
                SyncFiles => p.sync_files = checked,
                Mask => p.hide_sensitive = checked,
                Local => p.keep_sensitive_local = checked,
                Managers => p.ignore_password_managers = checked,
                Duplicates => p.ignore_duplicates = checked,
                Private => p.private_mode = checked,
                Days => p.retention_days = number()?,
                Count => p.history_entries = number()?,
                Space => p.history_mib = number()?,
                ImageSize => p.image_mib = number()?,
                HistoryFileSize => p.file_history_mib = number()?,
                FileTransfer => p.file_sync_mib = number()?,
                Short => p.min_text_chars = number()?,
                Hotkey => {
                    super::parse_hotkey(value)
                        .map_err(|_| io::Error::other("快捷键格式无效，例如 Alt+Shift+V"))?;
                    p.hotkey = value.into();
                }
                Apps => {
                    p.ignored_apps = value
                        .split([',', '，', ';', '；'])
                        .map(str::to_owned)
                        .collect()
                }
                UiScale => {
                    p.ui_scale_percent = UI_SCALE_OPTIONS
                        .get(row.choice as usize)
                        .copied()
                        .unwrap_or(DEFAULT_UI_SCALE)
                }
                Appearance => {
                    p.appearance = if row.choice == 1 {
                        ColorMode::Dark
                    } else {
                        ColorMode::Light
                    }
                }
                Accent => p.accent_rgb = ACCENTS[row.choice as usize].1,
            }
        }
        p.validated()
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.jobs.send(Job::Quit);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn usage_label(used: f64, limit: u32, unit: &str, places: usize) -> (String, f32, bool) {
    if limit == 0 {
        return (format!("{used:.places$} {unit} · 无上限"), 0.0, false);
    }
    let ratio = used / f64::from(limit);
    (
        format!("{used:.places$} / {limit} {unit} · {:.1}%", ratio * 100.0),
        ratio as f32,
        true,
    )
}

fn worker(path: PathBuf, live: SharedPreferences, jobs: Receiver<Job>, replies: Sender<Reply>) {
    for job in jobs {
        let reply = match job {
            Job::Save(mut pref) => {
                pref.quick_panel_size = live.read().unwrap().quick_panel_size;
                Reply::Saved(
                    save_preferences(&path, &live, &pref)
                        .map(|()| pref)
                        .map_err(|error| error.to_string()),
                )
            }
            Job::QuickSize(size) => {
                let mut pref = live.read().unwrap().clone();
                if pref.quick_panel_size != Some(size) {
                    pref.quick_panel_size = Some(size);
                    if let Err(error) = save_preferences(&path, &live, &pref) {
                        tracing::warn!(%error, "could not remember quick panel size");
                    }
                }
                continue;
            }
            Job::Startup(enabled) => {
                let mut pref = live.read().unwrap().clone();
                pref.start_on_login = enabled;
                Reply::Startup(
                    save_preferences(&path, &live, &pref)
                        .map(|()| enabled)
                        .map_err(|error| error.to_string()),
                )
            }
            Job::Usage => Reply::Usage(History::usage(&path).map_err(|error| error.to_string())),
            Job::History(action) => Reply::History(
                History::open(&path)
                    .and_then(|h| h.apply_history_action(action))
                    .map_err(|error| error.to_string()),
            ),
            Job::Quit => break,
        };
        if replies.send(reply).is_err() {
            break;
        }
    }
}

fn save_preferences(
    path: &std::path::Path,
    live: &SharedPreferences,
    pref: &Preferences,
) -> rookieclip_core::Result<()> {
    let old = live.read().unwrap().clone();
    let history = History::open(path)?;
    let startup_changed = old.start_on_login != pref.start_on_login
        || (pref.start_on_login && old.start_hidden != pref.start_hidden);
    if startup_changed {
        set_startup(pref)?;
    }
    if let Err(error) = history.save_preferences(pref) {
        if startup_changed {
            let _ = set_startup(&old);
        }
        return Err(error);
    }
    *live.write().unwrap() = pref.clone();
    Ok(())
}

pub(super) fn set_startup(prefs: &Preferences) -> rookieclip_core::Result<()> {
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let name = w!("RookieClip");
    if prefs.start_on_login {
        let exe = std::env::current_exe()?;
        let mode = if prefs.start_hidden {
            "--panel"
        } else {
            "--ui"
        };
        let bytes = platform::wide(&format!("\"{}\" {mode}", exe.display()));
        let size = (bytes.len() * size_of::<u16>()) as u32;
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                name,
                REG_SZ.0,
                Some(bytes.as_ptr().cast()),
                size,
            )
        }
        .ok()?;
    } else {
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, name) };
        if status != ERROR_FILE_NOT_FOUND {
            status.ok()?;
        }
    }
    Ok(())
}
