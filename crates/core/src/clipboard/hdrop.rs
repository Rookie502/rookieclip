//! UTF-16 DROPFILES blocks used by modern Windows copy and paste.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use crate::file_drop::{FileDrop, MAX_ROOTS};

const HEADER_SIZE: usize = 20;
const MAX_DROP_BYTES: usize = 1024 * 1024;
pub(super) const COPY: u32 = 1;

pub(super) fn offers_copy(effect: u32) -> bool {
    const MOVE: u32 = 2;
    effect & COPY != 0 && effect & MOVE == 0
}

pub(crate) fn decode(data: &[u8]) -> Option<FileDrop> {
    if data.len() < HEADER_SIZE || data.len() > MAX_DROP_BYTES {
        return None;
    }
    let offset = u32::from_le_bytes(data[..4].try_into().ok()?) as usize;
    let wide = i32::from_le_bytes(data[16..20].try_into().ok()?);
    if offset < HEADER_SIZE || !offset.is_multiple_of(2) || wide == 0 {
        return None;
    }
    let mut paths = Vec::new();
    let mut name = Vec::new();
    for pair in data.get(offset..)?.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes(*pair);
        if unit != 0 {
            name.push(unit);
        } else if name.is_empty() {
            return FileDrop::new(paths);
        } else {
            paths.push(PathBuf::from(OsString::from_wide(&name)));
            if paths.len() > MAX_ROOTS {
                return None;
            }
            name.clear();
        }
    }
    None
}

pub(crate) fn encode(drop: &FileDrop) -> Vec<u8> {
    let mut bytes = vec![0; HEADER_SIZE];
    bytes[..4].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
    bytes[16..20].copy_from_slice(&1_u32.to_le_bytes());
    for path in drop.paths() {
        bytes.extend(
            path.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .flat_map(u16::to_le_bytes),
        );
    }
    bytes.extend([0, 0]);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropfiles_round_trips_unicode_and_requires_complete_input() {
        let drop = FileDrop::new(vec![
            PathBuf::from(r"C:\cache\中文 📄.txt"),
            PathBuf::from(r"C:\cache\文件夹"),
            PathBuf::from(r"\\server\share\大文件.iso"),
            PathBuf::from(r"\\?\UNC\server\share\路径\大文件.zip"),
        ])
        .unwrap();
        let bytes = encode(&drop);
        assert_eq!(decode(&bytes), Some(drop));
        assert!(decode(&bytes[..bytes.len() - 2]).is_none());
        assert!(FileDrop::new(vec![PathBuf::from(r"C:\doc\..\file.txt")]).is_none());
        assert!(FileDrop::new(vec![PathBuf::from(r"\\server\share\..\file.txt")]).is_none());
        assert!(FileDrop::new(vec![PathBuf::from(r"\\server\share\file.txt:stream")]).is_none());
        assert!(FileDrop::new(vec![PathBuf::from(r"\\.\PhysicalDrive0")]).is_none());
    }

    #[test]
    fn shell_copy_can_offer_a_link_but_cut_is_excluded() {
        assert!(offers_copy(COPY));
        assert!(offers_copy(COPY | 4));
        assert!(!offers_copy(2));
        assert!(!offers_copy(4));
        assert!(!offers_copy(COPY | 2));
    }
}
