use std::io;
use std::path::Path;

use rookieclip_core::config::{sync_port, PortablePreferences};
use rookieclip_core::discovery::tailscale;
use rookieclip_core::storage::History;
use rookieclip_core::transport::{self, SettingsReply, SettingsRequest};
use rookieclip_core::Result;

use super::{endpoint, online};
use crate::SharedPreferences;

pub(crate) enum SettingsOperation {
    Pull(String),
    PushAll,
}

pub(super) fn serve(
    path: &Path,
    preferences: &SharedPreferences,
    request: SettingsRequest,
) -> Result<SettingsReply> {
    match request {
        SettingsRequest::Pull => {
            let current = preferences.read().unwrap();
            Ok(SettingsReply::Preferences(PortablePreferences::from(
                &*current,
            )))
        }
        SettingsRequest::Push(settings) => {
            apply(path, preferences, settings)?;
            Ok(SettingsReply::Applied)
        }
    }
}

fn apply(
    path: &Path,
    preferences: &SharedPreferences,
    settings: PortablePreferences,
) -> Result<()> {
    preferences.update(|current| {
        let updated = settings.apply(&current)?;
        if updated != current {
            History::open(path)?.save_preferences(&updated)?;
        }
        Ok(updated)
    })?;
    Ok(())
}

pub(crate) fn transfer_settings(
    path: &Path,
    preferences: &SharedPreferences,
    operation: SettingsOperation,
) -> Result<String> {
    let history = History::open(path)?;
    let peers = history.paired_peers()?;
    if peers.is_empty() {
        return Err(io::Error::other("请先配对其他设备").into());
    }

    let labels = History::device_labels(path)?;
    let name = |id: &str| {
        labels
            .iter()
            .find(|label| label.node_id == id)
            .map_or_else(|| id.to_owned(), |label| label.display().to_owned())
    };
    let status = tailscale::read_status()?;
    status.local_address()?;
    let routes = online(&status);
    let route = |id: &str| routes.iter().find(|peer| peer.node_id == id);
    let port = sync_port()?;
    let identity = transport::load_identity(&history)?;

    match operation {
        SettingsOperation::Pull(id) => {
            let peer = peers
                .iter()
                .find(|peer| peer.node_id == id)
                .ok_or_else(|| io::Error::other("该设备已解除配对"))?;
            let label = name(&id);
            let route = route(&id).ok_or_else(|| io::Error::other(format!("{label} 当前离线")))?;
            let settings =
                transport::pull_settings(endpoint(route.ipv4, port), &identity, peer.fingerprint)
                    .map_err(|error| {
                    tracing::debug!(%error, peer = %label, "could not pull peer settings");
                    unavailable(&label)
                })?;
            apply(path, preferences, settings)?;
            Ok(format!("已从 {label} 拉取设置"))
        }
        SettingsOperation::PushAll => {
            let settings = PortablePreferences::from(&*preferences.read().unwrap());
            let mut delivered = 0;
            let mut failed = Vec::new();
            for peer in peers {
                let label = name(&peer.node_id);
                if let Some(route) = route(&peer.node_id) {
                    match transport::push_settings(
                        endpoint(route.ipv4, port),
                        &identity,
                        peer.fingerprint,
                        settings,
                    ) {
                        Ok(()) => delivered += 1,
                        Err(error) => {
                            tracing::debug!(%error, peer = %label, "could not push settings to peer");
                            failed.push(format!("{label}（无法接收）"));
                        }
                    }
                } else {
                    failed.push(format!("{label}（离线）"));
                }
            }
            if failed.is_empty() {
                return Ok(format!("已同步到 {delivered} 台设备"));
            }
            Ok(format!(
                "已同步 {delivered} 台，未同步 {} 台：{}",
                failed.len(),
                failed.join("、")
            ))
        }
    }
}

fn unavailable(label: &str) -> io::Error {
    io::Error::other(format!(
        "无法连接 {label} 的设置服务，请确认对方已升级并开启同步"
    ))
}
