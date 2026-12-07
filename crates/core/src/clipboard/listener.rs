use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardOwner, RemoveClipboardFormatListener,
};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
    PostThreadMessageW, MSG, WM_CLIPBOARDUPDATE, WM_QUIT,
};

use crate::Result;

pub(super) struct Listener {
    id: u32,
    worker: Option<JoinHandle<Result<()>>>,
}

pub(super) struct Notice {
    sequence: u32,
    foreground: Option<u32>,
}

impl Notice {
    pub(super) fn foreground_if_current(&self, sequence: u32) -> Option<u32> {
        self.foreground.filter(|_| self.sequence == sequence)
    }
}

fn window_pid(window: HWND) -> Option<u32> {
    let mut pid = 0;
    if !window.0.is_null() {
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    }
    (pid != 0).then_some(pid)
}

pub(super) fn clipboard_owner_pid() -> Option<u32> {
    unsafe { GetClipboardOwner() }.ok().and_then(window_pid)
}

pub(super) fn process_path(pid: u32) -> Option<PathBuf> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buffer = vec![0; 32_768];
    let mut length = buffer.len() as u32;
    let result = unsafe {
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(process);
        result
    };
    result.ok()?;
    Some(std::ffi::OsString::from_wide(&buffer[..length as usize]).into())
}

impl Listener {
    pub(super) fn start(dirty: SyncSender<Notice>) -> Result<Self> {
        let (ready, startup) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("clipboard-listener".into())
            .spawn(move || listen(dirty, ready))?;
        match startup.recv() {
            Ok(id) => Ok(Self {
                id,
                worker: Some(worker),
            }),
            Err(_) => {
                worker
                    .join()
                    .map_err(|_| io::Error::other("clipboard listener panicked"))??;
                Err(io::Error::other("clipboard listener exited during startup").into())
            }
        }
    }

    pub(super) fn join(mut self) -> Result<()> {
        self.worker
            .take()
            .expect("listener worker is present until joined")
            .join()
            .map_err(|_| io::Error::other("clipboard listener panicked"))?
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            // Startup has already created this thread's message queue.
            if unsafe { PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok() {
                let _ = worker.join();
            }
        }
    }
}

fn listen(dirty: SyncSender<Notice>, ready: SyncSender<u32>) -> Result<()> {
    // Use a predefined window class. The message loop handles the posted
    // clipboard notifications directly, so no custom window procedure is needed.
    unsafe {
        let window = super::message_window()?;
        if let Err(err) = AddClipboardFormatListener(window) {
            let _ = DestroyWindow(window);
            return Err(err.into());
        }
        let result = if ready.try_send(GetCurrentThreadId()).is_ok() {
            drop(ready);
            let mut message = MSG::default();
            loop {
                match GetMessageW(&mut message, None, 0, 0).0 {
                    -1 => break Err(windows::core::Error::from_thread().into()),
                    0 => break Ok(()),
                    _ if message.hwnd == window && message.message == WM_CLIPBOARDUPDATE => {
                        let _ = dirty.try_send(Notice {
                            sequence: super::reader::sequence(),
                            foreground: window_pid(GetForegroundWindow()),
                        });
                    }
                    _ => {
                        DispatchMessageW(&message);
                    }
                }
            }
        } else {
            Ok(())
        };
        let _ = RemoveClipboardFormatListener(window);
        let _ = DestroyWindow(window);
        result
    }
}
