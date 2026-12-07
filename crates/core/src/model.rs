use std::borrow::Cow;
use std::fmt;
use std::time::SystemTime;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{file_drop::FileDrop, image_clip::ClipboardImage};

/// One text or HTML clipboard capture, with the original plain-text fallback.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ClipboardContent {
    pub text: String,
    pub html: Option<String>,
    #[serde(skip)]
    pub image: Option<ClipboardImage>,
    #[serde(skip)]
    pub files: Option<FileDrop>,
}

impl ClipboardContent {
    /// Content identity shared by deduplication and writeback markers.
    pub fn hash(&self) -> [u8; 32] {
        if let Some(files) = &self.files {
            return files.hash();
        }
        if let Some(image) = &self.image {
            return image.hash();
        }
        let text = normalized_text(&self.text);
        let Some(html) = &self.html else {
            return Sha256::digest(text.as_bytes()).into();
        };
        // A prefix outside UTF-8 separates HTML captures from legacy text hashes.
        let mut hash = Sha256::new();
        hash.update([0xff]);
        hash.update((text.len() as u64).to_le_bytes());
        hash.update(text.as_bytes());
        hash.update(html.as_bytes());
        hash.finalize().into()
    }

    pub fn plain(text: String) -> Self {
        Self {
            text,
            html: None,
            image: None,
            files: None,
        }
    }

    pub fn picture(image: ClipboardImage) -> Self {
        Self {
            text: String::new(),
            html: None,
            image: Some(image),
            files: None,
        }
    }

    pub fn file_drop(files: FileDrop) -> Self {
        Self {
            files: Some(files),
            ..Self::plain(String::new())
        }
    }
}

/// Identifies the normalized plain-text representation of a capture.
pub fn text_hash(text: &str) -> [u8; 32] {
    Sha256::digest(normalized_text(text).as_bytes()).into()
}

fn normalized_text(text: &str) -> Cow<'_, str> {
    let text = text.trim_end();
    if text.contains('\r') {
        Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

/// Stable identity of a device: the fingerprint of its public key.
///
/// A `DeviceId` never changes when the device switches networks. Physical
/// addresses are modelled separately as routes, which can be replaced freely
/// without re-pairing.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceId([u8; 32]);

impl DeviceId {
    /// Wraps a 32-byte fingerprint.
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Returns the raw fingerprint bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceId(")?;
        for byte in &self.0[..8] {
            write!(f, "{byte:02x}")?;
        }
        f.write_str("...)")
    }
}

/// What a clipboard capture carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClipKind {
    /// Plain text.
    Text,
    /// An HTML fragment, kept alongside its plain-text fallback.
    Html,
    /// A single raster image.
    Image,
    /// One or more files or directories, captured from `CF_HDROP`.
    Files,
}

/// A single captured clipboard entry.
#[derive(Clone, Debug)]
pub struct Clip {
    /// What kind of payload this entry holds.
    pub kind: ClipKind,
    /// Device the content originally came from.
    pub source: DeviceId,
    /// When the local machine captured it.
    pub captured_at: SystemTime,
    /// SHA-256 of the normalised payload.
    pub hash: [u8; 32],
    /// Payload size in bytes.
    pub size: u64,
}
