use std::time::Duration;

use crate::image_clip::MAX_IMAGE_BYTES;

/// The TCP port RookieClip listens on.
///
/// The port is only reachable over Tailscale (or a user-pinned LAN address),
/// never on the public internet.
pub const DEFAULT_PORT: u16 = 47820;

/// User-visible settings, with the defaults documented in `docs/architecture.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Whether clipboard capture and sync are currently enabled.
    pub sync_enabled: bool,
    /// TCP port used for peer connections.
    pub listen_port: u16,
    /// Maximum number of history entries before the oldest are evicted.
    pub max_history_entries: u32,
    /// Maximum total bytes used by history before the oldest are evicted.
    pub max_history_bytes: u64,
    /// How long a history entry is kept.
    pub retention: Duration,
    /// Largest single image that will be synced.
    pub max_image_bytes: u64,
    /// Global shortcut that opens the quick panel.
    pub quick_panel_hotkey: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sync_enabled: true,
            listen_port: DEFAULT_PORT,
            max_history_entries: 200,
            max_history_bytes: 512 * 1024 * 1024,
            retention: Duration::from_secs(30 * 24 * 60 * 60),
            max_image_bytes: MAX_IMAGE_BYTES as u64,
            quick_panel_hotkey: String::from("Alt+V"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_documented_limits() {
        let settings = Settings::default();

        assert_eq!(settings.listen_port, DEFAULT_PORT);
        assert_eq!(settings.max_history_entries, 200);
        assert_eq!(settings.max_history_bytes, 512 * 1024 * 1024);
        assert_eq!(settings.retention.as_secs(), 30 * 24 * 60 * 60);
        assert_eq!(settings.max_image_bytes, 20 * 1024 * 1024);
    }
}
