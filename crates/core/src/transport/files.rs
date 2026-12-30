//! Framed file drops. Only relative names cross the wire. The receiver publishes
//! a directory after every chunk and whole-file digest has been verified.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::file_drop::{FileDrop, MAX_ROOTS};
use crate::Result;

use super::{protocol_error, tls::Session, ACCEPTED};

const CHUNK_SIZE: usize = 1024 * 1024;
const CHUNK_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_MANIFEST: usize = 1024 * 1024;
const MAX_ENTRIES: usize = 2048;
const MAX_DEPTH: usize = 32;
pub(super) const MAX_TRANSFER_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_CACHE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_CACHED_TRANSFERS: usize = 128;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    // Components, rather than a platform path or a separator-based filename.
    relative: Vec<String>,
    // None means a directory, including one with no children.
    size: Option<u64>,
    modified_ms: Option<u64>,
}

struct Source {
    path: PathBuf,
    modified: std::time::SystemTime,
}

pub(super) struct OutgoingFiles {
    entries: Vec<Entry>,
    sources: Vec<Option<Source>>,
}

impl OutgoingFiles {
    pub(super) fn prepare(drop: &FileDrop, limit: u64) -> Result<Self> {
        let mut plan = Self {
            entries: Vec::new(),
            sources: Vec::new(),
        };
        let mut top_names = HashSet::new();
        for path in drop.paths() {
            // A normal-looking path may still traverse a junction higher up.
            for ancestor in path.ancestors() {
                reject_reparse(&fs::symlink_metadata(ancestor)?)?;
            }
            let metadata = fs::symlink_metadata(path)?;
            let original = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| protocol_error("file name is not Unicode"))?;
            validate_component(original)?;
            let name = unique_root(original, metadata.is_dir(), &mut top_names)?;
            plan.walk(path, vec![name])?;
        }
        if validate(&plan.entries)? > limit {
            return Err(protocol_error("文件批次超过本机设置的同步上限"));
        }
        Ok(plan)
    }

    fn walk(&mut self, source: &Path, relative: Vec<String>) -> Result<()> {
        if self.entries.len() >= MAX_ENTRIES || relative.len() > MAX_DEPTH {
            return Err(protocol_error(
                "file selection contains too many files or nested folders",
            ));
        }
        let metadata = fs::symlink_metadata(source)?;
        reject_reparse(&metadata)?;
        let modified = metadata.modified()?;
        let modified_ms = modified
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok());
        let size = if metadata.is_dir() {
            None
        } else if metadata.is_file() {
            Some(metadata.len())
        } else {
            return Err(protocol_error(
                "selection must contain regular files and folders",
            ));
        };
        self.entries.push(Entry {
            relative: relative.clone(),
            size,
            modified_ms,
        });
        self.sources.push(size.map(|_| Source {
            path: source.to_owned(),
            modified,
        }));
        if metadata.is_dir() {
            for child in fs::read_dir(source)? {
                let child = child?;
                let name = child
                    .file_name()
                    .into_string()
                    .map_err(|_| protocol_error("file name is not Unicode"))?;
                validate_component(&name)?;
                let mut path = relative.clone();
                path.push(name);
                self.walk(&child.path(), path)?;
            }
        }
        Ok(())
    }

    pub(super) fn send(self, session: &mut Session) -> Result<()> {
        let manifest = serde_json::to_vec(&self.entries)?;
        if manifest.len() > MAX_MANIFEST {
            return Err(protocol_error("file manifest exceeds 1 MiB"));
        }
        session.set_deadline(CHUNK_TIMEOUT);
        session.write_all(&(manifest.len() as u32).to_be_bytes())?;
        session.write_all(&manifest)?;
        session.flush()?;
        let mut ready = [0];
        session.read_exact(&mut ready)?;
        if ready != ACCEPTED {
            return Err(protocol_error("peer declined the file manifest"));
        }
        let mut buffer = vec![0; CHUNK_SIZE];
        for (entry, source) in self.entries.into_iter().zip(self.sources) {
            if let (Some(size), Some(source)) = (entry.size, source) {
                send_file(session, &source, size, &mut buffer)?;
            }
        }
        session.set_deadline(CHUNK_TIMEOUT);
        session.flush()?;
        Ok(())
    }
}

fn send_file(session: &mut Session, source: &Source, size: u64, buffer: &mut [u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Open the reparse point itself if the path was replaced after enumeration.
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let mut file = options.open(&source.path)?;
    check_source(&file, source, size)?;
    let mut whole = Sha256::new();
    let mut left = size;
    while left != 0 {
        let len = left.min(buffer.len() as u64) as usize;
        let chunk = &mut buffer[..len];
        file.read_exact(chunk)?;
        whole.update(&*chunk);
        session.set_deadline(CHUNK_TIMEOUT);
        session.write_all(&Sha256::digest(&*chunk))?;
        session.write_all(chunk)?;
        left -= len as u64;
    }
    check_source(&file, source, size)?;
    session.set_deadline(CHUNK_TIMEOUT);
    session.write_all(&whole.finalize())?;
    Ok(())
}

fn check_source(file: &File, source: &Source, size: u64) -> Result<()> {
    let metadata = file.metadata()?;
    reject_reparse(&metadata)?;
    if !metadata.is_file() || metadata.len() != size || metadata.modified()? != source.modified {
        return Err(protocol_error("source file changed during transfer"));
    }
    Ok(())
}

/// Receives file drops beside the configured history database. Published batches
/// remain available for Explorer to paste later.
#[derive(Clone)]
pub struct FileCache {
    root: PathBuf,
}

impl FileCache {
    pub fn for_database(database: &Path) -> Result<Self> {
        let mut root = database.as_os_str().to_os_string();
        root.push(".files");
        Ok(Self {
            root: std::path::absolute(PathBuf::from(root))?,
        })
    }

    /// Cache paths, even if re-copied without the clipboard marker, stay local.
    pub fn contains(&self, drop: &FileDrop) -> bool {
        let Ok(root) = self.root.canonicalize() else {
            return false;
        };
        drop.paths().iter().any(|path| {
            path.canonicalize()
                .is_ok_and(|path| same_or_below(&path, &root))
        })
    }

    pub(super) fn receive(
        &self,
        session: &mut Session,
        limit: u64,
        peer: super::Fingerprint,
    ) -> Result<ReceivedDrop> {
        session.set_deadline(CHUNK_TIMEOUT);
        let mut len = [0; 4];
        session.read_exact(&mut len)?;
        let len = u32::from_be_bytes(len) as usize;
        if !(1..=MAX_MANIFEST).contains(&len) {
            return Err(protocol_error("invalid file manifest size"));
        }
        let mut bytes = vec![0; len];
        session.read_exact(&mut bytes)?;
        let entries: Vec<Entry> = serde_json::from_slice(&bytes)?;
        let total = validate(&entries)?;
        if total > limit {
            return Err(protocol_error("文件批次超过接收端设置的同步上限"));
        }
        self.check_capacity(total)?;
        let stage = Stage::new(&self.root)?;
        session.write_all(&ACCEPTED)?;
        session.flush()?;

        let mut digests = Vec::with_capacity(entries.len());
        let mut buffer = vec![0; CHUNK_SIZE];
        for entry in &entries {
            let path = entry
                .relative
                .iter()
                .fold(stage.path.clone(), |base, name| base.join(name));
            if let Some(size) = entry.size {
                let digest = receive_file(session, &path, entry, size, &mut buffer)?;
                if cfg!(windows) {
                    digests.push(digest);
                }
            } else {
                fs::create_dir(path)?;
            }
        }
        self.publish(stage, peer, entries, digests)
    }

    fn publish(
        &self,
        mut stage: Stage,
        peer: super::Fingerprint,
        entries: Vec<Entry>,
        digests: Vec<[u8; 32]>,
    ) -> Result<ReceivedDrop> {
        // The history key includes the absolute paths. Give repeat deliveries
        // stable paths without ever overwriting a previously published file.
        let mut reuse = None;
        if cfg!(windows) {
            let mut identity = Sha256::new();
            identity.update(peer);
            for entry in &entries {
                identity.update(serde_json::to_vec(&(&entry.relative, entry.size))?);
            }
            for digest in &digests {
                identity.update(digest);
            }
            let id = format!("{:x}", identity.finalize());
            let cached = self.root.join(&id[..32]);
            if !cached.try_exists()? {
                stage.final_path = cached;
            } else if matches_cached_batch(&cached, &entries, &digests).unwrap_or(false) {
                reuse = Some(cached);
            }
        }
        let (directory, owned) = if let Some(cached) = reuse {
            (cached, None)
        } else {
            fs::rename(&stage.path, &stage.final_path)?;
            stage.path = std::mem::take(&mut stage.final_path);
            (stage.path.clone(), Some(stage))
        };
        let paths = entries
            .into_iter()
            .filter(|entry| entry.relative.len() == 1)
            .map(|entry| directory.join(&entry.relative[0]))
            .collect();
        let drop =
            FileDrop::new(paths).ok_or_else(|| protocol_error("invalid published file paths"))?;
        Ok(ReceivedDrop { drop, stage: owned })
    }

    fn check_capacity(&self, bytes: u64) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        reject_reparse(&fs::symlink_metadata(&self.root)?)?;
        let mut budget = MAX_CACHE_BYTES - bytes;
        let mut remaining = (MAX_ENTRIES + 1) * MAX_CACHED_TRANSFERS;
        for (index, child) in fs::read_dir(&self.root)?.enumerate() {
            if index >= MAX_CACHED_TRANSFERS {
                return Err(protocol_error(
                    "file clipboard cache has reached its batch limit",
                ));
            }
            count_usage(&child?.path(), &mut budget, &mut remaining, 0)?;
        }
        Ok(())
    }
}

fn same_or_below(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let path = path.to_string_lossy().to_lowercase();
        let root = root.to_string_lossy().to_lowercase();
        Path::new(&path).starts_with(Path::new(&root))
    }
    #[cfg(not(windows))]
    path.starts_with(root)
}

fn count_usage(path: &Path, budget: &mut u64, remaining: &mut usize, depth: usize) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(protocol_error(
            "file clipboard cache exceeds its directory depth limit",
        ));
    }
    *remaining = remaining
        .checked_sub(1)
        .ok_or_else(|| protocol_error("file clipboard cache has too many entries"))?;
    let metadata = fs::symlink_metadata(path)?;
    reject_reparse(&metadata)?;
    if metadata.is_dir() {
        for child in fs::read_dir(path)? {
            count_usage(&child?.path(), budget, remaining, depth + 1)?;
        }
    } else {
        *budget = budget
            .checked_sub(metadata.len())
            .ok_or_else(|| protocol_error("file clipboard cache would exceed 4 GiB"))?;
    }
    Ok(())
}

struct Stage {
    path: PathBuf,
    final_path: PathBuf,
    retained: bool,
}

impl Stage {
    fn new(root: &Path) -> Result<Self> {
        let mut random = [0; 16];
        SystemRandom::new()
            .fill(&mut random)
            .map_err(|_| protocol_error("system randomness unavailable"))?;
        let id: String = random
            .into_iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let path = root.join(format!("{id}.partial"));
        let final_path = root.join(id);
        fs::create_dir(&path)?;
        Ok(Self {
            path,
            final_path,
            retained: false,
        })
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.retained {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

pub(super) struct ReceivedDrop {
    pub(super) drop: FileDrop,
    stage: Option<Stage>,
}

impl ReceivedDrop {
    pub(super) fn retain(mut self) {
        if let Some(stage) = &mut self.stage {
            stage.retained = true;
        }
    }
}

fn receive_file(
    session: &mut Session,
    path: &Path,
    entry: &Entry,
    size: u64,
    buffer: &mut [u8],
) -> Result<[u8; 32]> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut whole = Sha256::new();
    let mut expected = [0; 32];
    let mut left = size;
    while left != 0 {
        let len = left.min(buffer.len() as u64) as usize;
        let chunk = &mut buffer[..len];
        session.set_deadline(CHUNK_TIMEOUT);
        session.read_exact(&mut expected)?;
        session.read_exact(chunk)?;
        if <[u8; 32]>::from(Sha256::digest(&*chunk)) != expected {
            return Err(protocol_error("file chunk SHA-256 mismatch"));
        }
        whole.update(&*chunk);
        file.write_all(chunk)?;
        left -= len as u64;
    }
    session.set_deadline(CHUNK_TIMEOUT);
    session.read_exact(&mut expected)?;
    if <[u8; 32]>::from(whole.finalize()) != expected {
        return Err(protocol_error("whole-file SHA-256 mismatch"));
    }
    if let Some(modified) = entry
        .modified_ms
        .and_then(|ms| UNIX_EPOCH.checked_add(Duration::from_millis(ms)))
    {
        file.set_modified(modified)?;
    }
    file.sync_all()?;
    Ok(expected)
}

fn matches_cached_batch(root: &Path, entries: &[Entry], digests: &[[u8; 32]]) -> Result<bool> {
    // Reject extra files, symlinks and junctions before inspecting individual paths.
    let mut remaining = entries.len() + 1;
    let mut budget = MAX_TRANSFER_BYTES;
    count_usage(root, &mut budget, &mut remaining, 0)?;
    if remaining != 0 {
        return Ok(false);
    }
    let mut expected = digests.iter();
    for entry in entries {
        let path = entry
            .relative
            .iter()
            .fold(root.to_owned(), |base, name| base.join(name));
        let meta = fs::symlink_metadata(&path)?;
        reject_reparse(&meta)?;
        if let Some(size) = entry.size {
            if !meta.is_file() || meta.len() != size {
                return Ok(false);
            }
            let mut digest = Sha256::new();
            std::io::copy(&mut File::open(path)?.take(size + 1), &mut digest)?;
            if expected.next() != Some(&<[u8; 32]>::from(digest.finalize())) {
                return Ok(false);
            }
        } else if !meta.is_dir() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn reject_reparse(metadata: &Metadata) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x0400 != 0 {
            return Err(protocol_error("file drop cannot contain a reparse point"));
        }
    }
    if metadata.file_type().is_symlink() {
        return Err(protocol_error("file drop cannot contain a symbolic link"));
    }
    Ok(())
}

fn validate(entries: &[Entry]) -> Result<u64> {
    if entries.is_empty() || entries.len() > MAX_ENTRIES {
        return Err(protocol_error("invalid file manifest entry count"));
    }
    let mut seen = HashMap::new();
    let mut roots = 0;
    let mut total = 0u64;
    for entry in entries {
        let len = entry.relative.len();
        if !(1..=MAX_DEPTH).contains(&len) {
            return Err(protocol_error("invalid relative file path depth"));
        }
        for component in &entry.relative {
            validate_component(component)?;
        }
        let folded: Vec<_> = entry
            .relative
            .iter()
            .map(|name| name.to_uppercase())
            .collect();
        if len == 1 {
            roots += 1;
        } else if seen.get(&folded[..len - 1]) != Some(&true) {
            return Err(protocol_error(
                "file manifest is missing its parent directory",
            ));
        }
        if seen.insert(folded, entry.size.is_none()).is_some() {
            return Err(protocol_error("file manifest contains duplicate paths"));
        }
        total = total.saturating_add(entry.size.unwrap_or(0));
        if total > MAX_TRANSFER_BYTES || roots > MAX_ROOTS {
            return Err(protocol_error(
                "file selection exceeds the 2 GiB or root-count limit",
            ));
        }
    }
    Ok(total)
}

fn validate_component(name: &str) -> Result<()> {
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name.encode_utf16().count() > 255
        || name.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        })
    {
        return Err(protocol_error(
            "file manifest contains an unsafe Windows name",
        ));
    }
    let device = name
        .split('.')
        .next()
        .unwrap()
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        device.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].into_iter().any(|prefix| {
        matches!(
            device.strip_prefix(prefix),
            Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        )
    }) {
        return Err(protocol_error(
            "file manifest contains a reserved Windows device name",
        ));
    }
    Ok(())
}

fn unique_root(name: &str, directory: bool, names: &mut HashSet<String>) -> Result<String> {
    if names.insert(name.to_uppercase()) {
        return Ok(name.into());
    }
    let (stem, extension) = if directory {
        (name, None)
    } else {
        let path = Path::new(name);
        (
            path.file_stem()
                .and_then(|part| part.to_str())
                .unwrap_or(name),
            path.extension().and_then(|part| part.to_str()),
        )
    };
    for number in 2..=MAX_ROOTS {
        let mut candidate = format!("{stem} ({number})");
        if let Some(extension) = extension {
            candidate.push('.');
            candidate.push_str(extension);
        }
        validate_component(&candidate)?;
        if names.insert(candidate.to_uppercase()) {
            return Ok(candidate);
        }
    }
    Err(protocol_error(
        "could not assign unique file names for the selection",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(parts: &[&str], size: u64) -> Entry {
        Entry {
            relative: parts.iter().map(|part| (*part).into()).collect(),
            size: Some(size),
            modified_ms: None,
        }
    }

    #[cfg(windows)]
    #[test]
    fn cached_files_require_matching_sender_name_and_contents() -> Result<()> {
        let temp = Stage::new(&std::env::temp_dir())?;
        let cache = FileCache {
            root: temp.path.clone(),
        };
        let receive = |peer, name: &str, data: &[u8]| -> Result<PathBuf> {
            let stage = Stage::new(&cache.root)?;
            fs::write(stage.path.join(name), data)?;
            let batch = cache.publish(
                stage,
                [peer; 32],
                vec![file(&[name], data.len() as u64)],
                vec![Sha256::digest(data).into()],
            )?;
            let path = batch.drop.paths()[0].clone();
            batch.retain();
            Ok(path)
        };
        let first = receive(1, "test.png", b"abc")?;
        assert_eq!(first, receive(1, "test.png", b"abc")?);
        assert_ne!(first, receive(1, "test.png", b"def")?);
        assert_ne!(first, receive(2, "test.png", b"abc")?);
        assert_ne!(first, receive(1, "new.png", b"abc")?);
        fs::write(&first, b"xyz")?;
        assert_ne!(first, receive(1, "test.png", b"abc")?);
        assert_eq!(fs::read(first)?, b"xyz");
        Ok(())
    }

    #[test]
    fn file_manifest_accepts_nested_files_and_rejects_destination_aliases() -> Result<()> {
        let mut directory = file(&["文档"], 0);
        directory.size = None;
        assert_eq!(validate(&[directory, file(&["文档", "数据.bin"], 42)])?, 42);
        for invalid in [
            "..",
            "C:drive",
            "name:alternate",
            "AUX.txt",
            "COM¹.dat",
            "trail.",
            "a/b",
            "a\\b",
        ] {
            assert!(validate(&[file(&[invalid], 0)]).is_err(), "{invalid}");
        }
        assert!(validate(&[file(&["same"], 1), file(&["SAME"], 1)]).is_err());
        assert!(validate(&[file(&["unlisted", "child"], 1)]).is_err());
        assert!(validate(&[file(&["big"], MAX_TRANSFER_BYTES + 1)]).is_err());
        Ok(())
    }
}
