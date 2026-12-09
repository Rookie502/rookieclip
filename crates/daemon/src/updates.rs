//! Background updates for the Windows installer distribution.

use std::ffi::OsStr;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use velopack::{sources::GithubSource, UpdateCheck, UpdateManager, VelopackAsset};

const APP_ID: &str = "RookieClip.Program";
const REPOSITORY: &str = "https://github.com/Rookie502/rookieclip";
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

pub(crate) struct Updates {
    ready: Receiver<VelopackAsset>,
    stop: mpsc::Sender<()>,
    manager: UpdateManager,
}

pub(crate) fn start() -> Option<Updates> {
    // An isolated history profile must not replace the shared installation.
    if std::env::var_os("ROOKIECLIP_DB_PATH").is_some_and(|path| !path.is_empty()) {
        return None;
    }
    let manager = UpdateManager::new(GithubSource::new(REPOSITORY, None, true), None, None).ok()?;
    if manager.get_app_id() != APP_ID || manager.get_is_portable() {
        return None;
    }
    let worker = manager.clone();
    let (send, ready) = mpsc::channel();
    let (stop, stopped) = mpsc::channel();
    thread::Builder::new()
        .name("rookieclip-updates".into())
        .spawn(move || loop {
            match worker.check_for_updates() {
                Ok(UpdateCheck::UpdateAvailable(update)) => {
                    if is_release(&update.TargetFullRelease, "Full")
                        && update
                            .DeltasToTarget
                            .iter()
                            .all(|asset| is_release(asset, "Delta"))
                    {
                        match worker.download_updates(&update, None) {
                            Ok(()) => {
                                let _ = send.send(update.TargetFullRelease);
                                break;
                            }
                            Err(error) => tracing::warn!(%error, "update download failed"),
                        }
                    } else {
                        tracing::warn!("ignored invalid RookieClip update metadata");
                    }
                }
                Err(error) => tracing::debug!(%error, "update check unavailable"),
                _ => {}
            }
            if stopped.recv_timeout(CHECK_INTERVAL) != Err(RecvTimeoutError::Timeout) {
                break;
            }
        })
        .ok()?;
    Some(Updates {
        ready,
        stop,
        manager,
    })
}

pub(crate) fn apply_on_exit(updates: Option<Updates>) {
    let Some(updates) = updates else { return };
    let _ = updates.stop.send(());
    if let Ok(release) = updates.ready.try_recv() {
        if let Err(error) = updates.manager.wait_exit_then_apply_updates(
            release,
            true,
            false,
            std::iter::empty::<&OsStr>(),
        ) {
            tracing::warn!(%error, "could not schedule the downloaded update");
        }
    }
}

fn is_release(asset: &VelopackAsset, kind: &str) -> bool {
    asset.PackageId == APP_ID
        && asset.Type.eq_ignore_ascii_case(kind)
        && asset.FileName.starts_with(APP_ID)
        && asset.FileName.ends_with(".nupkg")
        && asset
            .FileName
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        && asset.SHA256.len() == 64
        && asset.SHA256.bytes().all(|byte| byte.is_ascii_hexdigit())
}
