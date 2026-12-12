mod settings;

use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rookieclip_core::clipboard::{self, CaptureControl};
use rookieclip_core::config::sync_port;
use rookieclip_core::discovery::tailscale::{self, Peer, Status};
use rookieclip_core::storage::{History, PairedPeer};
use rookieclip_core::transport::{
    self, ClipboardPayload, ClipboardReceiver, FileCache, TransferLimits,
};
use rookieclip_core::Result;

use super::{CaptureEvent, SharedPreferences};

pub(crate) use settings::{transfer_settings, SettingsOperation};

pub(super) fn describe(error: &rookieclip_core::Error) -> String {
    match error {
        #[cfg(windows)]
        rookieclip_core::Error::TailscaleAccessDenied => {
            "当前进程无法读取 Tailscale。请退出 RookieClip，再从管理员 PowerShell 启动。".into()
        }
        rookieclip_core::Error::TailscaleMissing => {
            "未找到 Tailscale 客户端。请安装并登录后刷新设备。".into()
        }
        rookieclip_core::Error::TailscaleFailed(_) | rookieclip_core::Error::TailscaleParse(_) => {
            tracing::warn!(%error, "could not read Tailscale status");
            "无法读取 Tailscale 状态。请确认 Tailscale 正在运行并已登录，再刷新设备。".into()
        }
        #[cfg(target_os = "macos")]
        rookieclip_core::Error::MacIdentityAuthorizationRequired => {
            "请授权 RookieClip Identity Host 访问钥匙串，并选择「始终允许」。".into()
        }
        #[cfg(target_os = "macos")]
        rookieclip_core::Error::MacIdentityHostUnavailable => {
            "身份助手未能启动。请重新打开 RookieClip，再试一次。".into()
        }
        #[cfg(target_os = "macos")]
        rookieclip_core::Error::MacIdentityKeyUnavailable(_) => {
            "无法读取这台 Mac 原有的设备身份。配对记录已保留。".into()
        }
        _ => error.to_string(),
    }
}

pub(super) fn devices() -> Result<()> {
    let status = tailscale::read_status()?;
    println!("Local Tailscale address: {}", status.local_address()?);
    for peer in online(&status) {
        println!("{}\t{}", peer.host_name, peer.ipv4);
    }
    Ok(())
}

pub(super) fn pair(path: &Path, address: &str, host: bool) -> Result<()> {
    let address: Ipv4Addr = address.parse().map_err(io::Error::other)?;
    let role = if host {
        PairRole::Host
    } else {
        PairRole::Join(prompt("Enter the six-digit pairing code: ")?)
    };
    let peer = pair_device(
        path,
        address,
        role,
        |peer, code| {
            println!("Pairing code for {}: {code}", peer.host_name);
            io::stdout().flush()?;
            Ok(())
        },
        || false,
        confirm,
    )?;
    println!("Paired with {}", peer.host_name);
    Ok(())
}

pub(super) enum PairRole {
    Host,
    Join(String),
}

pub(super) fn pair_device(
    path: &Path,
    address: Ipv4Addr,
    role: PairRole,
    invite: impl FnOnce(&Peer, &str) -> Result<()>,
    cancelled: impl Fn() -> bool,
    confirm: impl FnOnce(&str) -> Result<bool>,
) -> Result<Peer> {
    let port = sync_port()?;
    let status = tailscale::read_status()?;
    let local = status.local_address()?;
    let peer = online(&status)
        .into_iter()
        .find(|peer| peer.ipv4 == address)
        .ok_or_else(|| {
            io::Error::other("select an online Tailscale IPv4 address from --devices")
        })?;
    let history = History::open(path)?;
    let identity = transport::load_identity(&history)?;
    let fingerprint = match role {
        PairRole::Host => {
            let listener = bind(local, port)?;
            let code = transport::pairing_code()?;
            invite(&peer, &code)?;
            transport::pair_host_until(listener, address, &identity, &code, &cancelled, confirm)?
        }
        PairRole::Join(code) => {
            transport::pair_join(endpoint(address, port), &identity, &code, confirm)?
        }
    };
    if cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "pairing cancelled").into());
    }
    history.pin_peer(&PairedPeer {
        node_id: peer.node_id.clone(),
        fingerprint,
    })?;
    history.remember_device(&peer.node_id, &peer.host_name)?;
    Ok(peer)
}

fn confirm(check: &str) -> Result<bool> {
    let answer = prompt(&format!(
        "Check code {check}. Type yes if both screens match: "
    ))?;
    Ok(answer.eq_ignore_ascii_case("yes"))
}

fn prompt(message: &str) -> Result<String> {
    print!("{message}");
    io::stdout().flush()?;
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "pairing input closed").into());
    }
    Ok(line.trim().into())
}

pub(super) fn online(status: &Status) -> Vec<Peer> {
    status
        .online_peers()
        .into_iter()
        .filter(|peer| !peer.node_id.is_empty() && tailscale::is_tailnet_ipv4(peer.ipv4))
        .collect()
}

pub(super) fn endpoint(address: Ipv4Addr, port: u16) -> SocketAddr {
    (address, port).into()
}

fn bind(address: Ipv4Addr, port: u16) -> Result<TcpListener> {
    let endpoint = endpoint(address, port);
    TcpListener::bind(endpoint)
        .map_err(|err| io::Error::new(err.kind(), format!("监听 {endpoint} 失败：{err}")).into())
}

#[derive(Clone, Default)]
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(super) enum State {
    #[cfg(target_os = "macos")]
    IdentityAuthorization,
    #[default]
    Off,
    Starting,
    Running(SocketAddr, Arc<Mutex<Activity>>),
    Failed(String),
}

impl State {
    pub fn failed(error: &rookieclip_core::Error) -> Self {
        #[cfg(target_os = "macos")]
        if matches!(
            error,
            rookieclip_core::Error::MacIdentityAuthorizationRequired
        ) {
            return Self::IdentityAuthorization;
        }
        Self::Failed(describe(error))
    }
}

#[derive(Clone, Default)]
pub(super) struct Activity {
    pub sent: Option<(String, String)>,
    pub received: Option<String>,
}

pub(super) type Report = Arc<Mutex<State>>;

pub(super) struct Request {
    pub enable: bool,
    pub remember: bool,
    pub done: mpsc::Sender<std::result::Result<(), String>>,
}

pub(super) struct Session {
    outbound: mpsc::SyncSender<(ClipboardPayload, crate::update_activity::Operation)>,
    update_activity: crate::update_activity::Activity,
    pub state: State,
    active: Arc<AtomicBool>,
    accepting: Option<JoinHandle<()>>,
    incoming: Arc<Mutex<Option<TcpStream>>>,
}

impl Session {
    pub(super) fn send(&self, payload: ClipboardPayload) -> bool {
        self.update_activity
            .begin()
            .is_some_and(|activity| self.outbound.try_send((payload, activity)).is_ok())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        if let Some(socket) = self.incoming.lock().unwrap().as_ref() {
            let _ = socket.shutdown(Shutdown::Both);
        }
        if let Some(accepting) = self.accepting.take() {
            let _ = accepting.join();
        }
    }
}

pub(super) fn start(
    history: &History,
    history_path: &Path,
    control: Arc<CaptureControl>,
    events: mpsc::SyncSender<CaptureEvent>,
    preferences: SharedPreferences,
    update_activity: crate::update_activity::Activity,
) -> Result<Session> {
    let port = sync_port()?;
    let status = tailscale::read_status()?;
    let local = status.local_address()?;
    let peers = history.paired_peers()?;
    if peers.is_empty() {
        return Err(io::Error::other("pair a device before starting --sync").into());
    }
    if let Some(nodes) = &status.peers {
        for node in nodes
            .values()
            .filter(|node| peers.iter().any(|peer| peer.node_id == node.id))
        {
            history.remember_device(&node.id, &node.host_name)?;
        }
    }
    let identity = transport::load_identity(history)?;
    let listener = bind(local, port)?;
    listener.set_nonblocking(true)?;
    let cache = FileCache::for_database(history_path)?;
    let active = Arc::new(AtomicBool::new(true));
    let settings_active = active.clone();
    let settings_path = history_path.to_path_buf();
    let settings_preferences = preferences.clone();
    let receiver = ClipboardReceiver::new(
        &identity,
        peers.iter().map(|peer| peer.fingerprint).collect(),
    )?
    .with_file_cache(cache.clone())
    .with_settings(move |_, request| {
        if !settings_active.load(Ordering::Acquire) {
            return Err(io::Error::other("settings sync is stopping").into());
        }
        settings::serve(&settings_path, &settings_preferences, request)
    });
    let (outbound, payloads) = mpsc::sync_channel(4);
    let receiving = active.clone();
    let sending = active.clone();
    let incoming = Arc::new(Mutex::new(None));
    let current_socket = incoming.clone();
    let activity = Arc::new(Mutex::new(Activity::default()));
    let receive_activity = activity.clone();
    let send_activity = activity.clone();
    let receive_peers = peers.clone();
    let receive_preferences = preferences.clone();
    let receive_update_activity = update_activity.clone();
    let accepting = thread::Builder::new()
        .name("tailnet-receive".into())
        .spawn(move || {
            while receiving.load(Ordering::Acquire) {
                let (socket, remote) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "Tailscale listener stopped");
                        break;
                    }
                };
                if !matches!(remote.ip(), IpAddr::V4(address) if tailscale::is_tailnet_ipv4(address))
                {
                    continue;
                }
                let Some(operation) = receive_update_activity.begin().map(Arc::new) else {
                    continue;
                };
                let epoch = control.running_epoch();
                let limits = epoch.and_then(|_| {
                    let pref = receive_preferences.read().unwrap();
                    (!pref.private_mode).then(|| TransferLimits::from(&*pref))
                });
                let Ok(copy) = socket.try_clone() else { continue };
                {
                    let mut current = current_socket.lock().unwrap();
                    if !receiving.load(Ordering::Acquire) {
                        break;
                    }
                    if socket.set_nonblocking(false).is_err() {
                        continue;
                    }
                    *current = Some(copy);
                }
                let sequence = clipboard::sequence();
                let mut peer_id = None;
                let result = receiver.receive_available(socket, limits, |fingerprint, payload| {
                    let epoch = epoch.ok_or_else(|| io::Error::other("clipboard capture is paused"))?;
                    if !receiving.load(Ordering::Acquire) || !control.is_current(epoch) || receive_preferences.read().unwrap().private_mode {
                        return Err(io::Error::other(
                            "clipboard capture changed during the transfer",
                        )
                        .into());
                    }
                    let peer = receive_peers.iter().find(|peer| peer.fingerprint == fingerprint)
                        .ok_or_else(|| io::Error::other("未找到已验证的设备"))?;
                    peer_id = Some(peer.node_id.clone());
                    let event = CaptureEvent::Remote {
                        payload,
                        epoch,
                        sequence,
                        sync_active: receiving.clone(),
                        node_id: peer.node_id.clone(),
                        activity: operation.clone(),
                    };
                    events
                        .try_send(event)
                        .map_err(|err| io::Error::other(err.to_string()))?;
                    Ok(())
                });
                *current_socket.lock().unwrap() = None;
                match result {
                    Ok(()) if peer_id.is_some() => receive_activity.lock().unwrap().received = peer_id,
                    Ok(()) => {}
                    Err(err) => tracing::debug!(error = %err, "dropped incoming Tailscale connection"),
                }
            }
            receiving.store(false, Ordering::Release);
        })?;
    let session = Session {
        outbound,
        update_activity,
        state: State::Running(endpoint(local, port), activity),
        active,
        accepting: Some(accepting),
        incoming,
    };
    thread::Builder::new().name("tailnet-send".into()).spawn(move || {
        let mut routes = online(&status);
        let mut checked_at = Instant::now();
        for (payload, _operation) in payloads {
            if !sending.load(Ordering::Acquire) {
                break;
            }
            if matches!(&payload, ClipboardPayload::Files(files) if cache.contains(files)) {
                tracing::debug!("ignored file selection from the receive cache");
                continue;
            }
            if checked_at.elapsed() >= Duration::from_secs(5) {
                checked_at = Instant::now();
                match tailscale::read_status().and_then(|status| {
                    status.local_address()?;
                    Ok(online(&status))
                }) {
                    Ok(updated) => routes = updated,
                    Err(err) => {
                        routes.clear();
                        tracing::warn!(error = %err, "could not refresh Tailscale routes");
                    }
                }
            }
            for peer in &peers {
                if !sending.load(Ordering::Acquire) {
                    break;
                }
                if let Some(route) = routes.iter().find(|route| route.node_id == peer.node_id) {
                    let kind = payload.kind();
                    let limits = {
                        let pref = preferences.read().unwrap();
                        if pref.private_mode || (pref.keep_sensitive_local
                            && matches!(&payload, ClipboardPayload::Text(text) if rookieclip_core::config::looks_sensitive(text))) {
                            continue;
                        }
                        TransferLimits::from(&*pref)
                    };
                    match transport::send_clipboard_with_limits(endpoint(route.ipv4, port), &identity, peer.fingerprint, &payload, limits) {
                        Ok(()) => {
                            send_activity.lock().unwrap().sent = Some((peer.node_id.clone(), "已送达".into()));
                            tracing::info!(peer = %route.host_name, kind, "sent clipboard content");
                        }
                        Err(err) => {
                            send_activity.lock().unwrap().sent = Some((peer.node_id.clone(), format!("失败：{err}")));
                            tracing::warn!(peer = %route.host_name, kind, error = %err, "could not send clipboard content");
                        }
                    }
                }
            }
        }
    })?;
    tracing::info!(address = %local, port, "Tailscale clipboard sync listening");
    Ok(session)
}
