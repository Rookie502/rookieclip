//! NSPasteboard capture and writeback for a logged-in macOS session.

use std::ffi::{c_void, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::{mpsc::SyncSender, Mutex};
use std::thread;
use std::time::Duration;

use crate::file_drop::{FileDrop, MAX_ROOTS};
use crate::image_clip::{ClipboardImage, MAX_DIMENSION, MAX_IMAGE_BYTES, MAX_PIXELS};
use crate::model::ClipboardContent;
use crate::transport::MAX_TEXT_BYTES;
use crate::Result;

use super::{Capture, CaptureControl};

const POLL_INTERVAL: Duration = Duration::from_millis(150);
static PASTEBOARD: Mutex<()> = Mutex::new(());

#[repr(C)]
struct Bytes {
    data: *const u8,
    len: usize,
}

impl From<&[u8]> for Bytes {
    fn from(value: &[u8]) -> Self {
        Self {
            data: value.as_ptr(),
            len: value.len(),
        }
    }
}

type CaptureBytes = extern "C" fn(*mut c_void, u32, Bytes);

unsafe extern "C" {
    fn rc_pasteboard_sequence() -> u32;
    fn rc_pasteboard_has_external_files(source: Bytes) -> bool;
    fn rc_pasteboard_read(
        source: Bytes,
        max_text: usize,
        max_image: usize,
        max_dimension: u32,
        max_pixels: u64,
        max_files: usize,
        capture: CaptureBytes,
        context: *mut c_void,
    );
    fn rc_pasteboard_write(
        source: Bytes,
        text: Bytes,
        html: Bytes,
        png: Bytes,
        paths: *const Bytes,
        count: usize,
        expected: u32,
        written: *mut u32,
    ) -> i32;
}

pub fn sequence() -> u32 {
    unsafe { rc_pasteboard_sequence() }
}

pub(super) fn permits_remote_write(source: &[u8; 32], eligible_copy: bool) -> bool {
    eligible_copy || !unsafe { rc_pasteboard_has_external_files(source.as_slice().into()) }
}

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
    let mut last = sequence();
    tracing::info!("watching macOS clipboard");
    ready();
    loop {
        thread::sleep(POLL_INTERVAL);
        let current = sequence();
        if current == last {
            continue;
        }
        last = current;
        let Some(state) = control.running_epoch() else {
            continue;
        };
        if current == (state >> 32) as u32 {
            continue;
        }
        let content = {
            let _guard = PASTEBOARD.lock().unwrap();
            read(source)
        };
        if sequence() != current || !control.is_current(state) {
            continue;
        }
        let Some((content, application)) = content else {
            continue;
        };
        let capture = Capture {
            state,
            sequence: current,
            content,
            application,
        };
        if let Err(error) = output.try_send(event(capture)) {
            match error {
                std::sync::mpsc::TrySendError::Full(_) => {
                    tracing::warn!("clipboard history queue is full");
                }
                std::sync::mpsc::TrySendError::Disconnected(_) => return Ok(()),
            }
        }
    }
}

#[derive(Default)]
struct PasteboardData {
    text: Vec<u8>,
    html: Vec<u8>,
    png: Vec<u8>,
    paths: Vec<PathBuf>,
    application: Option<PathBuf>,
}

pub(super) fn read(source: &[u8; 32]) -> Option<(ClipboardContent, Option<PathBuf>)> {
    extern "C" fn collect(context: *mut c_void, kind: u32, bytes: Bytes) {
        if bytes.len == 0 {
            return;
        }
        // The native function calls synchronously with an NSData buffer valid for this call.
        let context = unsafe { &mut *context.cast::<PasteboardData>() };
        let bytes = unsafe { std::slice::from_raw_parts(bytes.data, bytes.len) };
        match kind {
            0 => context.text.extend_from_slice(bytes),
            1 => context.html.extend_from_slice(bytes),
            2 => context.png.extend_from_slice(bytes),
            3 => context
                .paths
                .push(OsString::from_vec(bytes.to_vec()).into()),
            4 => context.application = Some(OsString::from_vec(bytes.to_vec()).into()),
            _ => {}
        }
    }
    let mut captured = PasteboardData::default();
    unsafe {
        rc_pasteboard_read(
            source.as_slice().into(),
            MAX_TEXT_BYTES,
            MAX_IMAGE_BYTES,
            MAX_DIMENSION,
            MAX_PIXELS,
            MAX_ROOTS,
            collect,
            (&mut captured as *mut PasteboardData).cast(),
        );
    }
    if let Some(files) = FileDrop::new(captured.paths) {
        return Some((ClipboardContent::file_drop(files), captured.application));
    }
    if !captured.png.is_empty() {
        match ClipboardImage::from_png(captured.png) {
            Ok(image) => return Some((ClipboardContent::picture(image), captured.application)),
            Err(error) => tracing::debug!(%error, "ignored invalid clipboard image"),
        }
    }
    let mut content = ClipboardContent::plain(String::from_utf8(captured.text).unwrap_or_default());
    content.html = String::from_utf8(captured.html)
        .ok()
        .filter(|html| !html.is_empty());
    (!content.text.is_empty() || content.html.is_some()).then_some((content, captured.application))
}

pub(super) fn write(
    content: &ClipboardContent,
    source: &[u8; 32],
    _: u64,
    permitted: impl FnOnce() -> bool,
) -> Result<Option<u32>> {
    let paths: Vec<Bytes> = content
        .files
        .iter()
        .flat_map(|files| files.paths())
        .map(|path| path.as_os_str().as_bytes().into())
        .collect();
    let html = content.html.as_deref().unwrap_or_default();
    let png = content.image.as_ref().map_or(&[][..], ClipboardImage::png);
    let _guard = PASTEBOARD.lock().unwrap();
    let expected = sequence();
    if !permitted() {
        return Ok(None);
    }
    let mut written = 0;
    let result = unsafe {
        rc_pasteboard_write(
            source.as_slice().into(),
            content.text.as_bytes().into(),
            html.as_bytes().into(),
            png.into(),
            paths.as_ptr(),
            paths.len(),
            expected,
            &mut written,
        )
    };
    match result {
        1 => Ok(Some(written)),
        0 => Ok(None),
        _ => Err(io::Error::other("could not write macOS clipboard").into()),
    }
}
