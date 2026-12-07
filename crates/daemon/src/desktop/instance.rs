//! Per-profile desktop ownership and a local request to reveal an existing window.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Launch {
    Quick,
    History,
    Hidden,
}

pub(super) struct Instance {
    _lock: File,
    request: PathBuf,
}

impl Instance {
    pub(super) fn acquire(database: &Path, launch: Launch) -> io::Result<Option<Self>> {
        if let Some(parent) = database
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let lock_path = sidecar(database, ".desktop-lock");
        let request = sidecar(database, ".desktop-open");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Self {
                _lock: lock,
                request,
            })),
            Err(TryLockError::WouldBlock) => {
                let action = match launch {
                    Launch::Quick => b'Q',
                    Launch::History => b'H',
                    Launch::Hidden => return Ok(None),
                };
                // Publish the whole request before the active desktop consumes it.
                let staging = sidecar(&request, &format!(".{}", std::process::id()));
                fs::write(&staging, [action])?;
                if let Err(error) = fs::rename(&staging, &request) {
                    let _ = fs::remove_file(staging);
                    return Err(error);
                }
                Ok(None)
            }
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    pub(super) fn take_request(&self) -> io::Result<Option<Launch>> {
        let current = sidecar(&self.request, ".reading");
        match fs::rename(&self.request, &current) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let mut byte = [0];
        let read = File::open(&current).and_then(|mut file| file.read_exact(&mut byte));
        let _ = fs::remove_file(current);
        read?;
        Ok(match byte[0] {
            b'Q' => Some(Launch::Quick),
            b'H' => Some(Launch::History),
            _ => None,
        })
    }
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_launch_reveals_the_existing_desktop_for_that_database() -> io::Result<()> {
        let root =
            std::env::temp_dir().join(format!("rookieclip-instance-test-{}", std::process::id()));
        let database = root.join("history.sqlite3");
        let first =
            Instance::acquire(&database, Launch::Hidden)?.expect("first launch owns the database");
        assert!(Instance::acquire(&database, Launch::Quick)?.is_none());
        assert!(matches!(first.take_request()?, Some(Launch::Quick)));
        assert!(Instance::acquire(&database, Launch::History)?.is_none());
        assert!(matches!(first.take_request()?, Some(Launch::History)));
        assert!(first.take_request()?.is_none());
        drop(first);
        assert!(Instance::acquire(&database, Launch::Hidden)?.is_some());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
