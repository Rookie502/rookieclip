//! Keeps a pending automatic restart from interrupting clipboard work.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

const RESTARTING: usize = usize::MAX;

#[derive(Clone, Default)]
pub(crate) struct Activity(Arc<AtomicUsize>);

impl Activity {
    pub(crate) fn begin(&self) -> Option<Operation> {
        let mut count = self.0.load(Ordering::Acquire);
        while count < RESTARTING - 1 {
            match self.0.compare_exchange_weak(
                count,
                count + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Operation(self.0.clone())),
                Err(current) => count = current,
            }
        }
        None
    }

    pub(crate) fn reserve_restart(&self) -> Option<Restart> {
        self.0
            .compare_exchange(0, RESTARTING, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(Restart(self.0.clone()))
    }
}

pub(crate) struct Operation(Arc<AtomicUsize>);

impl Drop for Operation {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) struct Restart(Arc<AtomicUsize>);

impl Drop for Restart {
    fn drop(&mut self) {
        self.0.store(0, Ordering::Release);
    }
}

#[derive(Default)]
pub(crate) struct QuietPeriod(Option<(u32, Instant)>);

impl QuietPeriod {
    pub(crate) fn elapsed(&mut self, sequence: Option<u32>, now: Instant) -> bool {
        let Some(current) = sequence else {
            self.0 = None;
            return false;
        };
        match self.0 {
            Some((previous, since)) if previous == current => {
                now.duration_since(since) >= Duration::from_secs(3)
            }
            _ => {
                self.0 = Some((current, now));
                false
            }
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateStatus {
    Unavailable,
    #[cfg(target_os = "macos")]
    Idle,
    Checking,
    Downloading,
    Latest,
    Ready,
    Failed,
}

#[cfg(any(windows, target_os = "macos"))]
impl UpdateStatus {
    pub(crate) fn can_check(self) -> bool {
        match self {
            #[cfg(target_os = "macos")]
            Self::Idle => true,
            Self::Latest | Self::Failed => true,
            _ => false,
        }
    }

    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Unavailable => "请使用支持自动更新的安装版。",
            #[cfg(target_os = "macos")]
            Self::Idle => "",
            Self::Checking => "正在检查更新…",
            Self::Downloading => "正在下载新版…",
            Self::Latest => "当前已是最新版本。",
            Self::Ready => "新版已就绪。关闭 RookieClip 的窗口后，会在空闲时升级。",
            Self::Failed => "暂时无法完成更新，请稍后重试。",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_excludes_queued_and_active_work_until_released() {
        let activity = Activity::default();
        let local = activity.begin().unwrap();
        let transfer = activity.begin().unwrap();
        assert!(activity.reserve_restart().is_none());
        drop(local);
        assert!(activity.reserve_restart().is_none());
        drop(transfer);
        let restart = activity.reserve_restart().unwrap();
        assert!(activity.begin().is_none());
        assert!(activity.reserve_restart().is_none());
        drop(restart);
        assert!(activity.begin().is_some());
    }

    #[test]
    fn clipboard_changes_and_busy_windows_restart_the_quiet_period() {
        let mut quiet = QuietPeriod::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        assert!(!quiet.elapsed(Some(8), at(0)));
        assert!(!quiet.elapsed(Some(9), at(2)));
        assert!(!quiet.elapsed(Some(9), at(4)));
        assert!(quiet.elapsed(Some(9), at(5)));
        assert!(!quiet.elapsed(None, at(6)));
        assert!(!quiet.elapsed(Some(9), at(7)));
        assert!(quiet.elapsed(Some(9), at(10)));
    }
}
