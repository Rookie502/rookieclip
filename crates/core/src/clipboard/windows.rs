//! Windows event-driven clipboard capture.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
};

use super::{listener, reader, Capture, CaptureControl};
use crate::Result;

const QUIET_PERIOD: Duration = Duration::from_millis(150);
const MAX_DEBOUNCE: Duration = Duration::from_millis(300);

pub fn sequence() -> u32 {
    reader::sequence()
}

pub(super) fn permits_remote_write(source: &[u8; 32], eligible_copy: bool) -> bool {
    reader::permits_remote_write(source, eligible_copy)
}

pub(super) fn write(
    content: &crate::model::ClipboardContent,
    source: &[u8; 32],
    marker_sequence: u64,
    permitted: impl FnOnce() -> bool,
) -> Result<Option<u32>> {
    reader::write(content, source, marker_sequence, permitted)
}

pub(super) fn message_window() -> Result<HWND> {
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
    watch_with_ready(output, control, source, event, || {})
}

pub fn watch_with_ready<T>(
    output: SyncSender<T>,
    control: &CaptureControl,
    source: &[u8; 32],
    event: impl Fn(Capture) -> T,
    ready: impl FnOnce(),
) -> Result<()> {
    let _ole = reader::Ole::initialize()?;
    let formats = reader::Formats::register()?;
    // A pending notification already means that the entire clipboard is dirty.
    let (dirty, updates) = mpsc::sync_channel(1);
    let listener = listener::Listener::start(dirty)?;
    tracing::info!("watching for Windows clipboard text, HTML, images and files");
    ready();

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

        let state = control.state.load(Ordering::Acquire);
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
                    sequence: before,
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
