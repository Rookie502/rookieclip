//! Local clipboard history. A capture host owns its writer connection on the
//! storage worker; separate history queries open read-only connections.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior,
};
use serde::Serialize;

use crate::config::{looks_sensitive, Preferences, Settings};
use crate::image_clip::{ClipboardImage, ImageDimensions, MAX_IMAGE_BYTES};
use crate::model::{text_hash, ClipboardContent};
use crate::Result;

const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
const SCHEMA_VERSION: u32 = 8;

const CREATE_CLIPS: &str = "
    CREATE TABLE clips (
        id INTEGER PRIMARY KEY,
        created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
        text TEXT NOT NULL,
        hash BLOB NOT NULL UNIQUE CHECK(length(hash) = 32),
        size INTEGER NOT NULL CHECK(size >= 0),
        pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0, 1))
    );";

const CREATE_SEARCH_INDEX: &str = "
    CREATE VIRTUAL TABLE clips_fts USING fts5(
        text, content='clips', content_rowid='id', tokenize='trigram'
    );
    CREATE TRIGGER clips_fts_insert AFTER INSERT ON clips BEGIN
        INSERT INTO clips_fts(rowid, text) VALUES (new.id, new.text);
    END;
    CREATE TRIGGER clips_fts_delete AFTER DELETE ON clips BEGIN
        INSERT INTO clips_fts(clips_fts, rowid, text) VALUES ('delete', old.id, old.text);
    END;
    CREATE TRIGGER clips_fts_update AFTER UPDATE OF text ON clips WHEN old.text IS NOT new.text BEGIN
        INSERT INTO clips_fts(clips_fts, rowid, text) VALUES ('delete', old.id, old.text);
        INSERT INTO clips_fts(rowid, text) VALUES (new.id, new.text);
    END;
    INSERT INTO clips_fts(clips_fts) VALUES ('rebuild');";

const ADD_HTML_AND_SOURCE: &str = "
    ALTER TABLE clips ADD COLUMN html TEXT;
    CREATE TABLE local_clipboard (
        id INTEGER PRIMARY KEY CHECK(id = 1),
        source BLOB NOT NULL CHECK(length(source) = 32)
    );
    INSERT INTO local_clipboard VALUES (1, randomblob(32));";

const ADD_TRANSPORT: &str = "
    CREATE TABLE transport_identity (
        id INTEGER PRIMARY KEY CHECK(id = 1),
        certificate BLOB NOT NULL,
        protected_key BLOB NOT NULL
    );
    CREATE TABLE paired_peers (
        node_id TEXT PRIMARY KEY,
        fingerprint BLOB NOT NULL UNIQUE CHECK(length(fingerprint) = 32)
    );";

const ADD_IMAGES: &str = "
    ALTER TABLE clips ADD COLUMN image_width INTEGER;
    ALTER TABLE clips ADD COLUMN image_height INTEGER;";

const ADD_DESKTOP_FIELDS: &str = "
    ALTER TABLE clips ADD COLUMN source_app TEXT;
    ALTER TABLE clips ADD COLUMN remote INTEGER NOT NULL DEFAULT 0 CHECK(remote IN (0, 1));
    ALTER TABLE local_clipboard ADD COLUMN sync_enabled INTEGER NOT NULL DEFAULT 0 CHECK(sync_enabled IN (0, 1));";

const ADD_FILE_HISTORY: &str = "
    ALTER TABLE clips ADD COLUMN file_paths BLOB;
    ALTER TABLE clips ADD COLUMN file_count INTEGER CHECK(file_count BETWEEN 1 AND 128);";

const ADD_PREFERENCES_AND_DEVICES: &str = "
    ALTER TABLE clips ADD COLUMN source_peer TEXT;
    ALTER TABLE clips ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0 CHECK(favorite IN (0, 1));
    CREATE TABLE device_labels (
        node_id TEXT PRIMARY KEY,
        host_name TEXT NOT NULL,
        alias TEXT
    );
    CREATE TABLE preferences (
        id INTEGER PRIMARY KEY CHECK(id = 1),
        json TEXT NOT NULL
    );";

const PRUNE_OVER_BUDGET: &str = "
    WITH pinned_usage AS (
        SELECT COUNT(*) AS entries, COALESCE(SUM(size), 0) AS bytes
        FROM clips WHERE pinned = 1
    ),
    newest_first AS (
        SELECT id,
               ROW_NUMBER() OVER newest AS entries,
               SUM(size) OVER newest AS bytes
        FROM clips WHERE pinned = 0
        WINDOW newest AS (
            ORDER BY created_at DESC, id DESC ROWS UNBOUNDED PRECEDING
        )
    )
    DELETE FROM clips WHERE id IN (
        SELECT id FROM newest_first CROSS JOIN pinned_usage
        WHERE newest_first.entries > ?1 - pinned_usage.entries
           OR newest_first.bytes > ?2 - pinned_usage.bytes
    )";

/// A stored capture with its history identifier and both representations.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct HistoryEntry {
    pub id: i64,
    #[serde(flatten)]
    pub content: ClipboardContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageDimensions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_count: Option<u32>,
    #[serde(skip)]
    pub created_at: i64,
    #[serde(skip)]
    pub origin: ClipOrigin,
    #[serde(skip)]
    pub image_hash: Option<[u8; 32]>,
    #[serde(skip)]
    pub pinned: bool,
    #[serde(skip)]
    pub favorite: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ClipOrigin {
    #[default]
    Unknown,
    App(PathBuf),
    Remote,
    Device {
        node_id: String,
        name: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceLabel {
    pub node_id: String,
    pub host_name: String,
    pub alias: Option<String>,
}

impl DeviceLabel {
    pub fn display(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.host_name)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub entries: u64,
    pub history_bytes: u64,
    pub database_bytes: u64,
    pub wal_bytes: u64,
}

#[derive(Clone, Copy)]
pub enum HistoryAction {
    TogglePin(i64),
    ToggleFavorite(i64),
    Delete(i64),
    Clear,
    Compact,
}

/// The local TLS certificate and its platform-protected private key.
pub struct StoredIdentity {
    pub certificate: Vec<u8>,
    pub protected_key: Vec<u8>,
}

/// An application certificate pinned to a stable Tailscale node ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedPeer {
    pub node_id: String,
    pub fingerprint: [u8; 32],
}

/// One SQLite connection for clipboard history.
pub struct History(Connection, PathBuf);

impl History {
    /// A supervised restart must preserve the previous build's ability to open this database.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn check_update_schema(path: &Path) -> Result<()> {
        if schema_version(&open_reader(path)?)? == SCHEMA_VERSION {
            return Ok(());
        }
        Err(
            io::Error::other("automatic restart requires a rollback-compatible history schema")
                .into(),
        )
    }

    /// Creates or opens the history database for writing.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;

        migrate(&mut connection)?;
        let history = Self(connection, image_directory(path));
        history.collect_unused_images()?;
        Ok(history)
    }

    pub fn preferences(path: &Path) -> Result<Preferences> {
        if !path.try_exists()? {
            return Ok(Preferences::default());
        }
        read_preferences(&open_reader(path)?)
    }

    pub fn save_preferences(&self, preferences: &Preferences) -> Result<()> {
        let validated = preferences.clone().validated()?;
        let json = serde_json::to_string(&validated).map_err(io::Error::other)?;
        self.0.execute("INSERT INTO preferences VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET json = excluded.json", [json])?;
        Ok(())
    }

    pub fn usage(path: &Path) -> Result<Usage> {
        if !path.try_exists()? {
            return Ok(Usage::default());
        }
        let connection = open_reader(path)?;
        let (entries, history_bytes): (i64, i64) = connection.query_row(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM clips",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut wal = path.as_os_str().to_os_string();
        wal.push("-wal");
        let wal_bytes = fs::metadata(PathBuf::from(wal))
            .map(|meta| meta.len())
            .unwrap_or(0);
        let database_bytes = fs::metadata(path)?.len() + wal_bytes;
        Ok(Usage {
            entries: entries as u64,
            history_bytes: history_bytes as u64,
            database_bytes,
            wal_bytes,
        })
    }

    pub fn apply_history_action(&self, action: HistoryAction) -> Result<()> {
        match action {
            HistoryAction::TogglePin(id) => {
                self.0
                    .execute("UPDATE clips SET pinned = 1 - pinned WHERE id = ?1", [id])?;
            }
            HistoryAction::ToggleFavorite(id) => {
                self.0.execute(
                    "UPDATE clips SET favorite = 1 - favorite WHERE id = ?1",
                    [id],
                )?;
            }
            HistoryAction::Delete(id) => {
                self.0.execute("DELETE FROM clips WHERE id = ?1", [id])?;
                self.collect_unused_images()?;
            }
            HistoryAction::Clear => {
                self.0.execute("DELETE FROM clips", [])?;
                self.collect_unused_images()?;
            }
            HistoryAction::Compact => {
                self.0
                    .execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
            }
        }
        Ok(())
    }

    pub fn device_labels(path: &Path) -> Result<Vec<DeviceLabel>> {
        if !path.try_exists()? {
            return Ok(Vec::new());
        }
        let connection = open_reader(path)?;
        if schema_version(&connection)? < 8 {
            return Ok(Vec::new());
        }
        let mut statement =
            connection.prepare("SELECT node_id, host_name, alias FROM device_labels")?;
        let rows = statement.query_map([], |row| {
            Ok(DeviceLabel {
                node_id: row.get(0)?,
                host_name: row.get(1)?,
                alias: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn remember_device(&self, id: &str, host_name: &str) -> Result<()> {
        if host_name.trim().is_empty() {
            return Ok(());
        }
        self.0.execute(
            "INSERT INTO device_labels (node_id, host_name) VALUES (?1, ?2)
             ON CONFLICT(node_id) DO UPDATE SET host_name = excluded.host_name
             WHERE host_name != excluded.host_name",
            params![id, host_name.trim()],
        )?;
        Ok(())
    }

    pub fn rename_device(&self, id: &str, host_name: &str, alias: &str) -> Result<()> {
        let alias = alias.trim();
        if alias.chars().count() > 40 || alias.chars().any(char::is_control) {
            return Err(io::Error::other("备注最多 40 个字符，不能包含控制字符").into());
        }
        let updated = self.0.execute(
            "INSERT INTO device_labels (node_id, host_name, alias)
             SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM paired_peers WHERE node_id = ?1)
             ON CONFLICT(node_id) DO UPDATE SET alias = excluded.alias,
                 host_name = COALESCE(NULLIF(excluded.host_name, ''), device_labels.host_name)",
            params![id, host_name.trim(), (!alias.is_empty()).then_some(alias)],
        )?;
        if updated == 0 {
            return Err(io::Error::other("只能为已配对设备设置备注").into());
        }
        Ok(())
    }

    pub fn unpair(&self, id: &str) -> Result<()> {
        self.0
            .execute("DELETE FROM paired_peers WHERE node_id = ?1", [id])?;
        Ok(())
    }

    /// Records a capture, refreshing the existing row when the normalized text matches.
    pub fn insert_text(&self, text: &str) -> Result<()> {
        insert_capture(
            &self.0,
            text,
            None,
            text_hash(text),
            Attachment::None,
            ClipOrigin::Unknown,
        )
    }

    /// Stores the original text and HTML as one capture.
    pub fn insert_content(&self, content: &ClipboardContent) -> Result<()> {
        self.insert_content_from(content, ClipOrigin::Unknown)
    }

    pub fn insert_content_from(
        &self,
        content: &ClipboardContent,
        origin: ClipOrigin,
    ) -> Result<()> {
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(files) = &content.files {
            let names = files
                .paths()
                .iter()
                .filter_map(|path| path.file_name())
                .map(|name| name.to_string_lossy())
                .collect::<Vec<_>>()
                .join("\n");
            let paths = encode_file_drop(files);
            return insert_capture(
                &self.0,
                &names,
                None,
                files.hash(),
                Attachment::Files {
                    paths,
                    count: files.paths().len() as u32,
                },
                origin,
            );
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        if content.files.is_some() {
            return Err(
                io::Error::other("file clipboard history requires Windows or macOS").into(),
            );
        }
        let Some(image) = &content.image else {
            return insert_capture(
                &self.0,
                &content.text,
                content.html.as_deref(),
                content.hash(),
                Attachment::None,
                origin,
            );
        };
        let transaction = Transaction::new_unchecked(&self.0, TransactionBehavior::Immediate)?;
        let size = save_image(&self.1, image)?;
        insert_capture(
            &transaction,
            "",
            None,
            image.hash(),
            Attachment::Image(image.dimensions(), size),
            origin,
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Local installation marker shared by the clipboard reader and writer.
    pub fn local_source(&self) -> Result<[u8; 32]> {
        Ok(self.0.query_row(
            "SELECT source FROM local_clipboard WHERE id = 1",
            [],
            |row| row.get(0),
        )?)
    }

    /// Reads the writeback identity without opening a read-write history connection.
    pub fn read_local_source(path: &Path) -> Result<[u8; 32]> {
        Ok(open_reader(path)?.query_row(
            "SELECT source FROM local_clipboard WHERE id = 1",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn transport_identity(&self) -> Result<Option<StoredIdentity>> {
        Ok(self
            .0
            .query_row(
                "SELECT certificate, protected_key FROM transport_identity WHERE id = 1",
                [],
                |row| {
                    Ok(StoredIdentity {
                        certificate: row.get(0)?,
                        protected_key: row.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn save_transport_identity(&self, identity: &StoredIdentity) -> Result<()> {
        self.0.execute(
            "INSERT INTO transport_identity VALUES (1, ?1, ?2) ON CONFLICT(id) DO NOTHING",
            params![identity.certificate, identity.protected_key],
        )?;
        Ok(())
    }

    pub fn paired_peers(&self) -> Result<Vec<PairedPeer>> {
        read_paired_peers(&self.0)
    }

    pub fn read_paired_peers(path: &Path) -> Result<Vec<PairedPeer>> {
        if !path.try_exists()? {
            return Ok(Vec::new());
        }
        let connection = open_reader(path)?;
        if schema_version(&connection)? < 4 {
            return Ok(Vec::new());
        }
        read_paired_peers(&connection)
    }

    pub fn sync_enabled(&self) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT sync_enabled FROM local_clipboard WHERE id = 1",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn set_sync_enabled(&self, enabled: bool) -> Result<()> {
        self.0.execute(
            "UPDATE local_clipboard SET sync_enabled = ?1 WHERE id = 1",
            [enabled],
        )?;
        Ok(())
    }

    pub fn pin_peer(&self, peer: &PairedPeer) -> Result<()> {
        self.0.execute(
            "INSERT INTO paired_peers VALUES (?1, ?2)
             ON CONFLICT(node_id) DO UPDATE SET fingerprint = excluded.fingerprint",
            params![peer.node_id, &peer.fingerprint[..]],
        )?;
        Ok(())
    }

    /// Finds one capture for writeback from a running daemon.
    pub fn entry(path: &Path, id: i64) -> Result<Option<HistoryEntry>> {
        Self::entry_for_writeback(path, Some(id))
    }

    /// Finds the newest capture across all content types for writeback.
    pub fn latest_entry(path: &Path) -> Result<Option<HistoryEntry>> {
        Self::entry_for_writeback(path, None)
    }

    fn entry_for_writeback(path: &Path, id: Option<i64>) -> Result<Option<HistoryEntry>> {
        let connection = open_reader(path)?;
        let version = schema_version(&connection)?;
        let files = if version >= 7 {
            "file_paths, file_count"
        } else {
            "NULL, NULL"
        };
        let result = connection
            .query_row(
                &format!(
                    "SELECT id, text, html, image_width, image_height, hash, {files}
                          FROM clips WHERE id = COALESCE(?1, (
                              SELECT id FROM clips ORDER BY created_at DESC, id DESC LIMIT 1
                          ))"
                ),
                [id],
                |row| {
                    let hash = row.get::<_, [u8; 32]>(5)?;
                    let file_paths = row.get::<_, Option<Vec<u8>>>(6)?;
                    let mut entry = read_entry(row, false)?;
                    entry.file_count = row.get(7)?;
                    Ok((entry, hash, file_paths))
                },
            )
            .optional()?;
        let Some((mut entry, hash, file_paths)) = result else {
            return Ok(None);
        };
        if entry.file_count.is_some() != file_paths.is_some() {
            return Err(io::Error::other("invalid stored file clipboard entry").into());
        }
        if let Some(file_paths) = file_paths {
            entry.content = restore_file_drop(&file_paths, hash, entry.file_count)?;
        } else if let Some(dimensions) = entry.image {
            let file = File::open(image_path(&image_directory(path), hash, "png"))?;
            let mut png = Vec::new();
            file.take((MAX_IMAGE_BYTES + 1) as u64)
                .read_to_end(&mut png)?;
            let image = ClipboardImage::from_png(png)?;
            if image.hash() != hash || image.dimensions() != dimensions {
                return Err(io::Error::other(
                    "clipboard image no longer matches its history entry",
                )
                .into());
            }
            entry.content.image = Some(image);
        }
        Ok(Some(entry))
    }

    /// Lists recent captures with both clipboard representations.
    pub fn recent_entries(path: &Path, limit: u32) -> Result<Vec<HistoryEntry>> {
        read_entries(path, limit, None, Projection::Details)
    }

    /// Bounded UI previews with the same literal substring search as the CLI.
    pub fn summaries(path: &Path, keyword: &str, limit: u32) -> Result<Vec<HistoryEntry>> {
        read_entries(
            path,
            limit,
            (!keyword.is_empty()).then_some(keyword),
            Projection::Preview,
        )
    }

    #[cfg(windows)]
    pub fn preview_file_path(database: &Path, id: i64, created_at: i64) -> Result<PathBuf> {
        let (encoded, hash): (Vec<u8>, [u8;32]) = open_reader(database)?.query_row(
            "SELECT file_paths, hash FROM clips WHERE id = ?1 AND created_at = ?2 AND file_count = 1",
            params![id, created_at], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let files = decode_file_drop(&encoded)
            .filter(|files| files.paths().len() == 1 && files.hash() == hash)
            .ok_or_else(|| io::Error::other("invalid file preview path"))?;
        Ok(files.paths()[0].clone())
    }

    pub fn thumbnail(
        path: &Path,
        hash: [u8; 32],
        width: u32,
        height: u32,
    ) -> Result<image::RgbaImage> {
        let mut png = Vec::new();
        File::open(image_path(&image_directory(path), hash, "png"))?
            .take((MAX_IMAGE_BYTES + 1) as u64)
            .read_to_end(&mut png)?;
        crate::image_clip::thumbnail(&png, width, height)
    }

    /// Expires unpinned captures, then removes the oldest until both budgets are met.
    /// Pinned captures count towards the budgets and are always retained.
    pub fn prune(&mut self, settings: &Settings) -> Result<()> {
        let cleanup = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let retention_ms = i64::try_from(settings.retention.as_millis()).unwrap_or(i64::MAX);
        let aged = cleanup.execute(
            "DELETE FROM clips WHERE pinned = 0
             AND created_at < CAST(unixepoch('subsec') * 1000 AS INTEGER) - ?1",
            [retention_ms],
        )?;

        let max_bytes = i64::try_from(settings.max_history_bytes).unwrap_or(i64::MAX);
        let over_budget = cleanup.execute(
            PRUNE_OVER_BUDGET,
            params![settings.max_history_entries, max_bytes],
        )?;
        cleanup.commit()?;
        if aged + over_budget > 0 {
            self.collect_unused_images()?;
        }
        Ok(())
    }

    fn collect_unused_images(&self) -> Result<()> {
        if !self.1.try_exists()? {
            return Ok(());
        }
        // Serialize collection with other history writers so they can't add
        // a reference between the query and deletion of its PNG.
        let transaction = Transaction::new_unchecked(&self.0, TransactionBehavior::Immediate)?;
        let files = {
            let mut select =
                transaction.prepare("SELECT hash FROM clips WHERE image_width IS NOT NULL")?;
            let rows = select.query_map([], |row| row.get::<_, [u8; 32]>(0))?;
            rows.map(|row| row.map(|hash| image_file_name(hash, "png")))
                .collect::<rusqlite::Result<HashSet<_>>>()?
        };
        for item in fs::read_dir(&self.1)? {
            let item = item?;
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some((stem, ext)) = name.split_once('.') else {
                continue;
            };
            if matches!(ext, "png" | "part")
                && stem.len() == 64
                && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
                && !files.contains(name)
                && item.file_type()?.is_file()
            {
                fs::remove_file(item.path())?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Reads the latest captures, newest first, without creating a database.
    pub fn recent_text(path: &Path, limit: u32) -> Result<Vec<String>> {
        Ok(read_entries(path, limit, None, Projection::Text)?
            .into_iter()
            .map(|entry| entry.content.text)
            .collect())
    }

    /// Searches for a literal substring and returns the newest matches first.
    pub fn search_text(path: &Path, keyword: &str, limit: u32) -> Result<Vec<String>> {
        if keyword.is_empty() {
            return Ok(Vec::new());
        }
        Ok(read_entries(path, limit, Some(keyword), Projection::Text)?
            .into_iter()
            .map(|entry| entry.content.text)
            .collect())
    }
}

enum Attachment {
    None,
    Image(ImageDimensions, u64),
    #[cfg(any(windows, target_os = "macos"))]
    Files {
        paths: Vec<u8>,
        count: u32,
    },
}

#[cfg(windows)]
use crate::clipboard::hdrop::{decode as decode_file_drop, encode as encode_file_drop};

#[cfg(target_os = "macos")]
fn encode_file_drop(files: &crate::file_drop::FileDrop) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;

    let mut encoded = Vec::new();
    for path in files.paths() {
        encoded.extend_from_slice(path.as_os_str().as_bytes());
        encoded.push(0);
    }
    encoded
}

#[cfg(target_os = "macos")]
fn decode_file_drop(encoded: &[u8]) -> Option<crate::file_drop::FileDrop> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let paths = encoded
        .strip_suffix(&[0])?
        .split(|byte| *byte == 0)
        .map(|path| PathBuf::from(OsStr::from_bytes(path)))
        .collect();
    crate::file_drop::FileDrop::new(paths)
}

fn restore_file_drop(paths: &[u8], hash: [u8; 32], count: Option<u32>) -> Result<ClipboardContent> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let files = decode_file_drop(paths)
            .filter(|files| Some(files.paths().len() as u32) == count && files.hash() == hash)
            .ok_or_else(|| io::Error::other("invalid stored file clipboard entry"))?;
        for path in files.paths() {
            match fs::metadata(path) {
                Ok(metadata) if metadata.is_file() || metadata.is_dir() => {}
                Ok(_) => return Err(crate::Error::HistoryFileUnavailable),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(crate::Error::HistoryFileUnavailable);
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(ClipboardContent::file_drop(files))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (paths, hash, count);
        Err(io::Error::other("file clipboard history requires Windows or macOS").into())
    }
}

fn insert_capture(
    connection: &Connection,
    text: &str,
    html: Option<&str>,
    hash: [u8; 32],
    attachment: Attachment,
    origin: ClipOrigin,
) -> Result<()> {
    let (dimensions, file_paths, file_count, attachment_bytes) = match &attachment {
        Attachment::None => (None, None::<&[u8]>, None::<u32>, 0),
        Attachment::Image(dimensions, size) => (Some(*dimensions), None, None, *size),
        #[cfg(any(windows, target_os = "macos"))]
        Attachment::Files { paths, count } => (
            None,
            Some(paths.as_slice()),
            Some(*count),
            paths.len() as u64,
        ),
    };
    let size = (text.len() as u64 + html.map_or(0, str::len) as u64)
        .checked_add(attachment_bytes)
        .and_then(|size| i64::try_from(size).ok())
        .ok_or_else(|| io::Error::other("clipboard entry size exceeds SQLite's integer range"))?;
    connection.execute(
        "INSERT INTO clips (text, hash, size, html, image_width, image_height, source_app, remote, file_paths, file_count, source_peer)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(hash) DO UPDATE SET
             created_at = excluded.created_at, text = excluded.text,
             size = excluded.size, html = excluded.html,
             source_app = excluded.source_app, remote = excluded.remote,
             source_peer = excluded.source_peer",
        params![
            text,
            &hash[..],
            size,
            html,
            dimensions.map(|size| size.width),
            dimensions.map(|size| size.height),
            match &origin {
                ClipOrigin::App(path) => Some(path.to_string_lossy()),
                _ => None,
            },
            matches!(origin, ClipOrigin::Remote | ClipOrigin::Device { .. }),
            file_paths,
            file_count,
            match &origin { ClipOrigin::Device { node_id, .. } => Some(node_id.as_str()), _ => None }
        ],
    )?;
    Ok(())
}

fn image_directory(database: &Path) -> PathBuf {
    let mut path = database.as_os_str().to_os_string();
    path.push(".images");
    path.into()
}

fn image_file_name(hash: [u8; 32], extension: &str) -> String {
    let mut name = String::with_capacity(69);
    for byte in hash {
        use std::fmt::Write as _;
        write!(name, "{byte:02x}").expect("writing to a string cannot fail");
    }
    name.push('.');
    name.push_str(extension);
    name
}

fn image_path(directory: &Path, hash: [u8; 32], extension: &str) -> PathBuf {
    directory.join(image_file_name(hash, extension))
}

fn save_image(directory: &Path, image: &ClipboardImage) -> Result<u64> {
    let hash = image.hash();
    let path = image_path(directory, hash, "png");
    match fs::metadata(&path) {
        Ok(metadata) => return Ok(metadata.len()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    fs::create_dir_all(directory)?;
    let temporary = image_path(directory, hash, "part");
    let saved = (|| -> io::Result<()> {
        {
            let mut file = File::create(&temporary)?;
            file.write_all(image.png())?;
            file.sync_all()?;
        }
        fs::rename(&temporary, &path)
    })();
    if saved.is_err() {
        let _ = fs::remove_file(temporary);
    }
    saved?;
    Ok(image.png().len() as u64)
}

fn migrate(connection: &mut Connection) -> Result<()> {
    let migration = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version = schema_version(&migration)?;
    match version {
        0 | 1 => {
            if version == 0 {
                migration.execute_batch(CREATE_CLIPS)?;
            } else {
                migrate_legacy_clips(&migration)?;
            }
            migration.execute_batch(CREATE_SEARCH_INDEX)?;
        }
        2..=7 => {}
        SCHEMA_VERSION => return Ok(()),
        _ => return Err(newer_schema_error()),
    }
    if version <= 2 {
        migration.execute_batch(ADD_HTML_AND_SOURCE)?;
    }
    if version <= 3 {
        migration.execute_batch(ADD_TRANSPORT)?;
    }
    if version <= 4 {
        migration.execute_batch(ADD_IMAGES)?;
    }
    if version <= 5 {
        migration.execute_batch(ADD_DESKTOP_FIELDS)?;
    }
    if version <= 6 {
        migration.execute_batch(ADD_FILE_HISTORY)?;
    }
    migration.execute_batch(ADD_PREFERENCES_AND_DEVICES)?;
    if version == 0 {
        // A beta database can have no preferences row if settings were never edited.
        let json = serde_json::to_string(&Preferences::default()).map_err(io::Error::other)?;
        migration.execute("INSERT INTO preferences VALUES (1, ?1)", [json])?;
    }
    migration.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    migration.commit()?;
    Ok(())
}

fn migrate_legacy_clips(migration: &Transaction<'_>) -> Result<()> {
    migration.execute_batch("ALTER TABLE clips RENAME TO legacy_clips;")?;
    migration.execute_batch(CREATE_CLIPS)?;
    {
        // Copy newest first so an old duplicate cannot replace the retained row.
        let mut select = migration
            .prepare("SELECT id, created_at * 1000, text FROM legacy_clips ORDER BY id DESC")?;
        let mut insert = migration.prepare(
            "INSERT INTO clips (id, created_at, text, hash, size) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(hash) DO NOTHING",
        )?;
        let mut rows = select.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let created_at: i64 = row.get(1)?;
            let text: String = row.get(2)?;
            let hash = text_hash(&text);
            insert.execute(params![id, created_at, text, &hash[..], text.len() as i64])?;
        }
    }
    migration.execute_batch("DROP TABLE legacy_clips;")?;
    Ok(())
}

fn schema_version(connection: &Connection) -> Result<u32> {
    Ok(connection.pragma_query_value(None, "user_version", |row| row.get(0))?)
}

fn newer_schema_error() -> crate::Error {
    std::io::Error::other("history schema is newer than this build").into()
}

fn open_reader(path: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    Ok(connection)
}

fn read_paired_peers(connection: &Connection) -> Result<Vec<PairedPeer>> {
    let mut query =
        connection.prepare("SELECT node_id, fingerprint FROM paired_peers ORDER BY node_id")?;
    let rows = query.query_map([], |row| {
        Ok(PairedPeer {
            node_id: row.get(0)?,
            fingerprint: row.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn read_entry(row: &Row<'_>, preview: bool) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: row.get(0)?,
        content: ClipboardContent {
            text: row.get(1)?,
            html: row.get(2)?,
            image: None,
            files: None,
        },
        image: match (row.get(3)?, row.get(4)?) {
            (Some(width), Some(height)) => Some(ImageDimensions { width, height }),
            _ => None,
        },
        file_count: None,
        created_at: if preview { row.get(5)? } else { 0 },
        origin: if !preview {
            ClipOrigin::Unknown
        } else if row.get::<_, bool>(7)? {
            ClipOrigin::Remote
        } else {
            row.get::<_, Option<String>>(6)?
                .map_or(ClipOrigin::Unknown, |path| ClipOrigin::App(path.into()))
        },
        image_hash: if preview { row.get(8)? } else { None },
        pinned: false,
        favorite: false,
    })
}

fn read_preferences(connection: &Connection) -> Result<Preferences> {
    let legacy = || Preferences {
        keep_sensitive_local: false,
        ignore_password_managers: false,
        ..Preferences::default()
    };
    match schema_version(connection)? {
        0 => return Ok(Preferences::default()),
        1..=7 => return Ok(legacy()),
        _ => {}
    }
    let json: Option<String> = connection
        .query_row("SELECT json FROM preferences WHERE id = 1", [], |row| {
            row.get(0)
        })
        .optional()?;
    match json {
        Some(value) => serde_json::from_str::<Preferences>(&value)
            .map_err(io::Error::other)?
            .validated(),
        None => Ok(legacy()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Projection {
    Text,
    Details,
    Preview,
}

fn read_entries(
    path: &Path,
    limit: u32,
    keyword: Option<&str>,
    projection: Projection,
) -> Result<Vec<HistoryEntry>> {
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    let mut connection = open_reader(path)?;
    let snapshot = connection.transaction()?;
    let version = schema_version(&snapshot)?;
    let order = match version {
        0 => return Ok(Vec::new()),
        1 => "clips.id DESC",
        2..=SCHEMA_VERSION => "clips.created_at DESC, clips.id DESC",
        _ => return Err(newer_schema_error()),
    };
    let include_details = projection != Projection::Text;
    let html = match (version >= 3, projection) {
        (true, Projection::Details) => "clips.html",
        (true, Projection::Preview) => "CASE WHEN clips.html IS NOT NULL THEN '' END",
        _ => "NULL",
    };
    let text = if cfg!(windows) && projection == Projection::Preview && version >= 7 {
        "substr(clips.text, 1, CASE WHEN clips.file_count = 1 THEN 255 ELSE 200 END)"
    } else if projection == Projection::Preview {
        "substr(clips.text, 1, 200)"
    } else {
        "clips.text"
    };
    let dimensions = if include_details && version >= 5 {
        "clips.image_width, clips.image_height"
    } else {
        "NULL, NULL"
    };
    let (from, value) = match keyword {
        Some(word) if version >= 2 && word.chars().take(3).count() == 3 => (
            "FROM clips_fts JOIN clips ON clips.id = clips_fts.rowid WHERE clips_fts MATCH ?2",
            Some(format!("\"{}\"", word.replace('"', "\"\""))),
        ),
        Some(word) => {
            let literal = word
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            (
                "FROM clips WHERE clips.text LIKE ?2 ESCAPE '\\'",
                Some(format!("%{literal}%")),
            )
        }
        None if !include_details && version >= 5 => {
            ("FROM clips WHERE clips.image_width IS NULL", None)
        }
        None => ("FROM clips", None),
    };
    let exclude_files = if !include_details && version >= 7 {
        " AND clips.file_count IS NULL"
    } else {
        ""
    };
    let file_count = if include_details && version >= 7 {
        "clips.file_count"
    } else {
        "NULL"
    };
    let metadata = match (projection == Projection::Preview, version) {
        (true, 6..) => "clips.created_at, clips.source_app, clips.remote, CASE WHEN clips.image_width IS NOT NULL THEN clips.hash END",
        (true, 5) => "clips.created_at, NULL, 0, CASE WHEN clips.image_width IS NOT NULL THEN clips.hash END",
        (true, 2..=4) => "clips.created_at, NULL, 0, NULL",
        (true, 1) => "clips.created_at * 1000, NULL, 0, NULL",
        _ => "0, NULL, 0, NULL",
    };
    let fields = if version >= 8 && projection == Projection::Preview {
        "clips.source_peer, (SELECT COALESCE(NULLIF(alias, ''), NULLIF(host_name, '')) FROM device_labels WHERE node_id = clips.source_peer), clips.pinned, clips.favorite"
    } else {
        "NULL, NULL, 0, 0"
    };
    let hide_sensitive =
        projection == Projection::Preview && read_preferences(&snapshot)?.hide_sensitive;
    let mut statement = snapshot.prepare(&format!(
        "SELECT clips.id, {text}, {html}, {dimensions}, {metadata}, {file_count}, {fields} {from}{exclude_files} ORDER BY {order} LIMIT ?1"
    ))?;
    let mut rows = match value {
        Some(pattern) => statement.query(params![limit, pattern])?,
        None => statement.query([limit])?,
    };
    let mut results = Vec::new();
    while let Some(row) = rows.next()? {
        let mut entry = read_entry(row, projection == Projection::Preview)?;
        entry.file_count = row.get(9)?;
        if let Some(node_id) = row.get::<_, Option<String>>(10)? {
            entry.origin = ClipOrigin::Device {
                node_id,
                name: row
                    .get::<_, Option<String>>(11)?
                    .unwrap_or_else(|| "未知设备".into()),
            };
        }
        entry.pinned = row.get(12)?;
        entry.favorite = row.get(13)?;
        if hide_sensitive && looks_sensitive(&entry.content.text) {
            entry.content.text = "已遮掩的敏感内容".into();
        }
        results.push(entry);
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn with_history_path(test: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "rookieclip-history-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&root)?;
        let result = test(&root.join("history.sqlite3"));
        let _ = fs::remove_dir_all(root);
        result
    }

    #[test]
    fn privacy_defaults_only_apply_to_new_databases() -> Result<()> {
        with_history_path(|path| {
            let fresh = History::preferences(path)?;
            assert!(fresh.keep_sensitive_local && fresh.ignore_password_managers);
            drop(History::open(path)?);
            let history = History::open(path)?;
            assert_eq!(History::preferences(path)?, fresh);

            history.0.execute("DELETE FROM preferences", [])?;
            drop(history);
            let history = History::open(path)?;
            let old = History::preferences(path)?;
            assert!(!old.keep_sensitive_local && !old.ignore_password_managers);
            history
                .0
                .execute("INSERT INTO preferences VALUES (1, '{}')", [])?;
            assert_eq!(History::preferences(path)?, old);
            for (local, ignore) in [(true, false), (false, true), (false, false), (true, true)] {
                let saved = Preferences {
                    keep_sensitive_local: local,
                    ignore_password_managers: ignore,
                    ..old.clone()
                };
                history.save_preferences(&saved)?;
                assert_eq!(History::preferences(path)?, saved);
            }
            Ok(())
        })
    }

    #[test]
    fn device_notes_update_existing_entries_and_preferences_are_persistent() -> Result<()> {
        with_history_path(|path| {
            let peer = PairedPeer {
                node_id: "fixture-node".into(),
                fingerprint: [11; 32],
            };
            let history = History::open(path)?;
            assert!(!History::preferences(path)?.copy_latest_on_tray_open);
            assert!(History::latest_entry(path)?.is_none());
            history.pin_peer(&peer)?;
            history.remember_device(&peer.node_id, "Tailscale fixture")?;
            history.insert_content_from(
                &ClipboardContent::plain("测试设备记录".into()),
                ClipOrigin::Device {
                    node_id: peer.node_id.clone(),
                    name: String::new(),
                },
            )?;
            let first = History::summaries(path, "", 10)?;
            assert!(
                matches!(&first[0].origin, ClipOrigin::Device { name, .. } if name == "Tailscale fixture")
            );
            history.rename_device(&peer.node_id, "Tailscale fixture", "笔记本")?;
            history.apply_history_action(HistoryAction::ToggleFavorite(first[0].id))?;
            history.apply_history_action(HistoryAction::TogglePin(first[0].id))?;
            let preferences = Preferences {
                copy_latest_on_tray_open: true,
                quick_click_to_copy: true,
                quick_click_to_paste: true,
                close_visible_quick_on_hotkey: true,
                ui_scale_percent: 125,
                quick_panel_size: Some((510, 590)),
                history_entries: 1,
                history_mib: 150,
                file_sync_mib: 50,
                ..Preferences::default()
            };
            history.save_preferences(&preferences)?;
            for text in ["older text", "newer text"] {
                history.insert_text(text)?;
            }
            drop(history);
            let mut history = History::open(path)?;
            assert_eq!(History::preferences(path)?, preferences);
            assert_eq!(
                History::latest_entry(path)?.unwrap().content.text,
                "newer text"
            );
            assert_eq!(history.paired_peers()?, std::slice::from_ref(&peer));
            history.prune(&preferences.storage())?;
            let remaining = History::summaries(path, "", 10)?;
            assert_eq!(remaining.len(), 1);
            assert!(remaining[0].favorite && remaining[0].pinned);
            assert!(
                matches!(&remaining[0].origin, ClipOrigin::Device { name, .. } if name == "笔记本")
            );
            history.rename_device(&peer.node_id, "", "")?;
            assert!(
                matches!(&History::summaries(path, "", 10)?[0].origin, ClipOrigin::Device { name, .. } if name == "Tailscale fixture")
            );
            assert!(history
                .rename_device("unpaired-fixture", "test", "备注")
                .is_err());
            Ok(())
        })
    }

    #[test]
    fn history_preview_searches_the_original_chinese_text() -> Result<()> {
        with_history_path(|path| {
            let prefix = "界".repeat(230);
            let text = format!("{prefix}隐藏关键词");
            let history = History::open(path)?;
            history.insert_text(&text)?;
            history.insert_text("无关条目")?;
            for keyword in ["关键", "关键词"] {
                let hits = History::summaries(path, keyword, 10)?;
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].content.text, "界".repeat(200));
                assert_eq!(
                    History::entry(path, hits[0].id)?.unwrap().content.text,
                    text
                );
            }
            Ok(())
        })
    }

    #[test]
    fn text_history_survives_reopen() -> Result<()> {
        with_history_path(|path| {
            let sample = "中英文 mixed\r\nsecond line  ";
            assert!(History::recent_text(path, 200)?.is_empty());
            assert!(!path.exists());

            History::open(path)?.insert_text(sample)?;
            assert_eq!(History::recent_text(path, 200)?, [sample]);

            History::open(path)?.insert_text("after restart")?;
            assert_eq!(History::recent_text(path, 200)?, ["after restart", sample]);
            assert_eq!(History::recent_text(path, 1)?, ["after restart"]);
            Ok(())
        })
    }

    #[test]
    fn upgrades_v5_history_and_remembers_recent_origin_and_sync_preference() -> Result<()> {
        with_history_path(|path| {
            let old = Connection::open(path)?;
            for sql in [
                CREATE_CLIPS,
                CREATE_SEARCH_INDEX,
                ADD_HTML_AND_SOURCE,
                ADD_TRANSPORT,
                ADD_IMAGES,
            ] {
                old.execute_batch(sql)?;
            }
            old.pragma_update(None, "user_version", 5)?;
            old.execute(
                "INSERT INTO clips (text, hash, size) VALUES (?1, ?2, ?3)",
                params!["旧记录", &text_hash("旧记录")[..], "旧记录".len() as i64],
            )?;
            drop(old);
            assert_eq!(
                History::summaries(path, "", 10)?[0].origin,
                ClipOrigin::Unknown
            );

            let history = History::open(path)?;
            assert!(!history.sync_enabled()?);
            history.set_sync_enabled(true)?;
            let content = ClipboardContent::plain("剪贴板来源".into());
            let origin = ClipOrigin::App(PathBuf::from("Example.exe"));
            history.insert_content_from(&content, origin.clone())?;
            let rows = History::summaries(path, "剪贴板来源", 10)?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].origin, origin);
            assert!(rows[0].created_at > 0);
            history.insert_content_from(&content, ClipOrigin::Remote)?;
            drop(history);

            assert!(History::open(path)?.sync_enabled()?);
            let rows = History::summaries(path, "剪贴板来源", 10)?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].origin, ClipOrigin::Remote);
            assert_eq!(History::recent_text(path, 10)?.len(), 2);
            Ok(())
        })
    }

    #[test]
    fn repeated_text_refreshes_one_record_and_its_search_index() -> Result<()> {
        with_history_path(|path| {
            let original = "中文检索\r\n关键词  ";
            let repeated = "中文检索\n关键词";
            {
                let history = History::open(path)?;
                history.insert_text(original)?;
                assert_eq!(History::search_text(path, "\r\n关", 200)?, [original]);
                history.0.execute("UPDATE clips SET pinned = 1", [])?;
                history.insert_text("另一条记录")?;
                history.0.execute("UPDATE clips SET created_at = 1", [])?;
            }
            let history = History::open(path)?;
            history.insert_text(repeated)?;
            assert_eq!(History::recent_text(path, 200)?, [repeated, "另一条记录"]);
            assert_eq!(History::search_text(path, "中文检", 200)?, [repeated]);
            assert_eq!(History::search_text(path, "检索", 200)?, [repeated]);
            assert_eq!(History::search_text(path, "索", 200)?, [repeated]);
            assert!(History::search_text(path, "\r\n关", 200)?.is_empty());
            let pin: bool =
                history
                    .0
                    .query_row("SELECT pinned FROM clips WHERE id = 1", [], |row| {
                        row.get(0)
                    })?;
            assert!(pin);
            Ok(())
        })
    }

    #[test]
    fn upgrades_old_history_and_treats_search_operators_as_text() -> Result<()> {
        with_history_path(|path| {
            let original = "中文关键词：百分号%和下划线_，反斜杠\\。\"AND\"";
            let newest = format!("{original}  ");
            {
                let old = Connection::open(path)?;
                old.execute_batch(
                    "CREATE TABLE clips (
                        id INTEGER PRIMARY KEY,
                        created_at INTEGER NOT NULL DEFAULT (unixepoch()),
                        text TEXT NOT NULL
                    );
                    PRAGMA user_version = 1;",
                )?;
                old.execute("INSERT INTO clips (text) VALUES (?1)", [original])?;
                old.execute("INSERT INTO clips (text) VALUES (?1)", [&newest])?;
                old.execute("INSERT INTO clips (text) VALUES ('普通文本')", [])?;
            }
            assert_eq!(
                History::search_text(path, "文关键词", 200)?,
                [&newest, original]
            );
            {
                let history = History::open(path)?;
                let has_fts5: bool = history.0.query_row(
                    "SELECT sqlite_compileoption_used('ENABLE_FTS5')",
                    [],
                    |row| row.get(0),
                )?;
                assert!(has_fts5);
                assert_eq!(schema_version(&history.0)?, SCHEMA_VERSION);
            }
            assert_eq!(History::recent_text(path, 200)?, ["普通文本", &newest]);
            for needle in ["文关键词", "关", "词：", "%", "_", "\\", "\"AND\""] {
                assert_eq!(History::search_text(path, needle, 200)?, [newest.as_str()]);
            }
            assert!(History::search_text(path, "普通 OR 文本", 200)?.is_empty());
            Ok(())
        })
    }

    #[test]
    fn upgrades_v2_history_and_preserves_both_html_representations() -> Result<()> {
        with_history_path(|path| {
            let text = "同一份中文";
            let html = ClipboardContent {
                text: text.into(),
                html: Some("<strong>同一份中文</strong>".into()),
                image: None,
                files: None,
            };
            {
                let old = Connection::open(path)?;
                old.execute_batch(CREATE_CLIPS)?;
                old.execute_batch(CREATE_SEARCH_INDEX)?;
                old.pragma_update(None, "user_version", 2)?;
                old.execute(
                    "INSERT INTO clips (id, text, hash, size, pinned) VALUES (5, ?1, ?2, ?3, 1)",
                    params![text, &text_hash(text)[..], text.len() as i64],
                )?;
            }
            assert_eq!(History::recent_entries(path, 10)?[0].id, 5);
            let source;
            {
                let history = History::open(path)?;
                source = history.local_source()?;
                history.insert_content(&html)?;
                history.insert_content(&html)?;
            }
            let history = History::open(path)?;
            assert_eq!(history.local_source()?, source);
            let entries = History::recent_entries(path, 10)?;
            assert_eq!(entries.len(), 2);
            let rich = entries
                .iter()
                .find(|entry| entry.content.html.is_some())
                .unwrap();
            assert_eq!(rich.content, html);
            assert_eq!(History::entry(path, rich.id)?.unwrap().content, html);
            assert_eq!(History::search_text(path, "一份中", 10)?, [text, text]);
            let size: i64 =
                history
                    .0
                    .query_row("SELECT size FROM clips WHERE id = ?1", [rich.id], |row| {
                        row.get(0)
                    })?;
            assert_eq!(
                size,
                (text.len() + html.html.as_ref().unwrap().len()) as i64
            );
            let old: bool =
                history
                    .0
                    .query_row("SELECT pinned FROM clips WHERE id = 5", [], |row| {
                        row.get(0)
                    })?;
            assert!(old);
            Ok(())
        })
    }

    #[test]
    fn pruning_honors_age_count_size_and_pins() -> Result<()> {
        with_history_path(|path| {
            let pinned = "固定条目";
            let mut history = History::open(path)?;
            history.insert_text(pinned)?;
            history.insert_text("已经过期")?;
            history
                .0
                .execute("UPDATE clips SET created_at = 0, pinned = (id = 1)", [])?;
            let defaults = Settings::default();
            history.prune(&defaults)?;
            assert_eq!(History::recent_text(path, 300)?, [pinned]);
            assert!(History::search_text(path, "已经过期", 300)?.is_empty());

            for n in 0..250 {
                history.insert_text(&format!("复制条目 {n:03}"))?;
            }
            history.prune(&defaults)?;
            let kept = History::recent_text(path, 300)?;
            assert_eq!(kept.len(), 200);
            assert_eq!(kept[0], "复制条目 249");
            assert_eq!(kept[198], "复制条目 051");
            assert_eq!(kept[199], pinned);

            let small_budget = Settings {
                max_history_bytes: (pinned.len() + 2 * "复制条目 249".len()) as u64,
                ..defaults
            };
            history.prune(&small_budget)?;
            assert_eq!(
                History::recent_text(path, 300)?,
                ["复制条目 249", "复制条目 248", pinned]
            );
            assert_eq!(
                History::search_text(path, "复制条目", 300)?,
                ["复制条目 249", "复制条目 248"]
            );
            history.prune(&Settings {
                max_history_bytes: 0,
                max_history_entries: 0,
                ..small_budget
            })?;
            assert_eq!(History::recent_text(path, 300)?, [pinned]);
            Ok(())
        })
    }

    #[test]
    fn image_history_reopens_and_prunes_the_cached_png() -> Result<()> {
        with_history_path(|path| {
            let peer = PairedPeer {
                node_id: "old-m2-node".into(),
                fingerprint: [23; 32],
            };
            {
                let old = Connection::open(path)?;
                old.execute_batch(CREATE_CLIPS)?;
                old.execute_batch(CREATE_SEARCH_INDEX)?;
                old.execute_batch(ADD_HTML_AND_SOURCE)?;
                old.execute_batch(ADD_TRANSPORT)?;
                old.pragma_update(None, "user_version", 4)?;
                old.execute(
                    "INSERT INTO paired_peers VALUES (?1, ?2)",
                    params![peer.node_id, &peer.fingerprint[..]],
                )?;
            }
            let image = crate::image_clip::sample_image()?;
            let dimensions = image.dimensions();
            let hash = image.hash();
            let bytes = image.png().len();
            let content = ClipboardContent::picture(image);
            let cache = image_directory(path);
            let blob = image_path(&cache, hash, "png");
            {
                let history = History::open(path)?;
                assert_eq!(history.paired_peers()?, [peer]);
                history.insert_content(&content)?;
                history.insert_content(&content)?;
                history.insert_text("a normal text entry")?;
            }
            assert_eq!(History::recent_text(path, 10)?, ["a normal text entry"]);
            let entries = History::recent_entries(path, 10)?;
            assert_eq!(entries.len(), 2);
            let summary = entries
                .iter()
                .find(|entry| entry.image == Some(dimensions))
                .unwrap();
            assert!(summary.content.image.is_none());
            assert_eq!(History::entry(path, summary.id)?.unwrap().content, content);
            assert_eq!(fs::metadata(&blob)?.len(), bytes as u64);
            let previews = History::summaries(path, "", 10)?;
            let image = previews.iter().find(|entry| entry.image.is_some()).unwrap();
            let thumbnail = History::thumbnail(path, image.image_hash.unwrap(), 64, 64)?;
            assert!(thumbnail.width() > 0 && thumbnail.width() <= 64);
            assert!(thumbnail.height() > 0 && thumbnail.height() <= 64);
            let mut history = History::open(path)?;
            history.prune(&Settings {
                max_history_bytes: 0,
                ..Settings::default()
            })?;
            assert!(History::recent_entries(path, 10)?.is_empty());
            assert!(!blob.exists());
            fs::remove_dir(cache)?;
            Ok(())
        })
    }

    #[cfg(windows)]
    #[test]
    fn previewing_a_received_png_preserves_its_file_writeback() -> Result<()> {
        with_history_path(|path| {
            let image = crate::image_clip::sample_image()?;
            let file = path.with_file_name("预览.PNG");
            fs::write(&file, image.png())?;
            let files = crate::file_drop::FileDrop::new(vec![file.clone()]).unwrap();
            let history = History::open(path)?;
            history.insert_content_from(
                &ClipboardContent::file_drop(files.clone()),
                ClipOrigin::Remote,
            )?;
            let row = History::summaries(path, "", 10)?.pop().unwrap();
            assert_eq!(row.file_count, Some(1));
            assert!(row.image_hash.is_none());
            let source = History::preview_file_path(path, row.id, row.created_at)?;
            assert_eq!(source, file);
            let (format, size, preview) =
                crate::image_clip::preview_file(&fs::read(source)?, 1, 1)?;
            assert_eq!(format, "PNG");
            assert_eq!(size, image.dimensions());
            assert_eq!(preview.as_raw(), &[21, 89, 123, 170]);
            assert_eq!(
                History::entry(path, row.id)?.unwrap().content.files,
                Some(files)
            );
            assert!(History::preview_file_path(path, row.id, row.created_at + 1).is_err());
            assert!(crate::image_clip::preview_file(b"damaged", 1, 1).is_err());
            Ok(())
        })
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_file_history_row_restores_both_roots_and_reports_a_missing_file() -> Result<()> {
        with_history_path(|path| {
            let directory = path.with_extension("文件夹");
            fs::create_dir(&directory)?;
            let file = directory.with_extension("中文文档.txt");
            fs::write(&file, b"file clipboard history")?;
            let roots = vec![file.clone(), directory.clone()];
            let content = ClipboardContent::file_drop(
                crate::file_drop::FileDrop::new(roots.clone()).unwrap(),
            );
            {
                let history = History::open(path)?;
                history.insert_content_from(&content, ClipOrigin::Remote)?;
                history.insert_content_from(&content, ClipOrigin::Remote)?;
            }
            let previews = History::summaries(path, "中文文档", 10)?;
            assert_eq!(previews.len(), 1);
            assert_eq!(previews[0].file_count, Some(2));
            assert_eq!(previews[0].origin, ClipOrigin::Remote);
            assert!(History::recent_text(path, 10)?.is_empty());
            assert!(History::search_text(path, "中文文档", 10)?.is_empty());
            let restored = History::entry(path, previews[0].id)?.unwrap();
            assert_eq!(restored.content.files.unwrap().paths(), roots);
            fs::remove_file(&file)?;
            assert!(matches!(
                History::entry(path, previews[0].id),
                Err(crate::Error::HistoryFileUnavailable)
            ));
            fs::remove_dir(directory)?;
            Ok(())
        })
    }
}
