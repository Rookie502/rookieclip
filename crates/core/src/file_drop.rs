//! Local paths carried by the Windows file clipboard.

use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

pub const MAX_ROOTS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDrop(Vec<PathBuf>);

#[derive(Default)]
pub struct RootFileSizes {
    pub largest: u64,
    pub total: u64,
    pub has_directories: bool,
}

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

    /// Reads the selected paths' attributes without opening files or listing folders.
    pub fn root_file_sizes(&self) -> std::io::Result<RootFileSizes> {
        let mut sizes = RootFileSizes::default();
        for path in self.paths() {
            let metadata = std::fs::metadata(path)?;
            if metadata.is_file() {
                sizes.largest = sizes.largest.max(metadata.len());
                sizes.total = sizes.total.saturating_add(metadata.len());
            } else {
                sizes.has_directories |= metadata.is_dir();
            }
        }
        Ok(sizes)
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
