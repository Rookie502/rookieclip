//! Clipboard formats and capture control shared across the desktop platforms.

mod bridge;
pub use bridge::UpdateCapture;
#[cfg(windows)]
pub(crate) mod hdrop;
#[cfg(windows)]
mod html;
#[cfg(windows)]
mod listener;
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
mod platform;
#[cfg(windows)]
mod reader;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::ClipboardContent;
use crate::Result;

#[cfg(windows)]
use platform::message_window;

/// Clipboard capture state and the last file copy eligible for remote replacement.
#[derive(Default)]
pub struct CaptureControl {
    // The low word is the pause generation (odd while paused). The high word
    // is the clipboard sequence observed on resume.
    state: AtomicU64,
    #[cfg(target_os = "macos")]
    replaceable_file_copy: AtomicU64,
}

impl CaptureControl {
    pub fn pause(&self) {
        self.state.fetch_or(1, Ordering::AcqRel);
    }

    pub fn resume(&self) {
        let mut state = self.state.load(Ordering::Acquire);
        while state & 1 != 0 {
            let generation = u64::from((state as u32).wrapping_add(1));
            let resumed = (u64::from(sequence()) << 32) | generation;
            match self
                .state
                .compare_exchange(state, resumed, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(current) => state = current,
            }
        }
    }

    pub fn accepts(&self, capture: &Capture) -> bool {
        self.is_current(capture.state)
    }

    pub fn running_epoch(&self) -> Option<u64> {
        let state = self.state.load(Ordering::Acquire);
        (state & 1 == 0).then_some(state)
    }

    pub fn is_current(&self, epoch: u64) -> bool {
        self.running_epoch() == Some(epoch)
    }

    /// An eligible file copy may be replaced after the normal local-copy grace period.
    #[cfg(target_os = "macos")]
    pub fn allow_replace_file_copy(&self, capture: &Capture) {
        if self.accepts(capture) && sequence() == capture.sequence {
            self.replaceable_file_copy
                .store(u64::from(capture.sequence) + 1, Ordering::Release);
        }
    }
}

pub struct Capture {
    state: u64,
    #[cfg(target_os = "macos")]
    sequence: u32,
    pub content: ClipboardContent,
    pub application: Option<PathBuf>,
}

/// Writes a selected local history item without recapturing it as a new copy.
pub fn writeback(content: &ClipboardContent, source: &[u8; 32], sequence: u64) -> Result<()> {
    writeback_sequence(content, source, sequence)?;
    Ok(())
}

/// Writes a history item and returns the version of the clipboard it published.
pub fn writeback_sequence(
    content: &ClipboardContent,
    source: &[u8; 32],
    sequence: u64,
) -> Result<u32> {
    writeback_if(content, source, sequence, || true)?
        .ok_or_else(|| std::io::Error::other("clipboard write was cancelled").into())
}

/// Checks permission with the clipboard locked, just before replacing its contents.
pub fn writeback_if(
    content: &ClipboardContent,
    source: &[u8; 32],
    sequence: u64,
    permitted: impl FnOnce() -> bool,
) -> Result<Option<u32>> {
    platform::write(content, source, sequence, permitted)
}

pub use platform::watch_with_ready;
pub use platform::{sequence, watch};

/// Applies received content only if capture is still active and the clipboard
/// hasn't changed while waiting for the write lock or the local-copy grace period.
pub fn apply_remote(
    content: &ClipboardContent,
    source: &[u8; 32],
    write_sequence: u64,
    control: &CaptureControl,
    epoch: u64,
    expected_sequence: u32,
) -> Result<bool> {
    Ok(platform::write(content, source, write_sequence, || {
        if !control.is_current(epoch) || sequence() != expected_sequence {
            return false;
        }
        #[cfg(windows)]
        let permitted = platform::permits_remote_write(source);
        #[cfg(target_os = "macos")]
        let permitted = platform::permits_remote_write(
            source,
            control.replaceable_file_copy.load(Ordering::Acquire)
                == u64::from(expected_sequence) + 1,
        );
        permitted && sequence() == expected_sequence && control.is_current(epoch)
    })?
    .is_some())
}
