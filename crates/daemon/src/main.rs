//! Headless host for the RookieClip core.
//!
//! At this stage it only proves the toolchain works and prints what the core
//! can discover. It will grow into the process that owns the clipboard
//! listener, the transport tasks and the storage worker — see
//! `docs/architecture.md` §4.

use std::process::ExitCode;

use rookieclip_core::config::Settings;
use rookieclip_core::discovery::tailscale;

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    let settings = Settings::default();

    tracing::info!(
        "rookieclip core skeleton starting (port={}, history_entries={}, max_image_bytes={})",
        settings.listen_port,
        settings.max_history_entries,
        settings.max_image_bytes
    );

    match tailscale::read_status() {
        Ok(status) => {
            let peers = status.online_peers();
            tracing::info!("tailscale online peers: {}", peers.len());

            for peer in &peers {
                tracing::info!("peer reachable: {} ({})", peer.host_name, peer.ipv4);
            }
        }
        Err(err) => {
            tracing::warn!("tailscale unavailable, manual routes only: {err}");
        }
    }

    ExitCode::SUCCESS
}
