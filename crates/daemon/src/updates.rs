//! Background updates for the Windows installer distribution.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use rookieclip_daemon::handoff::{self, Prepared};
use velopack::locator::{auto_locate_app_manifest, LocationContext};
use velopack::sources::{FileSource, GithubSource, UpdateSource};
use velopack::{UpdateCheck, UpdateManager, VelopackAsset};

const APP_ID: &str = "RookieClip.Program";
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

pub(crate) struct Updates {
    ready: Receiver<(VelopackAsset, Prepared)>,
    stop: mpsc::Sender<()>,
    manager: UpdateManager,
    pending: Option<(VelopackAsset, Prepared)>,
}

pub(crate) fn start() -> Option<Updates> {
    let fixture = cfg!(debug_assertions)
        .then_some(option_env!("ROOKIECLIP_UPDATE_FIXTURE"))
        .flatten();
    // An isolated history profile must not replace the shared installation.
    let isolated = std::env::var_os("ROOKIECLIP_DB_PATH").is_some_and(|path| !path.is_empty());
    if isolated != fixture.is_some() {
        return None;
    }
    let (source, id): (Box<dyn UpdateSource>, _) = match fixture {
        Some(directory) => (
            Box::new(FileSource::new(directory)),
            "RookieClip.UpdateFixture",
        ),
        None => (Box::new(GithubSource::new(REPOSITORY, None, true)), APP_ID),
    };
    let locator = auto_locate_app_manifest(LocationContext::FromCurrentExe).ok()?;
    let manager = UpdateManager::new_boxed(source, None, None).ok()?;
    if manager.get_app_id() != id || manager.get_is_portable() {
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
                    if handoff::rejected(&locator.get_root_dir(), &update.TargetFullRelease.Version) {
                        tracing::debug!(version = %update.TargetFullRelease.Version, "skipping an update that failed to start");
                    } else if is_release(&update.TargetFullRelease, id, "Full")
                        && update
                            .DeltasToTarget
                            .iter()
                            .all(|asset| is_release(asset, id, "Delta"))
                    {
                        let result = Prepared::new(
                            &locator, &update.TargetFullRelease.FileName, &update.TargetFullRelease.Version,
                        ).map_err(velopack::Error::from).and_then(|prepared| {
                            worker.download_updates(&update, None)?;
                            Ok(prepared)
                        });
                        match result {
                            Ok(prepared) => {
                                let _ = send.send((update.TargetFullRelease, prepared));
                                break;
                            }
                            Err(error) => tracing::warn!(%error, "update preparation failed"),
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
        pending: None,
    })
}

impl Updates {
    fn poll(&mut self) {
        if let Ok(release) = self.ready.try_recv() {
            self.pending = Some(release);
        }
    }

    pub(crate) fn ready(&mut self) -> bool {
        self.poll();
        self.pending.is_some()
    }

    pub(crate) fn restart(
        &mut self,
        networked: bool,
        hotkey: Option<(u32, u32)>,
        dark: bool,
    ) -> bool {
        self.poll();
        let Some((release, prepared)) = self.pending.take() else {
            return false;
        };
        match prepared.start(networked, hotkey, dark) {
            Ok(()) => {
                tracing::info!(version = %release.Version, "scheduled a supervised RookieClip update");
                true
            }
            Err(error) => {
                tracing::warn!(%error, "could not start the update supervisor");
                false
            }
        }
    }

    pub(crate) fn apply_on_exit(&mut self) {
        self.poll();
        let Some((release, _prepared)) = self.pending.take() else {
            return;
        };
        if let Err(error) = self.manager.wait_exit_then_apply_updates(
            &release,
            true,
            false,
            std::iter::empty::<&str>(),
        ) {
            tracing::warn!(%error, "could not schedule the downloaded update");
        }
    }
}

impl Drop for Updates {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

fn is_release(asset: &VelopackAsset, id: &str, kind: &str) -> bool {
    asset.PackageId == id
        && asset.Type.eq_ignore_ascii_case(kind)
        && asset.FileName.starts_with(id)
        && asset.FileName.ends_with(".nupkg")
        && asset
            .FileName
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        && asset.SHA256.len() == 64
        && asset.SHA256.bytes().all(|byte| byte.is_ascii_hexdigit())
}
