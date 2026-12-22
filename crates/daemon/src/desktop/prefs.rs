//! Slint preference model and serialized persistence jobs.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use super::{platform, ManagerWindow, PreferencesUi, SettingRow};
use crate::SharedPreferences;
use rookieclip_core::config::{
    Appearance as ColorMode, PortablePreferences, Preferences, TrayClickAction, DEFAULT_UI_SCALE,
    MIB, UI_SCALE_OPTIONS,
};
use rookieclip_core::storage::{History, HistoryAction, Usage};
use slint::{ComponentHandle, Model, SharedString, VecModel};

const GENERAL: usize = 2;
const STORAGE: usize = 3;
const PRIVACY: usize = 4;
const ABOUT: usize = 5;
const INPUT_SETTLE: Duration = Duration::from_millis(400);

#[repr(usize)]
#[derive(Clone, Copy, PartialEq, Eq)]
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
    CloseAfterPaste,
    CloseVisibleOnHotkey,
    TrayClick,
    UpdateInterval,
    QuickClickPaste,
}
use Field::*;

impl Field {
    fn controls_retention(self) -> bool {
        matches!(self, Days | Count | Space)
    }
}

#[derive(Clone, Copy)]
enum Input {
    Check,
    Number,
    Text,
    Appearance,
    Accent,
    Scale,
    Apps,
    TrayClick,
    Interval,
}

struct Spec(Field, usize, &'static str, &'static str, Input);

const SPECS: &[Spec] = &[
    Spec(
        UpdateInterval,
        ABOUT,
        "自动检查间隔",
        "可输入 60–10080 分钟",
        Input::Interval,
    ),
    Spec(
        Login,
        GENERAL,
        "登录时启动",
        "登录后自动启动 RookieClip",
        Input::Check,
    ),
    Spec(
        Hidden,
        GENERAL,
        "登录启动时仅显示通知区域图标",
        "点击菜单栏或托盘图标打开历史",
        Input::Check,
    ),
    Spec(
        CopyLatest,
        GENERAL,
        "从菜单栏或托盘打开时复制最新记录",
        "将最新历史复制到本机剪贴板",
        Input::Check,
    ),
    Spec(
        TrayClick,
        GENERAL,
        "状态栏图标单击动作",
        platform::TRAY_CLICK_DESCRIPTION,
        Input::TrayClick,
    ),
    Spec(
        QuickClick,
        GENERAL,
        "单击条目后复制并收起",
        "在快捷面板里单击条目，复制成功后收起面板",
        Input::Check,
    ),
    Spec(
        QuickClickPaste,
        GENERAL,
        "单击条目后自动粘贴",
        "粘贴到打开面板前的窗口，优先于单击复制",
        Input::Check,
    ),
    Spec(
        CloseAfterPaste,
        GENERAL,
        "粘贴后收起快捷面板",
        "自动粘贴后收起面板",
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
        platform::HOTKEY_EXAMPLE,
        Input::Text,
    ),
    Spec(
        CloseVisibleOnHotkey,
        GENERAL,
        "可见时按快捷键收起",
        "开启后，面板即使没有焦点，再按快捷键也会收起",
        Input::Check,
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
        platform::IGNORED_APPS_EXAMPLE,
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
const TRAY_ACTIONS: [(&str, TrayClickAction); 4] = [
    ("快捷面板", TrayClickAction::QuickPanel),
    ("主窗口", TrayClickAction::History),
    ("切换隐身模式", TrayClickAction::TogglePrivate),
    ("只复制最新一条", TrayClickAction::CopyLatest),
];

enum Job {
    Save(Change, bool),
    QuickSize((i32, i32)),
    Startup(bool),
    TogglePrivate,
    Usage,
    History(HistoryAction),
    Quit,
}
enum Reply {
    Saved(Change, Result<(), String>),
    Startup(Result<bool, String>),
    Private(Result<bool, String>),
    Usage(Result<Usage, String>),
    History(Result<(), String>),
}

#[derive(Clone, PartialEq, Eq)]
struct Change {
    field: Field,
    value: String,
    choice: usize,
}

struct Edit {
    change: Change,
    due: Option<Instant>,
    approved: bool,
    error: Option<String>,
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
    retention: Option<i32>,
    displayed: Preferences,
    edits: BTreeMap<i32, Edit>,
    typing: Option<i32>,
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
        let displayed = shared.read().unwrap().clone();
        let form = ui.global::<PreferencesUi>();
        form.set_fields(rows.clone().into());
        form.set_version(env!("CARGO_PKG_VERSION").into());
        form.set_platform_name(platform::PLATFORM_NAME.into());
        form.set_native_dialogs(cfg!(target_os = "macos"));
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
            displayed,
            edits: BTreeMap::new(),
            typing: None,
        })
    }

    fn form(&self) -> PreferencesUi<'_> {
        self.ui.global::<PreferencesUi>()
    }

    pub fn open(&mut self, section: usize) {
        if self.section != section {
            self.close();
            self.section = section;
            self.form().set_status("".into());
            let pref = self.shared.read().unwrap().clone();
            self.populate(&pref);
            if section == STORAGE {
                self.stats_at = None;
            }
        }
    }

    pub fn close(&mut self) {
        if let Some(id) = self.typing {
            self.commit(id);
        }
        self.cancel_retention();
    }

    pub fn edit(&mut self, id: i32, value: SharedString) {
        if self.retention == Some(id) {
            return;
        }
        let Some(&Spec(field, _, _, _, input)) = SPECS.iter().find(|spec| spec.0 as i32 == id)
        else {
            return;
        };
        for (index, mut row) in self.rows.iter().enumerate() {
            if row.id != id || row.value == value {
                continue;
            }
            let now = Instant::now();
            let due = if matches!(
                input,
                Input::Number | Input::Text | Input::Apps | Input::Interval
            ) {
                self.typing = Some(id);
                // A retention limit must be complete before it can be confirmed.
                (!field.controls_retention()).then_some(now + INPUT_SETTLE)
            } else {
                Some(now)
            };
            let choice = row
                .choices
                .iter()
                .position(|choice| choice == value)
                .unwrap_or(0);
            self.edits.insert(
                id,
                Edit {
                    change: Change {
                        field,
                        value: value.to_string(),
                        choice,
                    },
                    due,
                    approved: false,
                    error: None,
                },
            );
            row.choice = choice as i32;
            row.value = value;
            self.rows.set_row_data(index, row);
            self.form().set_status("".into());
            return;
        }
    }

    pub fn commit(&mut self, id: i32) {
        if self.typing == Some(id) {
            self.typing = None;
        }
        if self.retention == Some(id) {
            return;
        }
        if let Some(edit) = self.edits.get_mut(&id) {
            edit.due = Some(Instant::now());
        } else {
            self.restore_row(id);
        }
    }

    pub fn action(&mut self, name: &str) {
        let job = match name {
            #[cfg(target_os = "macos")]
            "request-clear" if self.section == STORAGE && !self.pending => {
                if !self.confirm(
                    "清空剪贴板历史？",
                    "此操作无法撤销。",
                    "清空历史",
                    "clear",
                    None,
                ) {
                    self.form().set_confirm_clear(true);
                }
                return;
            }
            "confirm-save" => {
                if let Some(id) = self.finish_retention() {
                    if let Some(edit) = self.edits.get_mut(&id) {
                        edit.approved = true;
                        edit.due = Some(Instant::now());
                    }
                }
                return;
            }
            "cancel-save" => {
                self.cancel_retention();
                return;
            }
            "compact" => Job::History(HistoryAction::Compact),
            "clear" if self.section == STORAGE => Job::History(HistoryAction::Clear),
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

    fn finish_retention(&mut self) -> Option<i32> {
        let id = self.retention.take()?;
        self.form().set_confirm_retention(false);
        self.form().set_retention_field(-1);
        Some(id)
    }

    fn cancel_retention(&mut self) {
        if let Some(id) = self.finish_retention() {
            self.edits.remove(&id);
            self.restore_row(id);
        }
    }

    fn ask_retention(&mut self, id: i32) {
        self.retention = Some(id);
        self.form().set_retention_field(id);
        #[cfg(target_os = "macos")]
        if self.confirm(
            "降低历史保留上限？",
            "降低保留上限可能会清理旧记录。",
            "确认降低",
            "confirm-save",
            Some("cancel-save"),
        ) {
            return;
        }
        self.form().set_confirm_retention(true);
    }

    fn autosave(&mut self) {
        if self.pending {
            return;
        }
        let now = Instant::now();
        let visible_storage = self.section == STORAGE
            && platform::handle(self.ui.window()).is_ok_and(platform::visible);
        let due: Vec<_> = self
            .edits
            .iter()
            .filter(|(_, edit)| edit.due.is_some_and(|time| time <= now))
            .map(|(&id, _)| id)
            .collect();
        for id in due {
            let edit = &self.edits[&id];
            let current = self.shared.read().unwrap();
            let next = edit.change.apply(&current);
            let trimming = next
                .as_ref()
                .is_ok_and(|pref| trims_history(&current, pref));
            let unchanged = next.as_ref().is_ok_and(|pref| pref == &*current);
            drop(current);
            if trimming && !edit.approved {
                if !visible_storage {
                    self.edits.remove(&id);
                    self.restore_row(id);
                    continue;
                }
                if self.retention.is_some() {
                    continue;
                }
            }
            let edit = self.edits.get_mut(&id).unwrap();
            edit.due = None;
            match next {
                Err(error) => edit.error = Some(error.to_string()),
                Ok(_) if unchanged => {
                    self.edits.remove(&id);
                    if self.typing != Some(id) {
                        self.restore_row(id);
                    }
                }
                Ok(_) if trimming && !edit.approved => self.ask_retention(id),
                Ok(_) => {
                    let job = Job::Save(edit.change.clone(), edit.approved);
                    self.submit(job);
                    return;
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn confirm(
        &self,
        title: &str,
        detail: &str,
        label: &str,
        approve: &'static str,
        cancel: Option<&'static str>,
    ) -> bool {
        let weak = self.ui.as_weak();
        platform::confirm(self.ui.window(), title, detail, label, move |accepted| {
            let action = if accepted { Some(approve) } else { cancel };
            if let (Some(ui), Some(action)) = (weak.upgrade(), action) {
                ui.global::<PreferencesUi>().invoke_action(action.into());
            }
        })
    }

    pub fn startup_available(&self) -> bool {
        !self.pending && platform::startup_supported()
    }

    pub fn private_available(&self) -> bool {
        !self.pending
    }

    pub fn update_idle(&self) -> bool {
        !self.pending && self.edits.values().all(|edit| edit.due.is_none())
    }

    pub fn set_startup_from_tray(&mut self, enabled: bool) {
        self.submit(Job::Startup(enabled));
    }

    pub fn toggle_private(&mut self) {
        self.submit(Job::TogglePrivate);
    }

    fn submit(&mut self, job: Job) {
        let status = if matches!(job, Job::Save(..)) {
            "正在保存…"
        } else {
            "正在处理…"
        };
        if !self.pending && self.jobs.send(job).is_ok() {
            self.pending = true;
            self.form().set_busy(true);
            self.form().set_status(status.into());
        }
    }

    fn open_path(&self, target: &str) {
        if !platform::open_path(self.ui.window(), target) {
            self.form().set_status("无法打开目标".into());
        }
    }

    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        while let Ok(reply) = self.replies.try_recv() {
            let status = match reply {
                Reply::Saved(change, result) => match result {
                    Ok(()) => {
                        let id = change.field as i32;
                        if self
                            .edits
                            .get(&id)
                            .is_some_and(|edit| edit.change == change)
                        {
                            self.edits.remove(&id);
                            if self.typing != Some(id) {
                                self.restore_row(id);
                            }
                        }
                        changed = true;
                        self.stats_at = None;
                        if change.field == Login
                            && change.value == "true"
                            && platform::startup_needs_approval()
                        {
                            "请在系统设置的登录项中允许 RookieClip".into()
                        } else {
                            "已保存".into()
                        }
                    }
                    Err(error) => {
                        let id = change.field as i32;
                        if let Some(edit) =
                            self.edits.get_mut(&id).filter(|edit| edit.change == change)
                        {
                            edit.error = Some(error.clone());
                        }
                        error
                    }
                },
                Reply::Startup(result) => match result {
                    Ok(enabled) => {
                        changed = true;
                        if enabled && platform::startup_needs_approval() {
                            "请在系统设置的登录项中允许 RookieClip"
                        } else if enabled {
                            "已开启开机自启动"
                        } else {
                            "已关闭开机自启动"
                        }
                        .into()
                    }
                    Err(error) => error,
                },
                Reply::Private(result) => match result {
                    Ok(enabled) => {
                        changed = true;
                        if enabled {
                            "已开启隐身模式"
                        } else {
                            "已关闭隐身模式"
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
            && platform::handle(self.ui.window()).is_ok_and(platform::visible)
            && self
                .stats_at
                .is_none_or(|t| t.elapsed() > Duration::from_secs(4))
        {
            let _ = self.jobs.send(Job::Usage);
            self.stats_at = Some(Instant::now());
        }
        let updated = {
            let pref = self.shared.read().unwrap();
            (*pref != self.displayed).then(|| pref.clone())
        };
        if let Some(pref) = updated {
            for row in self.rows.iter() {
                if self.typing != Some(row.id) && !self.edits.contains_key(&row.id) {
                    self.restore_row(row.id);
                }
            }
            changed |=
                PortablePreferences::from(&pref) != PortablePreferences::from(&self.displayed);
            self.displayed = pref;
        }
        self.autosave();
        let validation = SPECS
            .iter()
            .filter(|spec| spec.1 == self.section)
            .find_map(|spec| {
                let error = self.edits.get(&(spec.0 as i32))?.error.as_ref()?;
                Some(format!("{} · {error}", spec.2))
            })
            .unwrap_or_default();
        self.form().set_validation(validation.into());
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

    fn restore_row(&self, id: i32) {
        let Some(spec) = SPECS.iter().find(|spec| spec.0 as i32 == id) else {
            return;
        };
        let value = field_value(spec.0, &self.shared.read().unwrap());
        for (index, mut row) in self.rows.iter().enumerate() {
            if row.id == id && row.value.as_str() != value {
                row.choice = row
                    .choices
                    .iter()
                    .position(|choice| choice.as_str() == value)
                    .unwrap_or(0) as i32;
                row.value = value.into();
                self.rows.set_row_data(index, row);
                break;
            }
        }
    }

    fn populate(&mut self, p: &Preferences) {
        self.displayed = p.clone();
        let scales = || {
            UI_SCALE_OPTIONS
                .iter()
                .map(|value| format!("{value}%").into())
                .collect::<Vec<SharedString>>()
        };
        self.rows.set_vec(
            SPECS
                .iter()
                .filter(|spec| spec.1 == self.section)
                .map(|&Spec(field, section, label, description, input)| {
                    let options: Vec<SharedString> = match input {
                        Input::Appearance => vec!["浅色".into(), "深色".into(), "跟随系统".into()],
                        Input::Accent => ACCENTS.iter().map(|(label, _)| (*label).into()).collect(),
                        Input::Scale => scales(),
                        Input::TrayClick => TRAY_ACTIONS
                            .iter()
                            .map(|(label, _)| (*label).into())
                            .collect(),
                        _ => Vec::new(),
                    };
                    let value: SharedString = self
                        .edits
                        .get(&(field as i32))
                        .map_or_else(|| field_value(field, p), |edit| edit.change.value.clone())
                        .into();
                    let choice = options
                        .iter()
                        .position(|option| *option == value)
                        .unwrap_or(0);
                    SettingRow {
                        id: field as i32,
                        section: section as i32,
                        label: label.into(),
                        description: description.into(),
                        wide_editor: matches!(input, Input::TrayClick),
                        value,
                        choice: choice as i32,
                        editor: match input {
                            Input::Check => 0,
                            Input::Number | Input::Text | Input::Apps => 1,
                            Input::Interval => 3,
                            _ => 2,
                        },
                        choices: Rc::new(VecModel::from(options)).into(),
                    }
                })
                .collect::<Vec<_>>(),
        );
    }
}

fn field_value(field: Field, p: &Preferences) -> String {
    match field {
        Login => p.start_on_login.to_string(),
        Hidden => p.start_hidden.to_string(),
        CopyLatest => p.copy_latest_on_tray_open.to_string(),
        TrayClick => TRAY_ACTIONS
            .iter()
            .find(|(_, action)| *action == p.tray_click_action)
            .map_or(TRAY_ACTIONS[0].0, |(label, _)| *label)
            .into(),
        UpdateInterval => p.update_check_minutes.to_string(),
        QuickClick => p.quick_click_to_copy.to_string(),
        QuickClickPaste => p.quick_click_to_paste.to_string(),
        CloseAfterPaste => p.close_quick_after_paste.to_string(),
        CloseVisibleOnHotkey => p.close_visible_quick_on_hotkey.to_string(),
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
        Hotkey => platform::editable_hotkey(&p.hotkey),
        Apps => p.ignored_apps.join(", "),
        UiScale => format!("{}%", p.ui_scale_percent),
        Appearance => match p.appearance {
            ColorMode::Light => "浅色",
            ColorMode::Dark => "深色",
            ColorMode::System => "跟随系统",
        }
        .into(),
        Accent => ACCENTS
            .iter()
            .find(|(_, color)| *color == p.accent_rgb)
            .map_or("青绿", |(name, _)| name)
            .to_string(),
    }
}

fn trims_history(current: &Preferences, next: &Preferences) -> bool {
    next.retention_days < current.retention_days
        || next.history_entries < current.history_entries
        || next.history_mib < current.history_mib
}

impl Change {
    fn apply(&self, current: &Preferences) -> rookieclip_core::Result<Preferences> {
        let mut p = current.clone();
        let value = self.value.trim();
        let checked = value == "true";
        let number = || {
            value
                .parse::<u32>()
                .map_err(|_| io::Error::other("请输入整数"))
        };
        match self.field {
            Login => p.start_on_login = checked,
            Hidden => p.start_hidden = checked,
            CopyLatest => p.copy_latest_on_tray_open = checked,
            TrayClick => {
                p.tray_click_action = TRAY_ACTIONS
                    .get(self.choice)
                    .map_or(TrayClickAction::QuickPanel, |(_, action)| *action)
            }
            UpdateInterval => p.update_check_minutes = number()?,
            QuickClick => p.quick_click_to_copy = checked,
            QuickClickPaste => p.quick_click_to_paste = checked,
            CloseAfterPaste => p.close_quick_after_paste = checked,
            CloseVisibleOnHotkey => p.close_visible_quick_on_hotkey = checked,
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
                    .map_err(|_| io::Error::other(platform::HOTKEY_EXAMPLE))?;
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
                    .get(self.choice)
                    .copied()
                    .unwrap_or(DEFAULT_UI_SCALE)
            }
            Appearance => {
                p.appearance = match self.choice {
                    1 => ColorMode::Dark,
                    2 => ColorMode::System,
                    _ => ColorMode::Light,
                };
            }
            Accent => p.accent_rgb = ACCENTS.get(self.choice).unwrap_or(&ACCENTS[0]).1,
        }
        p.validated()
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let current = self.shared.read().unwrap().clone();
        for edit in self.edits.values() {
            if edit
                .change
                .apply(&current)
                .is_ok_and(|next| edit.approved || !trims_history(&current, &next))
            {
                let _ = self
                    .jobs
                    .send(Job::Save(edit.change.clone(), edit.approved));
            }
        }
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
            Job::Save(change, approved) => {
                let result = save_preferences(&path, &live, |current| {
                    let pref = change.apply(current)?;
                    if !approved && trims_history(current, &pref) {
                        return Err(io::Error::other("需要确认降低历史保留上限").into());
                    }
                    Ok(pref)
                });
                Reply::Saved(
                    change,
                    result.map(|_| ()).map_err(|error| error.to_string()),
                )
            }
            Job::QuickSize(size) => {
                if let Err(error) = save_preferences(&path, &live, |current| {
                    let mut pref = current.clone();
                    pref.quick_panel_size = Some(size);
                    Ok(pref)
                }) {
                    tracing::warn!(%error, "could not remember quick panel size");
                }
                continue;
            }
            Job::Startup(enabled) => Reply::Startup(
                save_preferences(&path, &live, |current| {
                    let mut pref = current.clone();
                    pref.start_on_login = enabled;
                    Ok(pref)
                })
                .map(|pref| pref.start_on_login)
                .map_err(|error| error.to_string()),
            ),
            Job::TogglePrivate => Reply::Private(
                save_preferences(&path, &live, |current| {
                    let mut pref = current.clone();
                    pref.private_mode = !pref.private_mode;
                    Ok(pref)
                })
                .map(|pref| pref.private_mode)
                .map_err(|error| error.to_string()),
            ),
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
    update: impl FnOnce(&Preferences) -> rookieclip_core::Result<Preferences>,
) -> rookieclip_core::Result<Preferences> {
    live.update(|current| {
        let pref = update(&current)?;
        if pref == current {
            return Ok(pref);
        }
        let history = History::open(path)?;
        let startup_changed = current.start_on_login != pref.start_on_login
            || (pref.start_on_login && current.start_hidden != pref.start_hidden);
        if startup_changed {
            set_startup(&pref)?;
        }
        if let Err(error) = history.save_preferences(&pref) {
            if startup_changed {
                let _ = set_startup(&current);
            }
            return Err(error);
        }
        Ok(pref)
    })
}

pub(super) use platform::set_startup;
