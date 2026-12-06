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

use crate::config::Settings;
use crate::image_clip::{ClipboardImage, ImageDimensions, MAX_IMAGE_BYTES};
use crate::model::{text_hash, ClipboardContent};
use crate::Result;

const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
const SCHEMA_VERSION: u32 = 5;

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

    /// Records a capture, refreshing the existing row when the normalized text matches.
    pub fn insert_text(&self, text: &str) -> Result<()> {
        insert_capture(&self.0, text, None, text_hash(text), None)
    }

    /// Stores the original text and HTML as one capture.
    pub fn insert_content(&self, content: &ClipboardContent) -> Result<()> {
        if content.files.is_some() {
            return Err(io::Error::other("file drops are kept in the transfer cache").into());
        }
        let Some(image) = &content.image else {
            return insert_capture(
                &self.0,
                &content.text,
                content.html.as_deref(),
                content.hash(),
                None,
            );
        };
        let transaction = Transaction::new_unchecked(&self.0, TransactionBehavior::Immediate)?;
        let size = save_image(&self.1, image)?;
        insert_capture(
            &transaction,
            "",
            None,
            image.hash(),
            Some((image.dimensions(), size)),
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
        let mut query = self
            .0
            .prepare("SELECT node_id, fingerprint FROM paired_peers ORDER BY node_id")?;
        let rows = query.query_map([], |row| {
            Ok(PairedPeer {
                node_id: row.get(0)?,
                fingerprint: row.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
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
        let connection = open_reader(path)?;
        let result = connection
            .query_row(
                "SELECT id, text, html, image_width, image_height, hash FROM clips WHERE id = ?1",
                [id],
                |row| Ok((read_entry(row)?, row.get::<_, [u8; 32]>(5)?)),
            )
            .optional()?;
        let Some((mut entry, hash)) = result else {
            return Ok(None);
        };
        if let Some(dimensions) = entry.image {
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

fn insert_capture(
    connection: &Connection,
    text: &str,
    html: Option<&str>,
    hash: [u8; 32],
    image: Option<(ImageDimensions, u64)>,
) -> Result<()> {
    let size = (text.len() as u64 + html.map_or(0, str::len) as u64)
        .checked_add(image.map_or(0, |(_, size)| size))
        .and_then(|size| i64::try_from(size).ok())
        .ok_or_else(|| io::Error::other("clipboard entry size exceeds SQLite's integer range"))?;
    let dimensions = image.map(|(dimensions, _)| dimensions);
    connection.execute(
        "INSERT INTO clips (text, hash, size, html, image_width, image_height)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(hash) DO UPDATE SET
             created_at = excluded.created_at, text = excluded.text,
             size = excluded.size, html = excluded.html",
        params![
            text,
            &hash[..],
            size,
            html,
            dimensions.map(|size| size.width),
            dimensions.map(|size| size.height)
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
        2..=4 => {}
        SCHEMA_VERSION => return Ok(()),
        _ => return Err(newer_schema_error()),
    }
    if version <= 2 {
        migration.execute_batch(ADD_HTML_AND_SOURCE)?;
    }
    if version <= 3 {
        migration.execute_batch(ADD_TRANSPORT)?;
    }
    migration.execute_batch(ADD_IMAGES)?;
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

fn read_entry(row: &Row<'_>) -> rusqlite::Result<HistoryEntry> {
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
    })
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
    let text = if projection == Projection::Preview {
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
            "FROM clips_fts JOIN clips ON clips.id = clips_fts.rowid
             WHERE clips_fts MATCH ?2",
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
    let mut statement = snapshot.prepare(&format!(
        "SELECT clips.id, {text}, {html}, {dimensions} {from} ORDER BY {order} LIMIT ?1"
    ))?;
    let mut rows = match value {
        Some(pattern) => statement.query(params![limit, pattern])?,
        None => statement.query([limit])?,
    };
    let mut results = Vec::new();
    while let Some(row) = rows.next()? {
        results.push(read_entry(row)?);
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn with_history_path(test: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "rookieclip-history-{}-{stamp}.sqlite3",
            std::process::id()
        ));
        let result = test(&path);
        let _ = std::fs::remove_file(path);
        result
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
}
