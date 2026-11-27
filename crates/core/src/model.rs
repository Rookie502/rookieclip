use std::fmt;
use std::time::SystemTime;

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
