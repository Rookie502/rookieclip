//! Windows clipboard capture. The listener, reader and storage run on
//! separate threads.

pub(crate) mod hdrop;
mod html;
mod listener;
mod reader;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
};

use crate::model::ClipboardContent;
use crate::Result;

const QUIET_PERIOD: Duration = Duration::from_millis(150);
const MAX_DEBOUNCE: Duration = Duration::from_millis(300);

/// Atomic pause state and resume fence. The low word is the generation (odd
/// while paused). The high word is the Windows sequence observed on resume.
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
            let resumed = (u64::from(reader::sequence()) << 32) | generation;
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
    reader::write(content, source, sequence, permitted)
}

pub fn sequence() -> u32 {
    reader::sequence()
}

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
    Ok(reader::write(content, source, write_sequence, || {
        control.is_current(epoch) && reader::sequence() == expected_sequence
    })?
    .is_some())
}

fn message_window() -> Result<HWND> {
    // The predefined window procedure is sufficient for a message-only window.
    Ok(unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )?
    })
}

/// Runs the clipboard reader and forwards captures to the storage worker.
pub fn watch<T>(
    output: SyncSender<T>,
    control: &CaptureControl,
    source: &[u8; 32],
    event: impl Fn(Capture) -> T,
) -> Result<()> {
    let _ole = reader::Ole::initialize()?;
    let formats = reader::Formats::register()?;
    // A pending notification already means that the entire clipboard is dirty.
    let (dirty, updates) = mpsc::sync_channel(1);
    let listener = listener::Listener::start(dirty)?;
    tracing::info!("watching for Windows clipboard text, HTML, images and files");

    while let Ok(mut notice) = updates.recv() {
        let end = Instant::now() + MAX_DEBOUNCE;
        loop {
            let wait = end
                .saturating_duration_since(Instant::now())
                .min(QUIET_PERIOD);
            match updates.recv_timeout(wait) {
                Ok(latest) => {
                    notice = latest;
                    if Instant::now() >= end {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return listener.join(),
            }
        }

        let state = control.0.load(Ordering::Acquire);
        if state & 1 != 0 || reader::sequence() == (state >> 32) as u32 {
            continue;
        }
        let before = reader::sequence();
        let owner = listener::clipboard_owner_pid();
        match reader::read(&formats, source) {
            Ok(Some(content)) => {
                let application = if reader::sequence() == before {
                    owner
                        .or_else(|| notice.foreground_if_current(before))
                        .and_then(listener::process_path)
                } else {
                    None
                };
                let capture = Capture {
                    state,
                    content,
                    application,
                };
                if !control.accepts(&capture) {
                    continue;
                }
                match output.try_send(event(capture)) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => tracing::warn!("clipboard history queue is full"),
                    Err(TrySendError::Disconnected(_)) => return Ok(()),
                }
            }
            Ok(None) => {}
            Err(err) => tracing::warn!(error = %err, "could not read clipboard"),
        }
    }
    listener.join()
}
