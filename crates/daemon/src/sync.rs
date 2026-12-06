use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use rookieclip_core::clipboard::{self, CaptureControl};
use rookieclip_core::config::DEFAULT_PORT;
use rookieclip_core::discovery::tailscale::{self, Peer, Status};
use rookieclip_core::storage::{History, PairedPeer};
use rookieclip_core::transport::{self, ClipboardPayload, ClipboardReceiver, FileCache};
use rookieclip_core::Result;

use super::CaptureEvent;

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
    let fingerprint = if host {
        let listener = TcpListener::bind((local, DEFAULT_PORT))?;
        let code = transport::pairing_code()?;
        println!("Pairing code for {}: {code}", peer.host_name);
        io::stdout().flush()?;
        transport::pair_host(listener, address, &identity, &code, confirm)?
    } else {
        let code = prompt("Enter the six-digit pairing code: ")?;
        transport::pair_join(endpoint(address), &identity, &code, confirm)?
    };
    history.pin_peer(&PairedPeer {
        node_id: peer.node_id,
        fingerprint,
    })?;
    println!("Paired with {}", peer.host_name);
    Ok(())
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

fn online(status: &Status) -> Vec<Peer> {
    status
        .online_peers()
        .into_iter()
        .filter(|peer| !peer.node_id.is_empty() && tailscale::is_tailnet_ipv4(peer.ipv4))
        .collect()
}

fn endpoint(address: Ipv4Addr) -> SocketAddr {
    (address, DEFAULT_PORT).into()
}

pub(super) fn start(
    history: &History,
    history_path: &Path,
    control: Arc<CaptureControl>,
    events: mpsc::SyncSender<CaptureEvent>,
) -> Result<mpsc::SyncSender<ClipboardPayload>> {
    let status = tailscale::read_status()?;
    let local = status.local_address()?;
    let peers = history.paired_peers()?;
    if peers.is_empty() {
        return Err(io::Error::other("pair a device before starting --sync").into());
    }
    let identity = transport::load_identity(history)?;
    let listener = TcpListener::bind(endpoint(local))?;
    let cache = FileCache::for_database(history_path)?;
    let receiver = ClipboardReceiver::new(
        &identity,
        peers.iter().map(|peer| peer.fingerprint).collect(),
    )?
    .with_file_cache(cache.clone());
    let (outbound, payloads) = mpsc::sync_channel::<ClipboardPayload>(4);
    thread::Builder::new()
        .name("tailnet-receive".into())
        .spawn(move || {
            for socket in listener.incoming() {
                let socket = match socket {
                    Ok(socket) => socket,
                    Err(err) => {
                        tracing::warn!(error = %err, "Tailscale listener stopped");
                        break;
                    }
                };
                if !matches!(socket.peer_addr().map(|address| address.ip()),
                         Ok(IpAddr::V4(address)) if tailscale::is_tailnet_ipv4(address))
                {
                    continue;
                }
                let Some(epoch) = control.running_epoch() else {
                    continue;
                };
                let sequence = clipboard::sequence();
                if let Err(err) = receiver.receive(socket, |_, payload| {
                    if !control.is_current(epoch) {
                        return Err(io::Error::other(
                            "clipboard capture changed during the transfer",
                        )
                        .into());
                    }
                    let event = CaptureEvent::Remote {
                        payload,
                        epoch,
                        sequence,
                    };
                    events
                        .try_send(event)
                        .map_err(|err| io::Error::other(err.to_string()))?;
                    Ok(())
                }) {
                    tracing::debug!(error = %err, "dropped incoming Tailscale connection");
                }
            }
        })?;
    thread::Builder::new().name("tailnet-send".into()).spawn(move || {
        let mut routes = online(&status);
        let mut checked_at = Instant::now();
        for payload in payloads {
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
                if let Some(route) = routes.iter().find(|route| route.node_id == peer.node_id) {
                    let kind = payload.kind();
                    match transport::send_clipboard(endpoint(route.ipv4), &identity, peer.fingerprint, &payload) {
                        Ok(()) => tracing::info!(peer = %route.host_name, kind, "sent clipboard content"),
                        Err(err) => tracing::warn!(peer = %route.host_name, kind, error = %err, "could not send clipboard content"),
                    }
                }
            }
        }
    })?;
    tracing::info!(address = %local, port = DEFAULT_PORT, "Tailscale clipboard sync listening");
    Ok(outbound)
}
