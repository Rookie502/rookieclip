use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rookieclip_core::discovery::tailscale;
use rookieclip_core::storage::History;
use rookieclip_core::Result;
use slint::{ComponentHandle, VecModel};

use super::{DeviceRow, ManagerWindow, PairingStep, SyncUi, Work};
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
        invitation_open: Arc<AtomicBool>,
    },
}

enum Update {
    Devices(std::result::Result<Discovery, String>),
    Invitation(String),
    Check(String),
    PairFinished {
        message: String,
        peer: Option<String>,
    },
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

#[cfg(target_os = "macos")]
fn authorize_sync(path: &Path, report: &Report) -> std::result::Result<(), String> {
    History::open(path)
        .and_then(|history| rookieclip_core::transport::authorize_identity(&history))
        .map_err(|error| {
            *report.lock().unwrap() = State::failed(&error);
            sync::describe(&error)
        })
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
                #[cfg(target_os = "macos")]
                let authorization =
                    if enable && matches!(*report.lock().unwrap(), State::IdentityAuthorization) {
                        authorize_sync(&path, &report)
                    } else {
                        Ok(())
                    };
                #[cfg(windows)]
                let authorization = Ok(());
                let result = authorization.and_then(|()| set_sync(&requests, enable, true));
                let message = match result {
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
                invitation_open,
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
                        |_, code| {
                            invitation_open.store(true, Ordering::Release);
                            updates
                                .send(Update::Invitation(code.into()))
                                .map_err(io::Error::other)?;
                            Ok(())
                        },
                        || cancelled.load(Ordering::Acquire),
                        |check| {
                            invitation_open.store(false, Ordering::Release);
                            updates
                                .send(Update::Check(check.into()))
                                .map_err(io::Error::other)?;
                            Ok(reply
                                .recv_timeout(Duration::from_secs(110))
                                .unwrap_or(false))
                        },
                    )
                })();
                invitation_open.store(false, Ordering::Release);
                let result = if pair.is_ok() || was_running {
                    set_sync(&requests, true, pair.is_ok())
                } else {
                    Ok(())
                };
                let peer = pair.as_ref().ok().map(|peer| peer.node_id.clone());
                let message = match pair {
                    Ok(peer) => format!("已与 {} 配对", peer.host_name),
                    Err(_) if cancelled.load(Ordering::Acquire) => "已取消配对".into(),
                    Err(error) => pairing_error(&error),
                };
                Update::PairFinished {
                    message: match result {
                        Ok(()) => message,
                        Err(error) => format!("{message}。同步启动失败：{error}"),
                    },
                    peer,
                }
            }
        };
        if updates.send(update).is_err() {
            break;
        }
    }
}

fn pairing_error(error: &rookieclip_core::Error) -> String {
    if let rookieclip_core::Error::Io(error) = error {
        match error.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
                return "配对超时。请重新生成配对码后再试。".into();
            }
            io::ErrorKind::ConnectionRefused => {
                return "无法连接对方。请确认对方已选中本机并生成配对码。".into();
            }
            io::ErrorKind::InvalidData => {
                return "配对校验未通过。请重新生成配对码，并在双方确认校验串一致。".into();
            }
            _ => {}
        }
    }
    format!("配对失败：{}", sync::describe(error))
}

fn pairing_code(input: &str) -> Option<String> {
    let mut code = String::with_capacity(6);
    for ch in input.chars().filter(|ch| !ch.is_whitespace()) {
        match ch {
            '0'..='9' => code.push(ch),
            '０'..='９' => code.push((b'0' + (ch as u32 - '０' as u32) as u8) as char),
            _ => return None,
        }
        if code.len() > 6 {
            return None;
        }
    }
    (code.len() == 6).then_some(code)
}

struct Pairing {
    reply: Sender<bool>,
    cancelled: Arc<AtomicBool>,
    invitation_open: Arc<AtomicBool>,
    copying: Option<Receiver<std::result::Result<(), String>>>,
    joining: bool,
}

pub(super) struct Page {
    ui: ManagerWindow,
    rows: Vec<Device>,
    discovered: Vec<Device>,
    pairing_open: bool,
    reveal_peer: Option<String>,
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
    pub(super) fn update_idle(&self) -> bool {
        !self.busy
            && self.pairing.is_none()
            && !matches!(*self.report.lock().unwrap(), State::Starting)
    }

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
            pairing_open: false,
            reveal_peer: None,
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
        if self.pairing.is_some() {
            return;
        }
        if self.page().get_selection() != index {
            self.reset_pairing_form();
        }
        self.page().set_selection(index);
        self.unpair = None;
        self.page().set_confirm_unpair("".into());
        self.load_alias();
        self.buttons();
    }

    pub fn action(&mut self, name: &str, jobs: &SyncSender<Work>) {
        match name {
            "refresh" => self.request_refresh(),
            "discover" if !self.busy => {
                self.show_pairing(!self.pairing_open);
                if self.pairing_open {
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
                    let name = device.name().to_owned();
                    self.unpair = Some(device.id.clone());
                    #[cfg(target_os = "macos")]
                    {
                        let weak = self.ui.as_weak();
                        if super::platform::confirm(
                            self.ui.window(),
                            &format!("解除与 {name} 的配对？"),
                            "再次同步前需要重新配对。",
                            "解除配对",
                            move |accepted| {
                                if let Some(ui) = weak.upgrade() {
                                    let action = if accepted {
                                        "confirm-unpair"
                                    } else {
                                        "cancel-unpair"
                                    };
                                    ui.global::<SyncUi>().invoke_action(action.into());
                                }
                            },
                        ) {
                            return;
                        }
                    }
                    self.page().set_confirm_unpair(name.into());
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
            "enter-code" if self.page().get_pairing_step() == PairingStep::ChooseRole => {
                self.page().set_pairing_message("".into());
                self.page().set_pairing_step(PairingStep::EnterCode);
            }
            "back-to-roles" if self.page().get_pairing_step() == PairingStep::EnterCode => {
                self.reset_pairing_form();
            }
            "edit-code" if self.page().get_pairing_step() == PairingStep::EnterCode => {
                self.page().set_pairing_message("".into());
            }
            "host" if self.page().get_pairing_step() == PairingStep::ChooseRole => {
                self.start_pairing(true);
            }
            "join" if self.page().get_pairing_step() == PairingStep::EnterCode => {
                self.start_pairing(false);
            }
            "copy-code" => self.copy_code(jobs),
            "confirm" if self.page().get_pairing_step() == PairingStep::Verify => {
                if let Some(pairing) = &self.pairing {
                    if pairing.reply.send(true).is_ok() {
                        self.page().set_pairing_message("".into());
                        self.page().set_pairing_step(PairingStep::AwaitingPeer);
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
        if self.busy {
            return;
        }
        let Some(device) = self
            .selected()
            .filter(|device| device.tailnet_online && !device.paired)
        else {
            return;
        };
        let Some(address) = device.address else {
            return;
        };
        let target = device.name().into();
        let role = if host {
            PairRole::Host
        } else {
            let Some(code) = pairing_code(&self.page().get_code()) else {
                self.page()
                    .set_pairing_message("请输入六位数字配对码".into());
                return;
            };
            PairRole::Join(code)
        };
        let (send, reply) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let invitation_open = Arc::new(AtomicBool::new(false));
        if self
            .actions
            .send(Action::Pair {
                address,
                role,
                reply,
                cancelled: cancelled.clone(),
                invitation_open: invitation_open.clone(),
            })
            .is_ok()
        {
            self.pairing = Some(Pairing {
                reply: send,
                cancelled,
                invitation_open,
                copying: None,
                joining: !host,
            });
            self.busy = true;
            self.page().set_pairing_target(target);
            self.page().set_code("".into());
            self.page().set_pairing_step(PairingStep::Connecting);
            self.page().set_pairing_message(
                if host {
                    "正在生成配对码…"
                } else {
                    "正在连接对方…"
                }
                .into(),
            );
        } else {
            self.page()
                .set_pairing_message("配对服务已停止，请重新启动 RookieClip。".into());
        }
    }

    fn copy_code(&mut self, jobs: &SyncSender<Work>) {
        if self.page().get_pairing_step() != PairingStep::Invitation {
            return;
        }
        let code = self.page().get_pairing_value().into();
        let Some(pairing) = &mut self.pairing else {
            return;
        };
        if !pairing.invitation_open.load(Ordering::Acquire) || pairing.copying.is_some() {
            return;
        }
        let (reply, result) = mpsc::channel();
        if jobs
            .try_send(Work::CopyPairingCode {
                code,
                available: pairing.invitation_open.clone(),
                clipboard_sequence: rookieclip_core::clipboard::sequence(),
                reply,
            })
            .is_ok()
        {
            pairing.copying = Some(result);
        } else {
            self.page()
                .set_pairing_message("暂时无法复制，请重试。".into());
        }
    }

    fn cancel_pairing(&mut self) {
        if let Some(pairing) = &self.pairing {
            if matches!(
                self.page().get_pairing_step(),
                PairingStep::AwaitingPeer | PairingStep::Cancelling
            ) {
                return;
            }
            pairing.cancelled.store(true, Ordering::Release);
            pairing.invitation_open.store(false, Ordering::Release);
            let _ = pairing.reply.send(false);
            self.page().set_pairing_value("".into());
            self.page().set_pairing_message("正在取消配对…".into());
            self.page().set_pairing_step(PairingStep::Cancelling);
            self.buttons();
        }
    }

    fn show_pairing(&mut self, open: bool) {
        self.pairing_open = open;
        self.page().set_pairing_open(open);
        self.page().set_message("".into());
        self.page().set_selection(-1);
        self.unpair = None;
        self.page().set_confirm_unpair("".into());
        self.reset_pairing_form();
        self.render_rows();
    }

    fn reset_pairing_form(&self) {
        let page = self.page();
        page.set_code("".into());
        page.set_pairing_value("".into());
        page.set_pairing_message("".into());
        page.set_pairing_step(PairingStep::SelectDevice);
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
                Update::Invitation(code) => {
                    if self
                        .pairing
                        .as_ref()
                        .is_some_and(|pairing| pairing.invitation_open.load(Ordering::Acquire))
                    {
                        self.page().set_pairing_value(code.into());
                        self.page().set_pairing_message("".into());
                        self.page().set_pairing_step(PairingStep::Invitation);
                    }
                }
                Update::Check(check) => {
                    if self
                        .pairing
                        .as_ref()
                        .is_some_and(|pairing| !pairing.cancelled.load(Ordering::Acquire))
                    {
                        self.page().set_pairing_value(check.into());
                        self.page().set_pairing_message("".into());
                        self.page().set_pairing_step(PairingStep::Verify);
                    }
                }
                Update::PairFinished { message, peer } => {
                    self.busy = false;
                    let retry_join = self.pairing.take().is_some_and(|pairing| {
                        pairing.joining && !pairing.cancelled.load(Ordering::Acquire)
                    });
                    self.reset_pairing_form();
                    if let Some(peer) = peer {
                        self.reveal_peer = Some(peer);
                        self.show_pairing(false);
                        self.page().set_message(message.into());
                    } else {
                        if retry_join {
                            self.page().set_pairing_step(PairingStep::EnterCode);
                        }
                        self.page().set_pairing_message(message.into());
                    }
                    self.request_refresh();
                }
                Update::Finished(text) => {
                    self.busy = false;
                    self.page().set_message(text.into());
                    self.request_refresh();
                }
                Update::SettingsFinished(text) => {
                    self.busy = false;
                    self.page().set_settings_status(text.into());
                }
            }
        }
        let copy_result = self.pairing.as_mut().and_then(|pairing| {
            let result = match pairing.copying.as_ref()?.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => Err("暂时无法复制，请重试。".into()),
            };
            pairing.copying = None;
            Some(result)
        });
        if let Some(result) = copy_result {
            if self.page().get_pairing_step() == PairingStep::Invitation {
                self.page().set_pairing_message(
                    result.err().unwrap_or_else(|| "配对码已复制".into()).into(),
                );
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
        if self.discovered != discovery.devices || self.reveal_peer.is_some() {
            self.discovered = discovery.devices;
            self.render_rows();
        }
    }

    fn render_rows(&mut self) {
        let selected = self.selected().map(|device| device.id.clone());
        self.rows = self
            .discovered
            .iter()
            .filter(|device| device.paired != self.pairing_open)
            .cloned()
            .collect();
        let position = |id: &str| self.rows.iter().position(|device| device.id == id);
        let next = self.reveal_peer.as_deref().and_then(position);
        if next.is_some() {
            self.reveal_peer = None;
        }
        let next = next.or_else(|| selected.as_deref().and_then(position));
        let next = if self.pairing_open {
            next
        } else {
            next.or_else(|| self.rows.iter().position(|device| device.online))
                .or_else(|| (!self.rows.is_empty()).then_some(0))
        };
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
                        online: device.online || (!device.paired && device.tailnet_online),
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
        if self.pairing_open
            && self.pairing.is_none()
            && selected.as_ref() != self.selected().map(|device| &device.id)
        {
            self.reset_pairing_form();
        }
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
            #[cfg(target_os = "macos")]
            State::IdentityAuthorization => (
                "同步需要一次钥匙串授权".into(),
                "请为 RookieClip Identity Host 选择「始终允许」，现有配对会继续使用。".into(),
                "授权同步",
            ),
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
        let step = page.get_pairing_step();
        if self.pairing_open && pair.is_none() {
            if let Some(device) = self
                .selected()
                .filter(|device| device.tailnet_online && device.address.is_some())
            {
                page.set_pairing_target(device.name().into());
                if step != PairingStep::EnterCode {
                    page.set_pairing_step(PairingStep::ChooseRole);
                }
            } else {
                page.set_pairing_target("".into());
                page.set_pairing_step(PairingStep::SelectDevice);
            }
        }
        page.set_device_selection_enabled(pair.is_none());
        page.set_code_ready(
            step == PairingStep::EnterCode && pairing_code(&page.get_code()).is_some(),
        );
        page.set_can_copy_code(pair.is_some_and(|pair| {
            step == PairingStep::Invitation
                && pair.invitation_open.load(Ordering::Acquire)
                && pair.copying.is_none()
        }));
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.cancel_pairing();
    }
}

#[cfg(test)]
mod tests {
    use super::{pairing_code, sync_online};
    use std::net::TcpListener;

    #[test]
    fn pasted_pairing_code_keeps_leading_zeroes_and_rejects_non_digits() {
        assert_eq!(pairing_code(" ０38 471\n").as_deref(), Some("038471"));
        for invalid in ["03847", "0384712", "03x471"] {
            assert!(pairing_code(invalid).is_none());
        }
    }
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
