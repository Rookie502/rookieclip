//! Restore the frontmost app and paste only once it regains focus.

use std::ffi::CStr;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{
    macos as native,
    platform::{self, WindowHandle},
};

#[derive(Clone, Copy)]
pub(in crate::desktop) struct Target {
    pid: i32,
    window: usize,
}

impl Target {
    pub fn foreground() -> Option<Self> {
        let mut window = 0;
        let pid = unsafe { native::rc_desktop_frontmost(&mut window) };
        (pid > 0 && (pid as u32 != std::process::id() || window != 0))
            .then_some(Self { pid, window })
    }

    pub fn is_window(self, handle: WindowHandle) -> bool {
        self.window != 0 && self.window == unsafe { native::rc_desktop_window_id(handle.0) }
    }

    pub fn ready(self) -> bool {
        Self::foreground().is_some_and(|foreground| {
            foreground.pid == self.pid && (self.window == 0 || foreground.window == self.window)
        })
    }

    pub fn restore(self) {
        if !self.ready() {
            unsafe { native::rc_desktop_restore(self.pid, self.window) };
        }
    }
}

pub(in crate::desktop) fn activate_panel(window: WindowHandle, _: Option<Target>) {
    platform::activate(window);
}

pub(in crate::desktop) fn different_foreground(
    target: Target,
    quick: WindowHandle,
    history: WindowHandle,
) -> bool {
    Target::foreground().is_some_and(|front| {
        front.pid != target.pid && !front.is_window(quick) && !front.is_window(history)
    })
}

pub(in crate::desktop) fn keys_released() -> bool {
    unsafe { native::rc_desktop_keys_released() }
}

pub(in crate::desktop) fn paste(target: Target) -> bool {
    target.ready() && unsafe { native::rc_desktop_paste(target.pid) }
}

pub(in crate::desktop) fn uses_paste_host() -> bool {
    unsafe { native::rc_desktop_hosts_paste() }
}

pub(in crate::desktop) enum PasteResult {
    Sent,
    NeedsAccess,
    Failed,
}

struct PasteRequest {
    target: i32,
    sequence: u32,
    issued_at: u32,
    reply: mpsc::Sender<PasteResult>,
}

pub(in crate::desktop) fn submit_paste(
    target: Target,
    sequence: u32,
) -> Option<Receiver<PasteResult>> {
    static WORKER: OnceLock<Option<SyncSender<PasteRequest>>> = OnceLock::new();
    let worker = WORKER
        .get_or_init(|| {
            let (send, requests) = mpsc::sync_channel::<PasteRequest>(1);
            std::thread::Builder::new()
                .name("paste-host".into())
                .spawn(move || {
                    for request in requests {
                        let result = send_paste(&request).unwrap_or(PasteResult::Failed);
                        let _ = request.reply.send(result);
                    }
                })
                .ok()?;
            Some(send)
        })
        .as_ref()?;
    let (reply, result) = mpsc::channel();
    worker
        .try_send(PasteRequest {
            target: target.pid,
            sequence,
            issued_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_millis() as u32,
            reply,
        })
        .ok()?;
    Some(result)
}

fn send_paste(request: &PasteRequest) -> std::io::Result<PasteResult> {
    let mut path = [0; 104];
    if !unsafe { native::rc_desktop_paste_socket(path.as_mut_ptr(), path.len()) } {
        return Ok(PasteResult::Failed);
    }
    let bytes = unsafe { CStr::from_ptr(path.as_ptr()) }.to_bytes();
    let path = Path::new(std::ffi::OsStr::from_bytes(bytes));
    let mut socket = UnixStream::connect(path)?;
    let timeout = Some(Duration::from_millis(250));
    socket.set_write_timeout(timeout)?;
    socket.set_read_timeout(timeout)?;
    // RCPasteRequest in paste_ipc.h, shared by both supported Mac architectures.
    let fields = [
        1,
        request.target as u32,
        request.sequence,
        request.issued_at,
    ];
    let mut message = [0; 16];
    for (buffer, value) in message.as_chunks_mut::<4>().0.iter_mut().zip(fields) {
        buffer.copy_from_slice(&value.to_le_bytes());
    }
    socket.write_all(&message)?;
    let mut result = [0];
    socket.read_exact(&mut result)?;
    Ok(match result[0] {
        1 => PasteResult::Sent,
        2 => PasteResult::NeedsAccess,
        _ => PasteResult::Failed,
    })
}
