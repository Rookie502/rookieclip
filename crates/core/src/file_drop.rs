//! Local paths carried by the Windows file clipboard.

use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

pub const MAX_ROOTS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDrop(Vec<PathBuf>);

impl FileDrop {
    pub fn new(paths: Vec<PathBuf>) -> Option<Self> {
        if paths.is_empty() || paths.len() > MAX_ROOTS || paths.iter().any(|path| !local_path(path))
        {
            return None;
        }
        Some(Self(paths))
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.0
    }

    /// Identity of the published clipboard path list, used by the source marker.
    pub fn hash(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"\xffRookieClip file paths");
        for path in &self.0 {
            let bytes = path.as_os_str().as_encoded_bytes();
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
        hash.finalize().into()
    }
}

fn local_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;

        if !matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        {
            return false;
        }
    }
    for item in path.components() {
        match item {
            Component::ParentDir => return false,
            Component::Normal(name)
                if name
                    .as_encoded_bytes()
                    .iter()
                    .any(|byte| matches!(*byte, b':' | 0)) =>
            {
                return false
            }
            _ => {}
        }
    }
    path.file_name().is_some()
}
