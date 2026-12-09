use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rookieclip_core::discovery::tailscale;
use rookieclip_core::storage::History;
use rookieclip_core::Result;
use slint::{ComponentHandle, VecModel};

use super::{DeviceRow, ManagerWindow, SyncUi};
use crate::sync::{self, PairRole, Report, State};

const REFRESH_RATE: Duration = Duration::from_secs(5);
const PRESENCE_TIMEOUT: Duration = Duration::from_millis(400);

#[derive(Clone, PartialEq, Eq)]
struct Device {
    id: String,
    host_name: String,
    alias: Option<String>,
    address: Option<Ipv4Addr>,
    tailnet_online: bool,
    online: bool,
    paired: bool,
}

impl Device {
    fn name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.host_name)
    }

    fn status(&self) -> &'static str {
        match (self.paired, self.online, self.tailnet_online) {
            (true, true, _) => "已配对 · 在线",
            (true, false, _) => "已配对 · 离线",
            (false, _, true) => "未配对 · Tailscale 在线",
            (false, _, false) => "未配对 · 离线",
        }
    }
}

struct Discovery {
    local: std::result::Result<Ipv4Addr, String>,
    name: String,
    devices: Vec<Device>,
}

fn sync_online(tailnet_online: bool, paired: bool, endpoint: SocketAddr) -> bool {
    tailnet_online && paired && TcpStream::connect_timeout(&endpoint, PRESENCE_TIMEOUT).is_ok()
}

fn discover(path: &Path) -> Result<Discovery> {
    let port = rookieclip_core::config::sync_port()?;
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
                tailnet_online: false,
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
                    let tailnet_online = node.online && local.is_ok();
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
                            tailnet_online,
                            online: sync_online(
                                tailnet_online,
                                paired,
                                sync::endpoint(address, port),
                            ),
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
    Settings(sync::SettingsOperation),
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
    SettingsFinished(String),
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
    preferences: crate::SharedPreferences,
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
            Action::Settings(operation) => Update::SettingsFinished(
                sync::transfer_settings(&path, &preferences, operation)
                    .unwrap_or_else(|error| format!("设置同步失败：{}", sync::describe(&error))),
            ),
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
    ui: ManagerWindow,
    rows: Vec<Device>,
    discovered: Vec<Device>,
    show_unpaired: bool,
    report: Report,
    actions: Sender<Action>,
    updates: Receiver<Update>,
    pending_refresh: bool,
    busy: bool,
    pairing: Option<Pairing>,
    unpair: Option<String>,
    last_refresh: Option<Instant>,
    last_presentation: (String, String),
}

impl Page {
    pub fn new(
        ui: ManagerWindow,
        path: PathBuf,
        report: Report,
        requests: Sender<sync::Request>,
        preferences: crate::SharedPreferences,
    ) -> io::Result<Self> {
        let (actions, work) = mpsc::channel();
        let (updates, replies) = mpsc::channel();
        let worker_report = report.clone();
        thread::Builder::new()
            .name("sync-settings".into())
            .spawn(move || worker(path, worker_report, requests, preferences, work, updates))?;
        ui.global::<SyncUi>().set_local("正在读取本机状态…".into());
        Ok(Self {
            ui,
            rows: Vec::new(),
            discovered: Vec::new(),
            show_unpaired: false,
            report,
            actions,
            updates: replies,
            pending_refresh: false,
            busy: false,
            pairing: None,
            unpair: None,
            last_refresh: None,
            last_presentation: (String::new(), String::new()),
        })
    }

    fn page(&self) -> SyncUi<'_> {
        self.ui.global::<SyncUi>()
    }

    pub fn open(&mut self) {
        self.request_refresh();
        self.present();
    }

    pub fn select(&mut self, index: i32) {
        self.page().set_selection(index);
        self.unpair = None;
        self.page().set_confirm_unpair("".into());
        self.load_alias();
        self.buttons();
    }

    pub fn action(&mut self, name: &str) {
        match name {
            "refresh" => self.request_refresh(),
            "discover" if !self.busy => {
                self.show_unpaired = !self.show_unpaired;
                self.render_rows();
                if self.show_unpaired {
                    self.request_refresh();
                }
            }
            "alias" if !self.busy => {
                if let Some(device) = self.selected().filter(|device| device.paired) {
                    self.busy = self
                        .actions
                        .send(Action::Rename {
                            id: device.id.clone(),
                            host: device.host_name.clone(),
                            alias: self.page().get_alias().into(),
                        })
                        .is_ok();
                }
            }
            "unpair" if !self.busy => {
                if let Some(device) = self.selected().filter(|device| device.paired) {
                    let name = device.name().into();
                    self.unpair = Some(device.id.clone());
                    self.page().set_confirm_unpair(name);
                }
            }
            "cancel-unpair" => {
                self.unpair = None;
                self.page().set_confirm_unpair("".into());
            }
            "confirm-unpair" if !self.busy => {
                if let Some(id) = self.unpair.take() {
                    self.page().set_confirm_unpair("".into());
                    self.busy = self.actions.send(Action::Unpair(id)).is_ok();
                }
            }
            "host" | "join" if !self.busy => self.start_pairing(name == "host"),
            "confirm" => {
                if let Some(pairing) = &mut self.pairing {
                    if pairing.checking {
                        pairing.checking = false;
                        let _ = pairing.reply.send(true);
                        self.page().set_message("已确认，正在等待对方…".into());
                    }
                }
            }
            "cancel" => self.cancel_pairing(),
            "toggle" if !self.busy => {
                let enable = !matches!(*self.report.lock().unwrap(), State::Running(..));
                self.busy = self.actions.send(Action::Toggle(enable)).is_ok();
            }
            "pull-settings" if !self.busy => {
                if let Some(device) = self.selected().filter(|device| device.paired) {
                    self.request_settings(
                        sync::SettingsOperation::Pull(device.id.clone()),
                        "正在拉取设置…",
                    );
                }
            }
            "push-settings" if !self.busy && self.discovered.iter().any(|device| device.paired) => {
                self.request_settings(
                    sync::SettingsOperation::PushAll,
                    "正在向已配对设备同步设置…",
                );
            }
            _ => {}
        }
        self.buttons();
    }

    fn selected(&self) -> Option<&Device> {
        let index = usize::try_from(self.page().get_selection()).ok()?;
        self.rows.get(index)
    }

    fn request_settings(&mut self, operation: sync::SettingsOperation, message: &str) {
        if self.actions.send(Action::Settings(operation)).is_ok() {
            self.busy = true;
            self.page().set_settings_status(message.into());
        }
    }

    fn start_pairing(&mut self, host: bool) {
        let Some(address) = self
            .selected()
            .filter(|device| device.tailnet_online && !device.paired)
            .and_then(|device| device.address)
        else {
            return;
        };
        let role = if host {
            PairRole::Host
        } else {
            let code = self.page().get_code();
            if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
                self.page().set_message("请输入六位数字配对码".into());
                return;
            }
            PairRole::Join(code.into())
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
            self.page().set_message(
                if host {
                    "正在生成配对码…"
                } else {
                    "正在连接对方…"
                }
                .into(),
            );
        }
    }

    fn cancel_pairing(&mut self) {
        if let Some(pairing) = &mut self.pairing {
            pairing.cancelled.store(true, Ordering::Release);
            pairing.checking = false;
            let _ = pairing.reply.send(false);
            self.page().set_message("正在取消配对…".into());
            self.buttons();
        }
    }

    fn request_refresh(&mut self) {
        if !self.busy && !self.pending_refresh && self.actions.send(Action::Refresh).is_ok() {
            self.pending_refresh = true;
            self.last_refresh = Some(Instant::now());
        }
    }

    pub fn tick(&mut self, visible: bool) {
        while let Ok(update) = self.updates.try_recv() {
            match update {
                Update::Devices(result) => {
                    self.pending_refresh = false;
                    match result {
                        Ok(discovery) => self.render(discovery),
                        Err(error) => self
                            .page()
                            .set_local(format!("无法读取设备：{error}").into()),
                    }
                }
                Update::Invitation(text) => self.page().set_message(text.into()),
                Update::Check(text) => {
                    if let Some(pairing) = &mut self.pairing {
                        if !pairing.cancelled.load(Ordering::Acquire) {
                            pairing.checking = true;
                            self.page().set_message(text.into());
                        }
                    }
                }
                Update::Finished(text) => {
                    self.busy = false;
                    if self.pairing.take().is_some() {
                        self.page().set_code("".into());
                    }
                    self.page().set_message(text.into());
                    self.request_refresh();
                }
                Update::SettingsFinished(text) => {
                    self.busy = false;
                    self.page().set_settings_status(text.into());
                }
            }
        }
        if visible {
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
        self.page().set_local(
            match discovery.local {
                Ok(address) => format!("{}  ·  {address}", discovery.name),
                Err(error) => error,
            }
            .into(),
        );
        if self.discovered != discovery.devices {
            self.discovered = discovery.devices;
            self.render_rows();
        }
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
        self.page().set_devices(
            Rc::new(VecModel::from(
                self.rows
                    .iter()
                    .map(|device| DeviceRow {
                        name: device.name().into(),
                        address: device
                            .address
                            .map_or_else(|| "暂无地址".into(), |ip| ip.to_string().into()),
                        status: device.status().into(),
                        online: device.online,
                        paired: device.paired,
                    })
                    .collect::<Vec<_>>(),
            ))
            .into(),
        );
        let previous = self.page().get_selection();
        let next = next.map_or(-1, |index| index as i32);
        self.page().set_selection(next);
        if previous != next || selected.as_ref() != self.selected().map(|device| &device.id) {
            self.load_alias();
        }
        let count = self
            .discovered
            .iter()
            .filter(|device| !device.paired)
            .count();
        self.page().set_discovery_label(if self.show_unpaired {
            "收起未配对设备".into()
        } else {
            format!("发现设备 ({count})").into()
        });
    }

    fn load_alias(&self) {
        self.page().set_alias(
            self.selected()
                .filter(|device| device.paired)
                .and_then(|device| device.alias.as_deref())
                .unwrap_or_default()
                .into(),
        );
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
                    format!("正在监听  {address}"),
                    format!("{sent}\n{received}"),
                    "关闭同步",
                )
            }
        };
        if self.last_presentation != (status.clone(), activity.clone()) {
            self.page().set_status(status.clone().into());
            self.page().set_activity(activity.clone().into());
            self.page().set_toggle_label(toggle.into());
            self.page().set_syncing(toggle == "关闭同步");
            self.last_presentation = (status, activity);
        }
        self.buttons();
    }

    fn buttons(&self) {
        let page = self.page();
        let pair = self.pairing.as_ref();
        let starting = matches!(*self.report.lock().unwrap(), State::Starting);
        page.set_can_discover(!self.busy);
        page.set_can_refresh(!self.busy && !self.pending_refresh);
        page.set_can_toggle(!self.busy && !starting);
        page.set_can_manage(!self.busy && self.selected().is_some_and(|device| device.paired));
        page.set_can_pull_settings(
            !self.busy && self.selected().is_some_and(|device| device.paired),
        );
        page.set_can_push_settings(
            !self.busy && self.discovered.iter().any(|device| device.paired),
        );
        page.set_can_pair(
            !self.busy
                && self
                    .selected()
                    .is_some_and(|device| device.tailnet_online && !device.paired),
        );
        page.set_can_confirm(pair.is_some_and(|pair| pair.checking));
        page.set_can_cancel(pair.is_some_and(|pair| !pair.cancelled.load(Ordering::Acquire)));
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.cancel_pairing();
    }
}

#[cfg(test)]
mod tests {
    use super::sync_online;
    use std::net::TcpListener;

    #[test]
    fn paired_device_requires_tailnet_and_a_running_sync_listener() -> std::io::Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        assert!(sync_online(true, true, address));
        assert!(!sync_online(false, true, address));
        assert!(!sync_online(true, false, address));
        drop(listener);
        assert!(!sync_online(true, true, address));
        Ok(())
    }
}
