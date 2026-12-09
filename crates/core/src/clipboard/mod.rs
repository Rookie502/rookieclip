//! Clipboard formats and capture control shared across the desktop platforms.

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

/// Atomic pause state and resume fence. The low word is the generation (odd
/// while paused). The high word is the clipboard sequence observed on resume.
#[derive(Default)]
pub struct CaptureControl(AtomicU64);

impl CaptureControl {
    pub fn pause(&self) {
        self.0.fetch_or(1, Ordering::AcqRel);
    }

    pub fn resume(&self) {
        let mut state = self.0.load(Ordering::Acquire);
        while state & 1 != 0 {
            let generation = u64::from((state as u32).wrapping_add(1));
            let resumed = (u64::from(sequence()) << 32) | generation;
            match self
                .0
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
        let state = self.0.load(Ordering::Acquire);
        (state & 1 == 0).then_some(state)
    }

    pub fn is_current(&self, epoch: u64) -> bool {
        self.running_epoch() == Some(epoch)
    }
}

pub struct Capture {
    state: u64,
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
        control.is_current(epoch) && sequence() == expected_sequence
    })?
    .is_some())
}
