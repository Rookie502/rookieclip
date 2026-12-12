//! Filesystem paths carried by the platform clipboard.

#[cfg(windows)]
use std::path::Prefix;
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
            #[cfg(windows)]
            if unc_parts(path).is_some() && !mapped_unc_path(path) {
                // Passive capture may inspect an existing mapping. Do not initiate
                // a connection to a server named by arbitrary clipboard data.
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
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
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return false;
        };
        let allowed = match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => true,
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                [server, share].into_iter().all(|part| {
                    !part.is_empty()
                        && part != "."
                        && part != ".."
                        && !part
                            .as_encoded_bytes()
                            .iter()
                            .any(|b| matches!(*b, b':' | 0))
                })
            }
            _ => false,
        };
        if !allowed {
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

#[cfg(windows)]
fn unc_parts(path: &Path) -> Option<Vec<&std::ffi::OsStr>> {
    let mut components = path.components();
    let Component::Prefix(prefix) = components.next()? else {
        return None;
    };
    let (server, share) = match prefix.kind() {
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => (server, share),
        _ => return None,
    };
    let mut parts = vec![server, share];
    for part in components {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => parts.push(name),
            _ => return None,
        }
    }
    Some(parts)
}

#[cfg(windows)]
fn mapping_contains(path: &[&std::ffi::OsStr], mapping: &Path) -> bool {
    unc_parts(mapping).is_some_and(|parts| {
        parts.len() <= path.len()
            && parts
                .iter()
                .zip(path)
                .all(|(mapped, requested)| mapped.eq_ignore_ascii_case(requested))
    })
}

#[cfg(windows)]
fn mapped_unc_path(path: &Path) -> bool {
    use std::os::windows::ffi::OsStringExt;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::NO_ERROR;
    use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;

    let Some(parts) = unc_parts(path) else {
        return false;
    };
    let drives = unsafe { GetLogicalDrives() };
    let mut remote = [0; 1024];
    for index in 0..26 {
        if drives & (1 << index) == 0 {
            continue;
        }
        let name = [u16::from(b'A') + index, u16::from(b':'), 0];
        let mut length = remote.len() as u32;
        let result = unsafe {
            WNetGetConnectionW(
                PCWSTR(name.as_ptr()),
                Some(PWSTR(remote.as_mut_ptr())),
                &mut length,
            )
        };
        if result == NO_ERROR {
            let end = remote
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(remote.len());
            let mapping = std::ffi::OsString::from_wide(&remote[..end]);
            if mapping_contains(&parts, Path::new(&mapping)) {
                return true;
            }
        }
    }
    false
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;

    #[test]
    fn mapped_unc_uses_share_and_directory_boundaries() {
        let parts = unc_parts(Path::new(r"\\?\UNC\SERVER\Share\backups\archive.bin")).unwrap();
        assert!(mapping_contains(&parts, Path::new(r"\\server\share")));
        assert!(mapping_contains(
            &parts,
            Path::new(r"\\server\share\backups")
        ));
        assert!(!mapping_contains(
            &parts,
            Path::new(r"\\server\share\backup")
        ));
        assert!(!mapping_contains(&parts, Path::new(r"\\server\other")));
    }

    #[test]
    #[ignore = "requires a read-only large file on an active SMB mapping"]
    fn reads_real_smb_metadata_from_both_path_forms() -> std::io::Result<()> {
        let size = |name| -> std::io::Result<u64> {
            let path = std::env::var_os(name).expect("set the SMB fixture path");
            Ok(FileDrop::new(vec![PathBuf::from(path)])
                .unwrap()
                .root_file_sizes()?
                .largest)
        };
        let mapped = size("ROOKIECLIP_TEST_MAPPED_SMB_FILE")?;
        assert!(mapped >= 64 * crate::config::MIB);
        assert_eq!(mapped, size("ROOKIECLIP_TEST_MAPPED_SMB_UNC")?);
        println!("Verified metadata through both Windows path forms ({mapped} bytes).");
        Ok(())
    }
}
