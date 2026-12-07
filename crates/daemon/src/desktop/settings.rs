use std::collections::BTreeMap;
use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rookieclip_core::discovery::tailscale;
use rookieclip_core::storage::History;
use rookieclip_core::Result;
use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, WPARAM};
use windows::Win32::System::SystemServices::{SS_CENTER, SS_ENDELLIPSIS};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::win;
use crate::sync::{self, PairRole, Report, State};

const DEVICES: i32 = 201;
const REFRESH: i32 = 202;
const HOST: i32 = 203;
const JOIN: i32 = 204;
const CODE: i32 = 205;
const CONFIRM: i32 = 206;
const CANCEL: i32 = 207;
const TOGGLE: i32 = 208;
const NOTICE: i32 = 210;
const SYNC_STATUS: i32 = 211;
const DISCOVER: i32 = 212;
const ALIAS: i32 = 213;
const RENAME: i32 = 214;
const UNPAIR: i32 = 215;
const REFRESH_RATE: Duration = Duration::from_secs(5);
const EDIT_LIMIT: u32 = 0x00c5;

#[derive(Clone, PartialEq, Eq)]
struct Device {
    id: String,
    host_name: String,
    alias: Option<String>,
    address: Option<Ipv4Addr>,
    online: bool,
    paired: bool,
}

impl Device {
    fn name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.host_name)
    }
}

struct Discovery {
    local: std::result::Result<Ipv4Addr, String>,
    name: String,
    devices: Vec<Device>,
}

fn discover(path: &Path) -> Result<Discovery> {
    let labels = History::device_labels(path)?;
    let mut updates = Vec::new();
    let mut devices: BTreeMap<_, _> = History::read_paired_peers(path)?
        .into_iter()
        .map(|peer| {
            let label = labels.iter().find(|label| label.node_id == peer.node_id);
            let device = Device {
                id: peer.node_id.clone(),
                host_name: label.map_or_else(|| "未知设备".into(), |label| label.host_name.clone()),
                alias: label.and_then(|label| label.alias.clone()),
                address: None,
                online: false,
                paired: true,
            };
            (peer.node_id, device)
        })
        .collect();

    let mut name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "本机".into());
    let local = match tailscale::read_status() {
        Ok(status) => {
            let local = status.local_address();
            if let Some(node) = &status.this_node {
                if !node.host_name.is_empty() {
                    name.clone_from(&node.host_name);
                }
            }
            if let Some(nodes) = status.peers {
                for node in nodes.values() {
                    let Some(address) = node.ipv4().filter(|ip| tailscale::is_tailnet_ipv4(*ip))
                    else {
                        continue;
                    };
                    if node.id.is_empty() || (!node.online && !devices.contains_key(&node.id)) {
                        continue;
                    }
                    let paired = devices.contains_key(&node.id);
                    let old = devices.get(&node.id);
                    let alias = old.and_then(|device| device.alias.clone());
                    if old.is_some_and(|device| device.host_name != node.host_name) {
                        updates.push((node.id.clone(), node.host_name.clone()));
                    }
                    devices.insert(
                        node.id.clone(),
                        Device {
                            id: node.id.clone(),
                            host_name: node.host_name.clone(),
                            alias,
                            address: Some(address),
                            online: node.online && local.is_ok(),
                            paired,
                        },
                    );
                }
            }
            local.map_err(|error| sync::describe(&error))
        }
        Err(error) => Err(sync::describe(&error)),
    };
    if !updates.is_empty() {
        let history = History::open(path)?;
        for (id, host) in updates {
            history.remember_device(&id, &host)?;
        }
    }
    let mut devices: Vec<_> = devices.into_values().collect();
    devices.sort_by(|a, b| {
        b.paired
            .cmp(&a.paired)
            .then_with(|| b.online.cmp(&a.online))
            .then_with(|| a.name().cmp(b.name()))
    });
    Ok(Discovery {
        local,
        name,
        devices,
    })
}

enum Action {
    Refresh,
    Toggle(bool),
    Rename {
        id: String,
        host: String,
        alias: String,
    },
    Unpair(String),
    Pair {
        address: Ipv4Addr,
        role: PairRole,
        reply: Receiver<bool>,
        cancelled: Arc<AtomicBool>,
    },
}

enum Update {
    Devices(std::result::Result<Discovery, String>),
    Invitation(String),
    Check(String),
    Finished(String),
}

fn set_sync(
    requests: &Sender<sync::Request>,
    enable: bool,
    remember: bool,
) -> std::result::Result<(), String> {
    let (done, answer) = mpsc::channel();
    requests
        .send(sync::Request {
            enable,
            remember,
            done,
        })
        .map_err(|_| "剪贴板服务已停止".to_owned())?;
    answer.recv().map_err(|_| "剪贴板服务已停止".to_owned())?
}

fn worker(
    path: PathBuf,
    report: Report,
    requests: Sender<sync::Request>,
    actions: Receiver<Action>,
    updates: Sender<Update>,
) {
    for action in actions {
        let update = match action {
            Action::Refresh => Update::Devices(discover(&path).map_err(|err| err.to_string())),
            Action::Toggle(enable) => {
                let message = match set_sync(&requests, enable, true) {
                    Ok(()) if enable => "已开启同步".into(),
                    Ok(()) => "已关闭同步".into(),
                    Err(error) => format!("无法更改同步状态：{error}"),
                };
                Update::Finished(message)
            }
            Action::Rename { id, host, alias } => {
                let result = History::open(&path)
                    .and_then(|history| history.rename_device(&id, &host, &alias));
                Update::Finished(match result {
                    Ok(()) => "设备备注已保存".into(),
                    Err(error) => format!("无法保存备注：{error}"),
                })
            }
            Action::Unpair(id) => {
                let running = matches!(
                    *report.lock().unwrap(),
                    State::Starting | State::Running(..)
                );
                let result = (|| -> Result<()> {
                    let history = History::open(&path)?;
                    if running {
                        set_sync(&requests, false, false).map_err(io::Error::other)?;
                    }
                    let change = history.unpair(&id);
                    let still_paired = !history.paired_peers()?.is_empty();
                    if running {
                        set_sync(&requests, still_paired, !still_paired)
                            .map_err(io::Error::other)?;
                    }
                    change
                })();
                Update::Finished(match result {
                    Ok(()) => "已解除配对".into(),
                    Err(error) => format!("无法解除配对：{error}"),
                })
            }
            Action::Pair {
                address,
                role,
                reply,
                cancelled,
            } => {
                let was_running = matches!(
                    *report.lock().unwrap(),
                    State::Starting | State::Running(..)
                );
                let pair = (|| -> Result<tailscale::Peer> {
                    if was_running {
                        set_sync(&requests, false, false).map_err(io::Error::other)?;
                    }
                    sync::pair_device(
                        &path,
                        address,
                        role,
                        |peer, code| {
                            updates
                                .send(Update::Invitation(format!(
                                    "配对码  {code}   ·   请在 {} 输入",
                                    peer.host_name
                                )))
                                .map_err(io::Error::other)?;
                            Ok(())
                        },
                        || cancelled.load(Ordering::Acquire),
                        |check| {
                            updates
                                .send(Update::Check(format!(
                                    "校验串  {check}   ·   与对方一致后，双方点击确认"
                                )))
                                .map_err(io::Error::other)?;
                            Ok(reply
                                .recv_timeout(Duration::from_secs(110))
                                .unwrap_or(false))
                        },
                    )
                })();
                let result = if pair.is_ok() || was_running {
                    set_sync(&requests, true, pair.is_ok())
                } else {
                    Ok(())
                };
                let message = match pair {
                    Ok(peer) => format!("已与 {} 配对", peer.host_name),
                    Err(_) if cancelled.load(Ordering::Acquire) => "已取消配对".into(),
                    Err(error) => format!("配对失败：{}", sync::describe(&error)),
                };
                Update::Finished(match result {
                    Ok(()) => message,
                    Err(error) => format!("{message}。同步启动失败：{error}"),
                })
            }
        };
        if updates.send(update).is_err() {
            break;
        }
    }
}

struct Pairing {
    reply: Sender<bool>,
    cancelled: Arc<AtomicBool>,
    checking: bool,
}

pub(super) struct Page {
    pub hwnd: HWND,
    items: win::SettingsControls,
    frame: Box<win::Frame>,
    rows: Vec<Device>,
    discovered: Vec<Device>,
    show_unpaired: bool,
    report: Report,
    actions: Sender<Action>,
    updates: Receiver<Update>,
    pending_refresh: bool,
    busy: bool,
    pairing: Option<Pairing>,
    last_refresh: Option<Instant>,
    last_presentation: (String, String),
}

impl Page {
    pub fn new(
        instance: HINSTANCE,
        owner: HWND,
        path: PathBuf,
        report: Report,
        requests: Sender<sync::Request>,
    ) -> Result<Self> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                win::CLASS,
                w!("RookieClip 设置"),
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
        let create = || -> Result<Self> {
            let control = |class, label, style, id| {
                win::make_control(hwnd, instance, class, label, style, id)
            };
            let label = |label| control(w!("STATIC"), label, WINDOW_STYLE(0), 0);
            let button =
                |label, id| control(w!("BUTTON"), label, WS_TABSTOP | win::OWNER_BUTTON, id);
            let items = win::SettingsControls {
                title: label(w!("设备与同步"))?,
                devices_label: label(w!("已配对设备"))?,
                tailnet: label(w!("正在读取 Tailscale…"))?,
                devices: control(
                    w!("LISTBOX"),
                    w!(""),
                    WS_TABSTOP | WS_VSCROLL | win::OWNER_LIST,
                    DEVICES,
                )?,
                devices_empty: control(
                    w!("STATIC"),
                    w!("暂无已配对设备"),
                    WINDOW_STYLE(SS_CENTER.0),
                    0,
                )?,
                refresh: button(w!("刷新设备"), REFRESH)?,
                discover: button(w!("发现设备"), DISCOVER)?,
                alias: control(w!("EDIT"), w!(""), WS_TABSTOP, ALIAS)?,
                rename: button(w!("保存备注"), RENAME)?,
                unpair: button(w!("解除配对"), UNPAIR)?,
                host: button(w!("生成配对码"), HOST)?,
                code: control(
                    w!("EDIT"),
                    w!(""),
                    WS_TABSTOP | WINDOW_STYLE(ES_NUMBER as u32),
                    CODE,
                )?,
                join: button(w!("加入配对"), JOIN)?,
                confirm: button(w!("确认一致"), CONFIRM)?,
                cancel: button(w!("取消"), CANCEL)?,
                notice: control(
                    w!("STATIC"),
                    w!("选择对方设备。一端生成配对码，另一端输入。"),
                    WINDOW_STYLE(0),
                    NOTICE,
                )?,
                sync_label: label(w!("剪贴板同步"))?,
                pair_label: label(w!("配对设备"))?,
                status: control(
                    w!("STATIC"),
                    w!("同步已关闭"),
                    WINDOW_STYLE(SS_ENDELLIPSIS.0),
                    SYNC_STATUS,
                )?,
                toggle: button(w!("开启同步"), TOGGLE)?,
                activity: label(w!(""))?,
            };
            unsafe { SendMessageW(items.code, EDIT_LIMIT, Some(WPARAM(6)), None) };
            win::cue(items.code, w!("6 位码"));
            unsafe { SendMessageW(items.alias, EDIT_LIMIT, Some(WPARAM(80)), None) };
            win::cue(items.alias, w!("设备备注，留空恢复设备名"));
            let (commands, actions) = mpsc::channel();
            let (updates, events) = mpsc::channel();
            let thread_report = report.clone();
            thread::Builder::new()
                .name("device-settings".into())
                .spawn(move || worker(path, thread_report, requests, actions, updates))?;
            let frame = win::Frame::settings(hwnd, items);
            Ok(Self {
                hwnd,
                items,
                frame,
                rows: Vec::new(),
                discovered: Vec::new(),
                show_unpaired: false,
                report,
                actions: commands,
                updates: events,
                pending_refresh: false,
                busy: false,
                pairing: None,
                last_refresh: None,
                last_presentation: (String::new(), String::new()),
            })
        };
        let page = create();
        if page.is_err() {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        page
    }

    pub fn open(&mut self) {
        let _ = unsafe { ShowWindow(self.hwnd, SW_SHOWNA) };
        self.request_refresh();
        self.present();
    }

    pub fn scroll(&self, message: &MSG) -> bool {
        if message.hwnd == self.items.devices || message.hwnd == self.hwnd {
            return false;
        }
        win::wheel(self.hwnd, message);
        true
    }

    pub fn refresh_theme(&self) {
        self.frame.refresh_theme();
    }

    pub fn refresh_scale(&self) {
        self.frame.refresh_scale();
    }

    pub fn close(&mut self) {
        self.cancel_pairing();
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }

    pub fn command(&mut self, word: usize) {
        let id = (word & 0xffff) as i32;
        let notice = word >> 16;
        if id == DEVICES || id == CODE || id == ALIAS {
            if id == DEVICES {
                self.load_alias();
            }
            self.buttons();
            return;
        }
        if notice != BN_CLICKED as usize {
            return;
        }
        match id {
            REFRESH => self.request_refresh(),
            DISCOVER => {
                self.show_unpaired = !self.show_unpaired;
                self.render_rows();
                if self.show_unpaired {
                    self.request_refresh();
                }
            }
            RENAME if !self.busy => {
                if let Some(device) = self.selected().filter(|device| device.paired) {
                    self.busy = self
                        .actions
                        .send(Action::Rename {
                            id: device.id.clone(),
                            host: device.host_name.clone(),
                            alias: win::text(self.items.alias),
                        })
                        .is_ok();
                }
            }
            UNPAIR if !self.busy => {
                if let Some(device) = self.selected().filter(|device| device.paired) {
                    let message = win::wide(&format!("解除与 {} 的配对？", device.name()));
                    if unsafe {
                        MessageBoxW(
                            Some(self.hwnd),
                            windows::core::PCWSTR(message.as_ptr()),
                            w!("解除配对"),
                            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                        )
                    } == IDYES
                    {
                        self.busy = self.actions.send(Action::Unpair(device.id.clone())).is_ok();
                    }
                }
            }
            HOST | JOIN if !self.busy => self.start_pairing(id == HOST),
            CONFIRM => {
                if let Some(pairing) = &mut self.pairing {
                    if pairing.checking {
                        pairing.checking = false;
                        let _ = pairing.reply.send(true);
                        win::set_text(self.items.notice, "已确认，正在等待对方…");
                    }
                }
            }
            CANCEL => self.cancel_pairing(),
            TOGGLE if !self.busy => {
                let enable = !matches!(*self.report.lock().unwrap(), State::Running(..));
                self.busy = self.actions.send(Action::Toggle(enable)).is_ok();
            }
            _ => {}
        }
        self.buttons();
    }

    fn selected(&self) -> Option<&Device> {
        let index = unsafe { SendMessageW(self.items.devices, LB_GETCURSEL, None, None) }.0;
        usize::try_from(index)
            .ok()
            .and_then(|index| self.rows.get(index))
    }

    fn start_pairing(&mut self, host: bool) {
        let Some(address) = self
            .selected()
            .filter(|device| device.online && !device.paired)
            .and_then(|device| device.address)
        else {
            return;
        };
        let role = if host {
            PairRole::Host
        } else {
            PairRole::Join(win::text(self.items.code))
        };
        let (send, reply) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        if self
            .actions
            .send(Action::Pair {
                address,
                role,
                reply,
                cancelled: cancelled.clone(),
            })
            .is_ok()
        {
            self.pairing = Some(Pairing {
                reply: send,
                cancelled,
                checking: false,
            });
            self.busy = true;
            win::set_text(
                self.items.notice,
                if host {
                    "正在生成配对码…"
                } else {
                    "正在连接对方…"
                },
            );
        }
    }

    fn cancel_pairing(&mut self) {
        if let Some(pairing) = &mut self.pairing {
            pairing.cancelled.store(true, Ordering::Release);
            pairing.checking = false;
            let _ = pairing.reply.send(false);
            win::set_text(self.items.notice, "正在取消配对…");
            self.buttons();
        }
    }

    fn request_refresh(&mut self) {
        if !self.busy && !self.pending_refresh && self.actions.send(Action::Refresh).is_ok() {
            self.pending_refresh = true;
            self.last_refresh = Some(Instant::now());
        }
    }

    pub fn tick(&mut self) {
        while let Ok(update) = self.updates.try_recv() {
            match update {
                Update::Devices(result) => {
                    self.pending_refresh = false;
                    match result {
                        Ok(discovery) => self.render(discovery),
                        Err(error) => {
                            win::set_text(self.items.tailnet, &format!("无法读取设备：{error}"))
                        }
                    }
                }
                Update::Invitation(text) => win::set_text(self.items.notice, &text),
                Update::Check(text) => {
                    if let Some(pairing) = &mut self.pairing {
                        if !pairing.cancelled.load(Ordering::Acquire) {
                            pairing.checking = true;
                            win::set_text(self.items.notice, &text);
                        }
                    }
                }
                Update::Finished(text) => {
                    self.busy = false;
                    if self.pairing.take().is_some() {
                        win::set_text(self.items.code, "");
                    }
                    win::set_text(self.items.notice, &text);
                    self.request_refresh();
                }
            }
        }
        if unsafe { IsWindowVisible(self.hwnd) }.as_bool() {
            if self
                .last_refresh
                .is_none_or(|then| then.elapsed() >= REFRESH_RATE)
            {
                self.request_refresh();
            }
            self.present();
        }
    }

    fn render(&mut self, discovery: Discovery) {
        win::set_text(
            self.items.tailnet,
            &match discovery.local {
                Ok(address) => format!("{}  ·  {address}", discovery.name),
                Err(error) => error,
            },
        );
        if self.discovered == discovery.devices {
            return;
        }
        self.discovered = discovery.devices;
        self.render_rows();
    }

    fn render_rows(&mut self) {
        let selected = self.selected().map(|device| device.id.clone());
        self.rows = self
            .discovered
            .iter()
            .filter(|device| device.paired || self.show_unpaired)
            .cloned()
            .collect();
        let next = selected
            .as_ref()
            .and_then(|id| self.rows.iter().position(|device| &device.id == id))
            .or_else(|| {
                self.rows
                    .iter()
                    .position(|device| device.paired && device.online)
            })
            .or_else(|| (!self.rows.is_empty()).then_some(0));
        self.frame.set_devices(
            self.rows
                .iter()
                .map(|device| win::DeviceRow {
                    name: device.name().to_owned(),
                    address: device
                        .address
                        .map_or_else(|| "暂无地址".into(), |ip| ip.to_string()),
                    online: device.online,
                    paired: device.paired,
                })
                .collect(),
            next,
        );
        if selected.as_ref() != self.selected().map(|device| &device.id) {
            self.load_alias();
        }
        let undiscovered = self
            .discovered
            .iter()
            .filter(|device| !device.paired)
            .count();
        win::set_text(
            self.items.discover,
            &if self.show_unpaired {
                "收起未配对设备".into()
            } else {
                format!("发现设备  ({undiscovered})")
            },
        );
    }

    fn load_alias(&self) {
        let alias = self
            .selected()
            .filter(|device| device.paired)
            .and_then(|device| device.alias.as_deref())
            .unwrap_or("");
        win::set_text(self.items.alias, alias);
    }

    fn device_name(&self, id: &str) -> &str {
        self.discovered
            .iter()
            .find(|device| device.id == id)
            .map_or("已配对设备", Device::name)
    }

    fn present(&mut self) {
        let (status, activity, toggle) = match &*self.report.lock().unwrap() {
            State::Off => ("同步已关闭".into(), String::new(), "开启同步"),
            State::Starting => ("正在启动同步…".into(), String::new(), "正在启动"),
            State::Failed(error) => ("同步未启动".into(), error.clone(), "重试同步"),
            State::Running(address, activity) => {
                let activity = activity.lock().unwrap();
                let sent = activity
                    .sent
                    .as_ref()
                    .map(|(peer, result)| {
                        format!("最近发送到 {}：{result}", self.device_name(peer))
                    })
                    .unwrap_or_else(|| "本次尚无发送记录".into());
                let received = activity
                    .received
                    .as_ref()
                    .map(|peer| format!("最近从 {} 收到剪贴板", self.device_name(peer)))
                    .unwrap_or_else(|| "本次尚无接收记录".into());
                (
                    format!("正在监听  {address}:47820"),
                    format!("{sent}\r\n{received}"),
                    "关闭同步",
                )
            }
        };
        if self.last_presentation != (status.clone(), activity.clone()) {
            win::set_text(self.items.status, &status);
            win::set_text(self.items.activity, &activity);
            win::set_text(self.items.toggle, toggle);
            self.last_presentation = (status, activity);
        }
        self.buttons();
    }

    fn buttons(&self) {
        let available = !self.busy
            && self
                .selected()
                .is_some_and(|device| device.online && !device.paired);
        let paired = !self.busy && self.selected().is_some_and(|device| device.paired);
        let pairing = self.pairing.as_ref();
        let sync_starting = matches!(*self.report.lock().unwrap(), State::Starting);
        let code_valid = {
            let code = win::text(self.items.code);
            code.len() == 6 && code.bytes().all(|byte| byte.is_ascii_digit())
        };
        for (item, enabled) in [
            (self.items.refresh, !self.busy && !self.pending_refresh),
            (self.items.host, available),
            (self.items.join, available && code_valid),
            (self.items.code, available),
            (self.items.discover, !self.busy),
            (self.items.alias, paired),
            (self.items.rename, paired),
            (self.items.unpair, paired),
            (
                self.items.confirm,
                pairing.is_some_and(|pair| pair.checking),
            ),
            (
                self.items.cancel,
                pairing.is_some_and(|pair| !pair.cancelled.load(Ordering::Acquire)),
            ),
            (self.items.toggle, !self.busy && !sync_starting),
        ] {
            let enabled_now = unsafe { IsWindowEnabled(item) }.as_bool();
            if enabled_now != enabled {
                let _ = unsafe { EnableWindow(item, enabled) };
            }
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.cancel_pairing();
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}
