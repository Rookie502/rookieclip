use std::io;
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, GetMessageW, PostThreadMessageW, MSG, WM_CLIPBOARDUPDATE,
    WM_QUIT,
};

use crate::Result;

pub(super) struct Listener {
    id: u32,
    worker: Option<JoinHandle<Result<()>>>,
}

impl Listener {
    pub(super) fn start(dirty: SyncSender<()>) -> Result<Self> {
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

fn listen(dirty: SyncSender<()>, ready: SyncSender<u32>) -> Result<()> {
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
                        let _ = dirty.try_send(());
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
