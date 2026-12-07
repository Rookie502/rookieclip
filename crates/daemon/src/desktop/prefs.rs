//! Scrollable native preference pages and their asynchronous persistence.

use std::cell::Cell;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use rookieclip_core::config::{Preferences, DEFAULT_UI_SCALE, MIB, UI_SCALE_OPTIONS};
use rookieclip_core::storage::{History, HistoryAction, Usage};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
};
use windows::Win32::System::SystemServices::SS_ENDELLIPSIS;
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::{theme, win};
use crate::SharedPreferences;

const CLASS: PCWSTR = w!("RookieClip.Preferences.v1");
const SAVE: i32 = 501;
const COMPACT: i32 = 502;
const CLEAR: i32 = 503;
const FOLDER: i32 = 504;
const PROJECT: i32 = 505;
const EDIT_LIMIT: u32 = 0x00c5;
const GENERAL: usize = 2;
const STORAGE: usize = 3;
const PRIVACY: usize = 4;
const ABOUT: usize = 5;
const STORAGE_CARD_TOP: i32 = 52;
const STORAGE_CARD_BOTTOM: i32 = 166;
const STORAGE_LABEL_Y: [i32; 3] = [61, 96, 135];
const STORAGE_TRACK_Y: [i32; 2] = [83, 118];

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

struct Row {
    note: HWND,
    label: HWND,
    input: HWND,
    section: usize,
    wide: bool,
    combo: bool,
}

struct Form {
    hwnd: HWND,
    title: HWND,
    stats: [HWND; 3],
    usage_fill: Cell<Option<[f64; 2]>>,
    about: HWND,
    row: Vec<Row>,
    save: HWND,
    compact: HWND,
    clear: HWND,
    folder: HWND,
    project: HWND,
    status: HWND,
    section: Cell<usize>,
    scroll: Cell<i32>,
    limit: Cell<i32>,
    fonts: Cell<[HFONT; 3]>,
}

impl Form {
    fn column(&self, width: i32) -> (i32, i32) {
        let margin = if width >= 560 { 25 } else { 15 };
        let body = (width - 2 * margin).clamp(1, 820);
        ((width - body) / 2, body)
    }

    fn set_fonts(&self) {
        let fonts = [
            theme::font(self.hwnd, 25, 650),
            theme::font(self.hwnd, 15, 500),
            theme::font(self.hwnd, 13, 400),
        ];
        let old = self.fonts.replace(fonts);
        let assign = |item, index: usize| unsafe {
            SendMessageW(
                item,
                WM_SETFONT,
                Some(WPARAM(fonts[index].0 as usize)),
                Some(LPARAM(1)),
            )
        };
        assign(self.title, 0);
        for item in [self.about, self.status, self.stats[2]] {
            assign(item, 2);
        }
        for item in &self.stats[..2] {
            assign(*item, 1);
        }
        for row in &self.row {
            assign(row.label, 1);
            assign(row.note, 2);
            assign(row.input, 1);
        }
        for font in old.into_iter().filter(|font| !font.is_invalid()) {
            let _ = unsafe { DeleteObject(font.into()) };
        }
    }

    fn relayout(&self) {
        let (width, height) = win::client_size(self.hwnd);
        if width <= 0 || height <= 0 {
            return;
        }
        let section = self.section.get();
        let about = section == ABOUT;
        let storage = section == STORAGE;
        let (p, body) = self.column(width);
        let right = p + body;
        let footer = (height - 53).max(75);
        let page = (footer - 52).max(1);
        let content_start = if storage {
            STORAGE_CARD_BOTTOM + 12
        } else {
            58
        };
        let rows = self.row.iter().filter(|row| row.section == section);
        let row_height = |row: &Row| {
            if row.wide {
                105
            } else if width < 500 {
                78
            } else {
                60
            }
        };
        let content = rows.clone().map(row_height).sum::<i32>() + content_start - 44
            + if storage { 57 } else { 8 };
        let max_offset = if about { 0 } else { (content - page).max(0) };
        let offset = self.scroll.get().clamp(0, max_offset);
        self.limit.set(max_offset);
        self.scroll.set(offset);
        win::set_scrollbar(self.hwnd, if about { page } else { content }, page, offset);
        let mut pairs = vec![
            (self.title, [p, 11, body, 35]),
            (self.status, [p, footer + 14, (body - 104).max(32), 24]),
            (self.save, [right - 98, footer + 8, 98, 33]),
            (self.about, [p, 66, body, 110]),
            (self.folder, [p, 184, 140, 34]),
            (self.project, [p + 147, 184, 113, 34]),
        ];
        for (item, start) in self.stats.into_iter().zip(STORAGE_LABEL_Y) {
            let y = start - offset;
            set_visible(item, storage && y >= 50 && y + 20 <= footer);
            pairs.push((item, [p + 13, y, (body - 26).max(1), 20]));
        }
        let mut y = content_start - offset;
        for row in rows {
            let input_w = if width < 500 { 102 } else { 162 };
            let (label, note, input) = if row.wide {
                (
                    [p, y, body, 22],
                    [p, y + 24, body, 22],
                    [p, y + 49, body, 40],
                )
            } else {
                let label_width = (body - input_w - 12).max(75);
                let note_height = if width < 500 { 35 } else { 22 };
                (
                    [p, y, label_width, 22],
                    [p, y + 24, label_width, note_height],
                    [right - input_w, y + 6, input_w, 26],
                )
            };
            // Hide rows outside the scroll viewport rather than painting over
            // the fixed title and footer.
            let visible = y >= 50 && y + row_height(row) <= footer + 3;
            for (item, rect) in [(row.label, label), (row.note, note), (row.input, input)] {
                set_visible(item, visible);
                let mut placement = rect;
                if item == row.input && row.combo {
                    placement[3] = 160;
                }
                pairs.push((item, placement));
            }
            y += row_height(row);
        }
        for row in self.row.iter().filter(|row| row.section != section) {
            for item in [row.label, row.note, row.input] {
                set_visible(item, false);
            }
        }
        set_visible(self.save, !about);
        set_visible(self.about, about);
        set_visible(self.folder, about);
        set_visible(self.project, about);
        for (control, x, w) in [(self.compact, p, 120), (self.clear, p + 130, 122)] {
            set_visible(control, storage && y >= 50 && y + 34 <= footer);
            pairs.push((control, [x, y, w, 33]));
        }
        win::layout_batch(self.hwnd, &pairs);
    }

    fn update_usage(&self, result: Result<Usage, String>, preferences: &Preferences) {
        let labels = match result {
            Ok(usage) => {
                let space = usage.history_bytes as f64
                    / (u64::from(preferences.history_mib).max(1) * MIB) as f64;
                let entries = usage.entries as f64 / f64::from(preferences.history_entries.max(1));
                self.usage_fill.set(Some([space, entries]));
                [
                    format!(
                        "历史空间  ·  {:.1} / {} MiB  ·  {:.1}%",
                        usage.history_bytes as f64 / MIB as f64,
                        preferences.history_mib,
                        space * 100.0
                    ),
                    format!(
                        "记录条数  ·  {} / {}  ·  {:.1}%",
                        usage.entries,
                        preferences.history_entries,
                        entries * 100.0
                    ),
                    format!(
                        "数据库与 WAL  ·  {:.1} MiB",
                        usage.database_bytes as f64 / MIB as f64
                    ),
                ]
            }
            Err(error) => {
                self.usage_fill.set(None);
                ["无法读取储存用量".into(), error, String::new()]
            }
        };
        for (item, label) in self.stats.into_iter().zip(labels) {
            win::set_text(item, &label);
        }
        win::redraw(self.hwnd);
    }

    fn paint_storage(&self, dc: HDC, colors: theme::Theme) {
        let (width, height) = win::client_size(self.hwnd);
        let (p, body) = self.column(width);
        let offset = self.scroll.get();
        let s = |value| win::scale(self.hwnd, value);
        let footer = (height - 53).max(75);
        let saved = unsafe { SaveDC(dc) };
        if saved == 0 {
            return;
        }
        unsafe { IntersectClipRect(dc, s(p), s(50), s(p + body), s(footer)) };
        theme::card(
            dc,
            RECT {
                left: s(p),
                top: s(STORAGE_CARD_TOP - offset),
                right: s(p + body),
                bottom: s(STORAGE_CARD_BOTTOM - offset),
            },
            s(12),
            colors.paper,
            colors.line,
        );
        if let Some(fill) = self.usage_fill.get() {
            for (start, fraction) in STORAGE_TRACK_Y.into_iter().zip(fill) {
                let track = RECT {
                    left: s(p + 13),
                    top: s(start - offset),
                    right: s(p + body - 13),
                    bottom: s(start + 7 - offset),
                };
                theme::card(dc, track, s(7), colors.soft, colors.line);
                let used =
                    (f64::from(track.right - track.left) * fraction.clamp(0.0, 1.0)).round() as i32;
                theme::card(
                    dc,
                    RECT {
                        right: track.left + used,
                        ..track
                    },
                    s(7).min(used),
                    colors.accent,
                    colors.accent,
                );
            }
        }
        let _ = unsafe { RestoreDC(dc, saved) };
    }
}

fn set_visible(item: HWND, visible: bool) {
    // Test the child's own style flag, because the entire page may be hidden.
    let style = unsafe { GetWindowLongPtrW(item, GWL_STYLE) } as u32;
    if (style & WS_VISIBLE.0 != 0) != visible {
        let _ = unsafe { ShowWindow(item, if visible { SW_SHOWNA } else { SW_HIDE }) };
    }
}

pub struct Page {
    pub hwnd: HWND,
    form: Box<Form>,
    path: PathBuf,
    shared: SharedPreferences,
    jobs: Sender<Job>,
    worker: Option<thread::JoinHandle<()>>,
    replies: Receiver<Reply>,
    stats_at: Option<Instant>,
    pending: bool,
}

impl Page {
    pub fn new(
        instance: HINSTANCE,
        owner: HWND,
        path: PathBuf,
        shared: SharedPreferences,
    ) -> rookieclip_core::Result<Self> {
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
            lpszClassName: CLASS,
            ..Default::default()
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                CLASS,
                w!("RookieClip 首选项"),
                WS_CHILD | WS_CLIPCHILDREN | WS_VSCROLL,
                0,
                0,
                0,
                0,
                Some(owner),
                None,
                Some(instance),
                None,
            )?
        };
        let create = || -> rookieclip_core::Result<Self> {
            let control = |class, label, style, id| {
                win::make_control(hwnd, instance, class, label, style, id)
            };
            let label = |caption: &str| {
                let text = win::wide(caption);
                control(w!("STATIC"), PCWSTR(text.as_ptr()), WINDOW_STYLE(0), 0)
            };
            let stat = |caption| control(w!("STATIC"), caption, WINDOW_STYLE(SS_ENDELLIPSIS.0), 0);
            let button =
                |caption, id| control(w!("BUTTON"), caption, WS_TABSTOP | win::OWNER_BUTTON, id);
            let mut row = Vec::new();
            for spec in SPECS {
                let id = 600 + spec.0 as i32;
                let input = match spec.4 {
                    Input::Check => control(
                        w!("BUTTON"),
                        w!("启用"),
                        WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                        id,
                    )?,
                    Input::Appearance | Input::Accent | Input::Scale => {
                        let input = control(
                            w!("COMBOBOX"),
                            w!(""),
                            WS_TABSTOP | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
                            id,
                        )?;
                        let options: Vec<String> = match spec.4 {
                            Input::Appearance => vec!["浅色".into(), "深色".into()],
                            Input::Accent => {
                                ACCENTS.iter().map(|(name, _)| (*name).into()).collect()
                            }
                            Input::Scale => UI_SCALE_OPTIONS
                                .iter()
                                .map(|percent| format!("{percent}%"))
                                .collect(),
                            _ => unreachable!(),
                        };
                        for option in options {
                            let name = win::wide(&option);
                            unsafe {
                                SendMessageW(
                                    input,
                                    CB_ADDSTRING,
                                    None,
                                    Some(LPARAM(name.as_ptr() as isize)),
                                )
                            };
                        }
                        input
                    }
                    kind => {
                        let style = if matches!(kind, Input::Number) {
                            ES_NUMBER
                        } else {
                            ES_AUTOHSCROLL
                        } as u32;
                        let input = control(
                            w!("EDIT"),
                            w!(""),
                            WS_TABSTOP | WS_BORDER | WINDOW_STYLE(style),
                            id,
                        )?;
                        unsafe {
                            SendMessageW(
                                input,
                                EDIT_LIMIT,
                                Some(WPARAM(if matches!(kind, Input::Apps) {
                                    2400
                                } else {
                                    96
                                })),
                                None,
                            )
                        };
                        input
                    }
                };
                row.push(Row {
                    note: label(spec.3)?,
                    label: label(spec.2)?,
                    input,
                    section: spec.1,
                    wide: matches!(spec.4, Input::Apps),
                    combo: matches!(spec.4, Input::Appearance | Input::Accent | Input::Scale),
                });
            }
            let form = Box::new(Form {
                hwnd, title: label("常规")?,
                stats: [stat(w!("正在读取储存用量…"))?, stat(w!(""))?, stat(w!(""))?],
                usage_fill: Cell::new(None),
                about: label(&format!(
                    "RookieClip {}\r\nWindows x64 · 原生界面 · SQLite\r\n设备同步使用 Tailscale 与双向认证 TLS。",
                    env!("CARGO_PKG_VERSION")))?,
                row, save: button(w!("保存设置"), SAVE)?, compact: button(w!("压缩数据库"), COMPACT)?,
                clear: button(w!("清空历史"), CLEAR)?, folder: button(w!("打开数据目录"), FOLDER)?,
                project: button(w!("项目主页"), PROJECT)?, status: label("")?,
                section: Cell::new(GENERAL), scroll: Cell::new(0), limit: Cell::new(0), fonts: Cell::new([HFONT::default();3]),
            });
            let (jobs, job_rx) = mpsc::channel();
            let (reply_tx, replies) = mpsc::channel();
            let worker_path = path.clone();
            let live = shared.clone();
            let worker = thread::Builder::new()
                .name("preferences-ui".into())
                .spawn(move || worker(worker_path, live, job_rx, reply_tx))?;
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&*form as *const Form) as isize) };
            form.set_fonts();
            Ok(Self {
                hwnd,
                form,
                path,
                shared,
                jobs,
                worker: Some(worker),
                replies,
                stats_at: None,
                pending: false,
            })
        };
        let result = create();
        if result.is_err() {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        result
    }

    pub fn open(&mut self, section: usize) {
        if self.form.section.get() != section || !unsafe { IsWindowVisible(self.hwnd) }.as_bool() {
            self.form.scroll.set(0);
            self.form.section.set(section);
            win::set_text(
                self.form.title,
                ["常规", "储存", "隐私", "关于"][section - GENERAL],
            );
            let current = self.shared.read().unwrap().clone();
            self.populate(&current);
            if section == STORAGE {
                self.stats_at = None;
            }
        }
        self.form.relayout();
    }

    pub fn command(&mut self, word: usize) {
        if word >> 16 != BN_CLICKED as usize || self.pending {
            return;
        }
        let job = match (word & 0xffff) as i32 {
            SAVE => match self.draft() {
                Ok(preferences) => {
                    let old = self.shared.read().unwrap();
                    let trims_history = preferences.history_entries < old.history_entries
                        || preferences.history_mib < old.history_mib
                        || preferences.retention_days < old.retention_days;
                    drop(old);
                    if trims_history
                        && unsafe {
                            MessageBoxW(
                                Some(self.hwnd),
                                w!("降低保留上限可能清理旧记录。保存设置？"),
                                w!("确认保留设置"),
                                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                            )
                        } != IDYES
                    {
                        return;
                    }
                    Job::Save(Box::new(preferences))
                }
                Err(error) => {
                    win::set_text(self.form.status, &error.to_string());
                    return;
                }
            },
            COMPACT => Job::History(HistoryAction::Compact),
            CLEAR => {
                if unsafe {
                    MessageBoxW(
                        Some(self.hwnd),
                        w!("清空这个设备上的剪贴板历史？历史记录无法恢复。"),
                        w!("清空历史"),
                        MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                    )
                } != IDYES
                {
                    return;
                }
                Job::History(HistoryAction::Clear)
            }
            FOLDER => {
                if let Some(folder) = self.path.parent() {
                    self.open_path(&folder.to_string_lossy());
                }
                return;
            }
            PROJECT => {
                self.open_path(env!("CARGO_PKG_REPOSITORY"));
                return;
            }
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
            let _ = unsafe { EnableWindow(self.form.save, false) };
            win::set_text(self.form.status, "正在处理…");
        }
    }

    fn open_path(&self, target: &str) {
        let path = win::wide(target);
        let result = unsafe {
            ShellExecuteW(
                Some(self.hwnd),
                w!("open"),
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if result.0 as isize <= 32 {
            win::set_text(self.form.status, "无法打开目标");
        }
    }

    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        while let Ok(reply) = self.replies.try_recv() {
            match reply {
                Reply::Saved(result) => {
                    self.pending = false;
                    let _ = unsafe { EnableWindow(self.form.save, true) };
                    match result {
                        Ok(pref) => {
                            self.populate(&pref);
                            win::set_text(self.form.status, "已保存");
                            changed = true;
                            self.stats_at = None;
                        }
                        Err(error) => win::set_text(self.form.status, &error),
                    }
                }
                Reply::Startup(result) => {
                    self.pending = false;
                    let _ = unsafe { EnableWindow(self.form.save, true) };
                    match result {
                        Ok(enabled) => {
                            unsafe {
                                SendMessageW(
                                    self.control(Login),
                                    BM_SETCHECK,
                                    Some(WPARAM(usize::from(enabled))),
                                    None,
                                )
                            };
                            win::set_text(
                                self.form.status,
                                if enabled {
                                    "已开启开机自启动"
                                } else {
                                    "已关闭开机自启动"
                                },
                            );
                            changed = true;
                        }
                        Err(error) => {
                            win::set_text(self.form.status, &error);
                            let message = win::wide(&error);
                            let _ = unsafe {
                                MessageBoxW(
                                    Some(win::root(self.hwnd)),
                                    PCWSTR(message.as_ptr()),
                                    w!("无法更改开机自启动"),
                                    MB_OK | MB_ICONERROR,
                                )
                            };
                        }
                    }
                }
                Reply::History(result) => {
                    self.pending = false;
                    let _ = unsafe { EnableWindow(self.form.save, true) };
                    changed = result.is_ok();
                    win::set_text(
                        self.form.status,
                        &result.err().unwrap_or_else(|| "已完成".into()),
                    );
                    self.stats_at = None;
                }
                Reply::Usage(result) => {
                    self.form.update_usage(result, &self.shared.read().unwrap());
                }
            }
        }
        if self.form.section.get() == STORAGE
            && unsafe { IsWindowVisible(self.hwnd) }.as_bool()
            && self
                .stats_at
                .is_none_or(|t| t.elapsed() > Duration::from_secs(4))
        {
            let _ = self.jobs.send(Job::Usage);
            self.stats_at = Some(Instant::now());
        }
        changed
    }

    pub fn refresh_theme(&self) {
        win::invalidate_family(self.hwnd);
    }

    pub fn refresh_scale(&self) {
        self.form.set_fonts();
        self.form.relayout();
    }

    pub fn remember_quick_size(&self, size: (i32, i32)) {
        let _ = self.jobs.send(Job::QuickSize(size));
    }

    fn control(&self, field: Field) -> HWND {
        self.form.row[field as usize].input
    }

    fn populate(&self, p: &Preferences) {
        for (field, value) in [
            (Login, p.start_on_login),
            (Hidden, p.start_hidden),
            (CopyLatest, p.copy_latest_on_tray_open),
            (QuickClick, p.quick_click_to_copy),
            (Top, p.always_on_top),
            (SaveImages, p.save_images),
            (SaveFiles, p.save_files),
            (SyncImages, p.sync_images),
            (SyncFiles, p.sync_files),
            (Mask, p.hide_sensitive),
            (Local, p.keep_sensitive_local),
            (Managers, p.ignore_password_managers),
            (Duplicates, p.ignore_duplicates),
            (Private, p.private_mode),
        ] {
            unsafe {
                SendMessageW(
                    self.control(field),
                    BM_SETCHECK,
                    Some(WPARAM(usize::from(value))),
                    None,
                )
            };
        }
        for (field, value) in [
            (Days, p.retention_days),
            (Count, p.history_entries),
            (Space, p.history_mib),
            (ImageSize, p.image_mib),
            (HistoryFileSize, p.file_history_mib),
            (FileTransfer, p.file_sync_mib),
            (Short, p.min_text_chars),
        ] {
            win::set_text(self.control(field), &value.to_string());
        }
        win::set_text(self.control(Hotkey), &p.hotkey);
        win::set_text(self.control(Apps), &p.ignored_apps.join(", "));
        let accent = ACCENTS
            .iter()
            .position(|(_, color)| *color == p.accent_rgb)
            .unwrap_or(0);
        let scale = UI_SCALE_OPTIONS
            .iter()
            .position(|&percent| percent == p.ui_scale_percent)
            .unwrap_or(1);
        for (field, index) in [
            (
                Appearance,
                usize::from(p.appearance == rookieclip_core::config::Appearance::Dark),
            ),
            (Accent, accent),
            (UiScale, scale),
        ] {
            unsafe { SendMessageW(self.control(field), CB_SETCURSEL, Some(WPARAM(index)), None) };
        }
    }

    fn draft(&self) -> rookieclip_core::Result<Preferences> {
        let mut p = self.shared.read().unwrap().clone();
        let checked =
            |field| unsafe { SendMessageW(self.control(field), BM_GETCHECK, None, None) }.0 == 1;
        let combo = |field| {
            unsafe { SendMessageW(self.control(field), CB_GETCURSEL, None, None) }
                .0
                .max(0) as usize
        };
        let number = |field: Field| {
            win::text(self.control(field))
                .trim()
                .parse::<u32>()
                .map_err(|_| io::Error::other(format!("{}需要填写整数", SPECS[field as usize].2)))
        };
        match self.form.section.get() {
            GENERAL => {
                p.start_on_login = checked(Login);
                p.start_hidden = checked(Hidden);
                p.copy_latest_on_tray_open = checked(CopyLatest);
                p.quick_click_to_copy = checked(QuickClick);
                p.ui_scale_percent = UI_SCALE_OPTIONS
                    .get(combo(UiScale))
                    .copied()
                    .unwrap_or(DEFAULT_UI_SCALE);
                p.always_on_top = checked(Top);
                p.hotkey = win::text(self.control(Hotkey)).trim().to_owned();
                super::parse_hotkey(&p.hotkey)
                    .map_err(|_| io::Error::other("快捷键格式无效，例如 Alt+Shift+V"))?;
                p.appearance = if combo(Appearance) == 1 {
                    rookieclip_core::config::Appearance::Dark
                } else {
                    rookieclip_core::config::Appearance::Light
                };
                p.accent_rgb = ACCENTS[combo(Accent).min(ACCENTS.len() - 1)].1;
            }
            STORAGE => {
                p.retention_days = number(Days)?;
                p.history_entries = number(Count)?;
                p.history_mib = number(Space)?;
                p.save_images = checked(SaveImages);
                p.image_mib = number(ImageSize)?;
                p.save_files = checked(SaveFiles);
                p.file_history_mib = number(HistoryFileSize)?;
                p.sync_images = checked(SyncImages);
                p.sync_files = checked(SyncFiles);
                p.file_sync_mib = number(FileTransfer)?;
            }
            PRIVACY => {
                p.hide_sensitive = checked(Mask);
                p.keep_sensitive_local = checked(Local);
                p.ignore_password_managers = checked(Managers);
                p.ignored_apps = win::text(self.control(Apps))
                    .split([',', '，', ';', '；'])
                    .map(str::to_owned)
                    .collect();
                p.ignore_duplicates = checked(Duplicates);
                p.min_text_chars = number(Short)?;
                p.private_mode = checked(Private);
            }
            _ => {}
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
        let _ = unsafe { DestroyWindow(self.hwnd) };
        for font in self
            .form
            .fonts
            .get()
            .into_iter()
            .filter(|font| !font.is_invalid())
        {
            let _ = unsafe { DeleteObject(font.into()) };
        }
    }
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

fn set_startup(prefs: &Preferences) -> rookieclip_core::Result<()> {
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let name = w!("RookieClip");
    if prefs.start_on_login {
        let exe = std::env::current_exe()?;
        let mode = if prefs.start_hidden {
            "--panel"
        } else {
            "--ui"
        };
        let bytes = win::wide(&format!("\"{}\" {mode}", exe.display()));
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

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let form = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Form).as_ref();
    match msg {
        WM_COMMAND => {
            let _ = PostMessageW(Some(hwnd), win::COMMAND, wparam, lparam);
        }
        WM_SIZE if form.is_some() => form.unwrap().relayout(),
        WM_DPICHANGED_AFTERPARENT if form.is_some() => {
            let f = form.unwrap();
            f.set_fonts();
            f.relayout();
        }
        WM_VSCROLL | WM_MOUSEWHEEL if form.is_some() => {
            let f = form.unwrap();
            let old = f.scroll.get();
            let next = if msg == WM_MOUSEWHEEL {
                old - i32::from((wparam.0 >> 16) as i16) / 2
            } else {
                win::scrollbar_target(hwnd, wparam.0, old, win::client_size(hwnd).1 - 100)
            };
            let next = next.clamp(0, f.limit.get());
            if next != old {
                f.scroll.set(next);
                f.relayout();
            }
        }
        WM_DRAWITEM if form.is_some() && lparam.0 != 0 => {
            let f = form.unwrap();
            let item = &*(lparam.0 as *const DRAWITEMSTRUCT);
            let style = if item.CtlID as i32 == SAVE {
                theme::Button::Accent
            } else {
                theme::Button::Normal
            };
            theme::button(hwnd, item, f.fonts.get()[1], style, theme::Theme::system());
            return LRESULT(1);
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX => {
            let colors = theme::Theme::system();
            let dc = HDC(wparam.0 as *mut _);
            let stats = form.is_some_and(|f| f.stats.contains(&HWND(lparam.0 as *mut _)));
            let background = if matches!(msg, WM_CTLCOLORSTATIC | WM_CTLCOLORBTN) && !stats {
                colors.base
            } else {
                colors.paper
            };
            SetTextColor(dc, colors.text);
            SetBkColor(dc, background);
            SetDCBrushColor(dc, background);
            return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let colors = theme::Theme::system();
            theme::fill(dc, ps.rcPaint, colors.base);
            if let Some(f) = form.filter(|f| f.section.get() == STORAGE) {
                f.paint_storage(dc, colors);
            }
            let _ = EndPaint(hwnd, &ps);
        }
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    LRESULT(0)
}
