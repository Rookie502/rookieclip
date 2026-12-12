//! A temporary reader owned by the resident while the desktop is switching.
//! Only local history is updated. No clipboard writes or network connections.

use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use crate::config::{Preferences, MIB};
use crate::model::ClipboardContent;
use crate::storage::{ClipOrigin, History};
use crate::Result;

pub struct UpdateCapture(mpsc::Sender<()>);

impl UpdateCapture {
    pub fn start(database: PathBuf, baseline: u32) -> std::io::Result<Self> {
        let (stop, stopped) = mpsc::channel();
        std::thread::Builder::new()
            .name("update-clipboard".into())
            .spawn(move || {
                if let Err(error) = capture(database, baseline, stopped) {
                    tracing::warn!(%error, "update clipboard reader stopped");
                }
            })?;
        Ok(Self(stop))
    }
}

impl Drop for UpdateCapture {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

fn capture(database: PathBuf, mut last: u32, stopped: mpsc::Receiver<()>) -> Result<()> {
    History::check_update_schema(&database)?;
    let source = History::read_local_source(&database)?;
    #[cfg(windows)]
    let _ole = super::reader::Ole::initialize()?;
    #[cfg(windows)]
    let formats = super::reader::Formats::register()?;
    let mut last_hash = None;
    loop {
        let stopping =
            stopped.recv_timeout(Duration::from_millis(45)) != Err(RecvTimeoutError::Timeout);
        let sequence = super::sequence();
        if sequence != last {
            last = sequence;
            let prefs = History::preferences(&database)?;
            if !prefs.private_mode {
                #[cfg(windows)]
                let item = {
                    let application = super::listener::clipboard_owner_pid()
                        .and_then(super::listener::process_path);
                    super::reader::read(&formats, &source)
                        .ok()
                        .flatten()
                        .map(|value| (value, application))
                };
                #[cfg(target_os = "macos")]
                let item = super::platform::read(&source);
                if let Some((content, application)) = item {
                    if sequence == super::sequence()
                        && !prefs.ignored_source(application.as_deref())
                        && admits(&prefs, &content)
                        && (!prefs.ignore_duplicates || last_hash != Some(content.hash()))
                    {
                        let mut history = History::open(&database)?;
                        let origin = application.map_or(ClipOrigin::Unknown, ClipOrigin::App);
                        history.insert_content_from(&content, origin)?;
                        last_hash = Some(content.hash());
                        history.prune(&prefs.storage())?;
                    }
                }
            }
        }
        if stopping {
            return Ok(());
        }
    }
}

fn admits(prefs: &Preferences, content: &ClipboardContent) -> bool {
    if let Some(files) = &content.files {
        return prefs.save_files
            && files.root_file_sizes().is_ok_and(|sizes| {
                sizes.largest <= u64::from(prefs.file_history_mib) * MIB
                    && (!prefs.sync_files || sizes.largest <= u64::from(prefs.file_sync_mib) * MIB)
            });
    }
    if let Some(image) = &content.image {
        return prefs.save_images && image.png().len() as u64 <= u64::from(prefs.image_mib) * MIB;
    }
    content.text.trim().chars().count() >= prefs.min_text_chars as usize
}
