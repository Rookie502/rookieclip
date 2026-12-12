//! Background updates for the Windows installer distribution.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rookieclip_daemon::handoff::{self, Prepared};
use velopack::locator::{auto_locate_app_manifest, LocationContext};
use velopack::sources::{FileSource, UpdateSource};
use velopack::{UpdateCheck, UpdateManager, VelopackAsset};

use crate::update_activity::UpdateStatus;
mod github;

const APP_ID: &str = "RookieClip.Program";
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
struct Schedule {
    status: UpdateStatus,
    interval: Duration,
    requested: bool,
}

pub(crate) struct Updates {
    ready: Receiver<(VelopackAsset, Prepared)>,
    wake: SyncSender<()>,
    schedule: Arc<Mutex<Schedule>>,
    manager: UpdateManager,
    pending: Option<(VelopackAsset, Prepared)>,
}

pub(crate) fn start(minutes: u32) -> Option<Updates> {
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
        None => (Box::new(github::Github::default()), APP_ID),
    };
    let locator = auto_locate_app_manifest(LocationContext::FromCurrentExe).ok()?;
    let manager = UpdateManager::new_boxed(source, None, None).ok()?;
    if manager.get_app_id() != id
        || (manager.get_is_portable()
            && !rookieclip_daemon::resident::manages_update_root(&locator.get_root_dir()))
    {
        return None;
    }
    let delay = handoff::retry_delay(&locator.get_root_dir());
    let worker = manager.clone();
    let (send, ready) = mpsc::channel();
    let (wake, requests) = mpsc::sync_channel(1);
    let schedule = Arc::new(Mutex::new(Schedule {
        status: if delay.is_some() {
            UpdateStatus::Failed
        } else {
            UpdateStatus::Checking
        },
        interval: Duration::from_secs(u64::from(minutes) * 60),
        requested: false,
    }));
    let worker_schedule = Arc::clone(&schedule);
    thread::Builder::new()
        .name("rookieclip-updates".into())
        .spawn(move || {
            if let Some(delay) = delay {
                if !wait_for_check(&worker_schedule, &requests, Instant::now(), Some(delay)) {
                    return;
                }
            }
            loop {
                {
                    let mut schedule = worker_schedule.lock().unwrap();
                    schedule.status = UpdateStatus::Checking;
                    schedule.requested = false;
                }
                let outcome = check_once(&worker, &locator, id, &worker_schedule, &send);
                worker_schedule.lock().unwrap().status = outcome;
                let retry = (outcome == UpdateStatus::Failed).then_some(Duration::from_secs(900));
                if !wait_for_check(&worker_schedule, &requests, Instant::now(), retry) {
                    break;
                }
            }
        })
        .ok()?;
    Some(Updates {
        ready,
        wake,
        schedule,
        manager,
        pending: None,
    })
}

fn check_once(
    worker: &UpdateManager,
    locator: &velopack::locator::VelopackLocator,
    id: &str,
    worker_schedule: &Mutex<Schedule>,
    send: &mpsc::Sender<(VelopackAsset, Prepared)>,
) -> UpdateStatus {
    match worker.check_for_updates() {
        Ok(UpdateCheck::UpdateAvailable(update)) => {
            if handoff::rejected(&locator.get_root_dir(), &update.TargetFullRelease.Version) {
                tracing::debug!(version = %update.TargetFullRelease.Version, "skipping an update that failed to start");
                UpdateStatus::Failed
            } else if is_release(&update.TargetFullRelease, id, "Full")
                && update
                    .DeltasToTarget
                    .iter()
                    .all(|asset| is_release(asset, id, "Delta"))
            {
                worker_schedule.lock().unwrap().status = UpdateStatus::Downloading;
                let result = Prepared::new(
                    locator,
                    &update.TargetFullRelease.FileName,
                    &update.TargetFullRelease.Version,
                )
                .map_err(velopack::Error::from)
                .and_then(|prepared| {
                    worker.download_updates(&update, None)?;
                    Ok(prepared)
                });
                match result {
                    Ok(prepared) => {
                        let _ = send.send((update.TargetFullRelease, prepared));
                        UpdateStatus::Ready
                    }
                    Err(error) => {
                        tracing::warn!(%error, "update preparation failed");
                        UpdateStatus::Failed
                    }
                }
            } else {
                tracing::warn!("ignored invalid RookieClip update metadata");
                UpdateStatus::Failed
            }
        }
        Err(error) => {
            tracing::warn!(%error, "update check unavailable");
            UpdateStatus::Failed
        }
        Ok(UpdateCheck::NoUpdateAvailable) => UpdateStatus::Latest,
        Ok(UpdateCheck::RemoteIsEmpty) => UpdateStatus::Failed,
    }
}

// An interval edit wakes the timer to recompute its deadline from the last
// completed check. A click requests a check even if a reschedule is pending.
fn wait_for_check(
    schedule: &Mutex<Schedule>,
    requests: &Receiver<()>,
    last_check: Instant,
    retry: Option<Duration>,
) -> bool {
    loop {
        let timeout = {
            let mut schedule = schedule.lock().unwrap();
            if std::mem::take(&mut schedule.requested) {
                return true;
            }
            (schedule.status != UpdateStatus::Ready).then(|| {
                retry
                    .unwrap_or(schedule.interval)
                    .saturating_sub(last_check.elapsed())
            })
        };
        match timeout {
            Some(timeout) if timeout.is_zero() => return true,
            Some(timeout) => {
                if requests.recv_timeout(timeout) == Err(RecvTimeoutError::Disconnected) {
                    return false;
                }
            }
            None => {
                if requests.recv().is_err() {
                    return false;
                }
            }
        }
    }
}

impl Updates {
    pub(crate) fn status(&self) -> UpdateStatus {
        self.schedule.lock().unwrap().status
    }

    pub(crate) fn set_interval(&self, minutes: u32) {
        let interval = Duration::from_secs(u64::from(minutes) * 60);
        let mut schedule = self.schedule.lock().unwrap();
        if schedule.interval != interval {
            schedule.interval = interval;
            let _ = self.wake.try_send(());
        }
    }

    pub(crate) fn check_now(&self) {
        let mut schedule = self.schedule.lock().unwrap();
        if schedule.status.can_check() {
            schedule.requested = true;
            schedule.status = UpdateStatus::Checking;
            let _ = self.wake.try_send(());
        }
    }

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
                self.schedule.lock().unwrap().status = UpdateStatus::Failed;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_interval_recalculates_deadline_from_last_check() {
        let state = Arc::new(Mutex::new(Schedule {
            status: UpdateStatus::Latest,
            interval: Duration::from_secs(6 * 3600),
            requested: false,
        }));
        let (wake, requests) = mpsc::sync_channel(1);
        let worker = Arc::clone(&state);
        let (send, done) = mpsc::channel();
        thread::spawn(move || {
            let last = Instant::now() - Duration::from_secs(2 * 3600);
            let _ = send.send(wait_for_check(&worker, &requests, last, None));
        });
        assert!(done.recv_timeout(Duration::from_millis(40)).is_err());
        state.lock().unwrap().interval = Duration::from_secs(3600);
        wake.send(()).unwrap();
        assert!(done.recv_timeout(Duration::from_secs(1)).unwrap());
    }
}
