use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::image_clip::MAX_IMAGE_BYTES;

/// The TCP port RookieClip listens on.
///
/// The port is only reachable over Tailscale (or a user-pinned LAN address),
/// never on the public internet.
pub const DEFAULT_PORT: u16 = 47820;

/// Resolves the port shared by pairing, presence checks, and clipboard sync.
pub fn sync_port() -> crate::Result<u16> {
    match std::env::var("ROOKIECLIP_SYNC_PORT") {
        Err(std::env::VarError::NotPresent) => Ok(DEFAULT_PORT),
        value => value
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .filter(|port| *port != 0)
            .ok_or_else(|| {
                std::io::Error::other("ROOKIECLIP_SYNC_PORT must be an integer from 1 to 65535")
                    .into()
            }),
    }
}

pub const MIB: u64 = 1024 * 1024;
pub const MAX_FILE_MIB: u32 = 2048;
pub const UI_SCALE_OPTIONS: [u32; 5] = [80, 90, 100, 110, 125];
pub const DEFAULT_UI_SCALE: u32 = 90;
pub const UPDATE_INTERVAL_RANGE: std::ops::RangeInclusive<u32> = 60..=10_080;
pub const DEFAULT_UPDATE_INTERVAL_MINUTES: u32 = 360;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Appearance {
    #[default]
    Light,
    Dark,
    System,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayClickAction {
    #[default]
    QuickPanel,
    History,
    TogglePrivate,
    CopyLatest,
}

/// Preferences persisted on this device. Limits are validated before they reach
/// the capture and transport workers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub start_on_login: bool,
    pub start_hidden: bool,
    pub tray_click_action: TrayClickAction,
    pub copy_latest_on_tray_open: bool,
    pub quick_click_to_copy: bool,
    pub quick_click_to_paste: bool,
    pub close_quick_after_paste: bool,
    pub close_visible_quick_on_hotkey: bool,
    pub always_on_top: bool,
    pub hotkey: String,
    pub appearance: Appearance,
    pub accent_rgb: u32,
    pub ui_scale_percent: u32,
    pub quick_panel_size: Option<(i32, i32)>,
    pub update_check_minutes: u32,
    pub retention_days: u32,
    pub history_entries: u32,
    pub history_mib: u32,
    pub save_images: bool,
    pub image_mib: u32,
    pub save_files: bool,
    pub file_history_mib: u32,
    pub sync_images: bool,
    pub sync_files: bool,
    pub file_sync_mib: u32,
    pub hide_sensitive: bool,
    // Missing fields in an existing profile retain the pre-1.0 defaults.
    #[serde(default)]
    pub keep_sensitive_local: bool,
    #[serde(default)]
    pub ignore_password_managers: bool,
    pub ignored_apps: Vec<String>,
    pub ignore_duplicates: bool,
    pub min_text_chars: u32,
    pub private_mode: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        let defaults = Settings::default();
        Self {
            start_on_login: false,
            start_hidden: false,
            tray_click_action: TrayClickAction::QuickPanel,
            copy_latest_on_tray_open: false,
            quick_click_to_copy: false,
            quick_click_to_paste: false,
            close_quick_after_paste: true,
            close_visible_quick_on_hotkey: false,
            always_on_top: true,
            hotkey: defaults.quick_panel_hotkey,
            appearance: if cfg!(target_os = "macos") {
                Appearance::System
            } else {
                Appearance::Light
            },
            accent_rgb: 0x0d6968,
            ui_scale_percent: DEFAULT_UI_SCALE,
            quick_panel_size: None,
            update_check_minutes: DEFAULT_UPDATE_INTERVAL_MINUTES,
            retention_days: 30,
            history_entries: defaults.max_history_entries,
            history_mib: (defaults.max_history_bytes / MIB) as u32,
            save_images: true,
            image_mib: (MAX_IMAGE_BYTES as u64 / MIB) as u32,
            save_files: true,
            file_history_mib: MAX_FILE_MIB,
            sync_images: true,
            sync_files: true,
            file_sync_mib: MAX_FILE_MIB,
            hide_sensitive: false,
            keep_sensitive_local: true,
            ignore_password_managers: true,
            ignored_apps: Vec::new(),
            ignore_duplicates: false,
            min_text_chars: 0,
            private_mode: false,
        }
    }
}

/// Settings that can be copied between devices without moving identities,
/// credentials, local shortcuts, privacy state, or data-retention policies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortablePreferences {
    appearance: Appearance,
    accent_rgb: u32,
    ui_scale_percent: u32,
    tray_click_action: TrayClickAction,
    copy_latest_on_tray_open: bool,
    quick_click_to_copy: bool,
    close_quick_after_paste: bool,
    close_visible_quick_on_hotkey: bool,
    always_on_top: bool,
}

impl From<&Preferences> for PortablePreferences {
    fn from(pref: &Preferences) -> Self {
        Self {
            appearance: pref.appearance,
            accent_rgb: pref.accent_rgb,
            ui_scale_percent: pref.ui_scale_percent,
            tray_click_action: pref.tray_click_action,
            copy_latest_on_tray_open: pref.copy_latest_on_tray_open,
            quick_click_to_copy: pref.quick_click_to_copy,
            close_quick_after_paste: pref.close_quick_after_paste,
            close_visible_quick_on_hotkey: pref.close_visible_quick_on_hotkey,
            always_on_top: pref.always_on_top,
        }
    }
}

impl PortablePreferences {
    pub fn apply(self, local: &Preferences) -> crate::Result<Preferences> {
        Preferences {
            appearance: self.appearance,
            accent_rgb: self.accent_rgb,
            ui_scale_percent: self.ui_scale_percent,
            tray_click_action: self.tray_click_action,
            copy_latest_on_tray_open: self.copy_latest_on_tray_open,
            quick_click_to_copy: self.quick_click_to_copy,
            close_quick_after_paste: self.close_quick_after_paste,
            close_visible_quick_on_hotkey: self.close_visible_quick_on_hotkey,
            always_on_top: self.always_on_top,
            ..local.clone()
        }
        .validated()
    }
}

impl Preferences {
    pub fn validated(mut self) -> crate::Result<Self> {
        if !UPDATE_INTERVAL_RANGE.contains(&self.update_check_minutes) {
            return Err(std::io::Error::other("请输入 60–10080 之间的分钟数").into());
        }
        if !(1..=3650).contains(&self.retention_days)
            || !(1..=50_000).contains(&self.history_entries)
            || !(1..=16_384).contains(&self.history_mib)
            || !(1..=(MAX_IMAGE_BYTES as u64 / MIB) as u32).contains(&self.image_mib)
            || !(1..=MAX_FILE_MIB).contains(&self.file_history_mib)
            || !(1..=MAX_FILE_MIB).contains(&self.file_sync_mib)
            || self.min_text_chars > 128
            || self.accent_rgb > 0x00ff_ffff
            || !UI_SCALE_OPTIONS.contains(&self.ui_scale_percent)
        {
            return Err(std::io::Error::other("设置值超出允许范围").into());
        }
        self.hotkey = self.hotkey.trim().to_owned();
        if self.hotkey.is_empty()
            || self.hotkey.len() > 40
            || self.hotkey.chars().any(char::is_control)
        {
            return Err(std::io::Error::other("快捷键格式无效").into());
        }
        self.ignored_apps = self
            .ignored_apps
            .into_iter()
            .map(|name| name.trim().to_lowercase())
            .filter(|name| !name.is_empty())
            .collect();
        if self.ignored_apps.len() > 128
            || self.ignored_apps.iter().any(|name| {
                name.len() > 256
                    || name.contains(['/', '\\', ':'])
                    || name.chars().any(char::is_control)
            })
        {
            return Err(std::io::Error::other("忽略列表使用进程文件名，例如 example.exe").into());
        }
        self.ignored_apps.sort_unstable();
        self.ignored_apps.dedup();
        Ok(self)
    }

    pub fn storage(&self) -> Settings {
        Settings {
            retention: Duration::from_secs(u64::from(self.retention_days) * 86_400),
            max_history_entries: self.history_entries,
            max_history_bytes: u64::from(self.history_mib) * MIB,
            max_image_bytes: u64::from(self.image_mib) * MIB,
            quick_panel_hotkey: self.hotkey.clone(),
            ..Settings::default()
        }
    }

    pub fn ignored_source(&self, path: Option<&Path>) -> bool {
        let Some(name) = path.and_then(Path::file_name) else {
            return false;
        };
        let name = name.to_string_lossy().to_lowercase();
        let app_name = name.strip_suffix(".app").unwrap_or(&name);
        let manager = matches!(
            app_name,
            "1password.exe"
                | "1password"
                | "bitwarden.exe"
                | "bitwarden"
                | "keepass.exe"
                | "keepass"
                | "keepassxc.exe"
                | "keepassxc"
                | "proton pass.exe"
                | "proton pass"
                | "enpass.exe"
                | "enpass"
        );
        (self.ignore_password_managers && manager)
            || self
                .ignored_apps
                .iter()
                .any(|entry| entry == &name || entry == app_name)
    }
}

/// Recognizes a limited set of common secrets and card-number patterns.
pub fn looks_sensitive(text: &str) -> bool {
    if text.contains("PRIVATE KEY-----") {
        return true;
    }
    if text.split_whitespace().any(|token| {
        [
            "ghp_",
            "gho_",
            "github_pat_",
            "sk-proj-",
            "sk_live_",
            "xoxb-",
        ]
        .iter()
        .any(|prefix| {
            token
                .trim_start_matches(['"', '\'', '('])
                .strip_prefix(prefix)
                .is_some_and(|tail| tail.len() >= 12)
        })
    }) {
        return true;
    }
    for line in text.lines() {
        if let Some((label, value)) = line.split_once([':', '=']) {
            if matches!(
                label.trim().to_ascii_lowercase().as_str(),
                "password"
                    | "passwd"
                    | "api_key"
                    | "apikey"
                    | "access_token"
                    | "secret"
                    | "密码"
                    | "密钥"
            ) && !value.trim().is_empty()
            {
                return true;
            }
        }
    }
    text.split(|c: char| !(c.is_ascii_digit() || c == ' ' || c == '-'))
        .any(|part| {
            let mut digits = [0u8; 19];
            let mut len = 0;
            for digit in part.bytes().filter(u8::is_ascii_digit) {
                if len == digits.len() {
                    return false;
                }
                digits[len] = digit - b'0';
                len += 1;
            }
            (13..=19).contains(&len)
                && digits[0] != 0
                && digits[..len]
                    .iter()
                    .rev()
                    .enumerate()
                    .map(|(i, digit)| {
                        let n = if i % 2 == 0 { *digit } else { *digit * 2 };
                        u16::from(if n > 9 { n - 9 } else { n })
                    })
                    .sum::<u16>()
                    % 10
                    == 0
        })
}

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

    #[test]
    fn update_interval_defaults_for_older_profiles_and_validates_minutes() {
        let old: Preferences = serde_json::from_str("{}").unwrap();
        assert_eq!(old.update_check_minutes, 360);
        for minutes in [60, 95, 10_080] {
            let pref = Preferences {
                update_check_minutes: minutes,
                ..old.clone()
            };
            assert_eq!(pref.validated().unwrap().update_check_minutes, minutes);
        }
        for minutes in [0, 59, 10_081] {
            let pref = Preferences {
                update_check_minutes: minutes,
                ..old.clone()
            };
            assert!(pref.validated().is_err());
        }
    }

    #[test]
    fn preferences_validate_limits_and_recognize_configured_privacy_rules() -> crate::Result<()> {
        let existing: Preferences = serde_json::from_str("{}").unwrap();
        assert_eq!(existing.ui_scale_percent, 90);
        assert_eq!(existing.tray_click_action, TrayClickAction::QuickPanel);
        assert_eq!(existing.quick_panel_size, None);
        assert!(!existing.quick_click_to_copy);
        assert!(!existing.quick_click_to_paste);
        assert!(existing.close_quick_after_paste);
        assert!(!existing.close_visible_quick_on_hotkey);
        let preferences = Preferences {
            ignored_apps: vec![" Example.exe ".into(), "example.exe".into()],
            ignore_password_managers: true,
            history_entries: 37,
            retention_days: 2,
            ..Preferences::default()
        }
        .validated()?;
        assert_eq!(preferences.ignored_apps, ["example.exe"]);
        assert!(preferences.ignored_source(Some(Path::new("Example.exe"))));
        assert!(preferences.ignored_source(Some(Path::new("Bitwarden.exe"))));
        assert!(!preferences.ignored_source(Some(Path::new("notepad.exe"))));
        assert_eq!(preferences.storage().max_history_entries, 37);
        assert!(Preferences {
            file_sync_mib: MAX_FILE_MIB + 1,
            ..preferences
        }
        .validated()
        .is_err());
        assert!(looks_sensitive("password=fixture-value"));
        assert!(looks_sensitive("test card 4111 1111 1111 1111"));
        assert!(!looks_sensitive("版本 2026.12.07"));
        assert!(Preferences {
            ui_scale_percent: 0,
            ..Preferences::default()
        }
        .validated()
        .is_err());
        Ok(())
    }

    #[test]
    fn shared_settings_change_appearance_and_controls_without_overwriting_local_policies(
    ) -> crate::Result<()> {
        let local = Preferences {
            hotkey: "Ctrl+Shift+V".into(),
            quick_panel_size: Some((420, 560)),
            quick_click_to_paste: true,
            start_on_login: true,
            private_mode: true,
            retention_days: 365,
            ..Preferences::default()
        };
        let remote = Preferences {
            accent_rgb: 0x255eb0,
            ui_scale_percent: 110,
            tray_click_action: TrayClickAction::CopyLatest,
            ..Preferences::default()
        };
        let shared = PortablePreferences::from(&remote);
        let merged = shared.apply(&local)?;
        assert_eq!(PortablePreferences::from(&merged), shared);
        assert_eq!(merged.hotkey, local.hotkey);
        assert_eq!(merged.quick_panel_size, local.quick_panel_size);
        assert!(merged.quick_click_to_paste);
        assert!(merged.start_on_login && merged.private_mode);
        assert_eq!(merged.retention_days, 365);
        assert!(PortablePreferences {
            ui_scale_percent: 999,
            ..shared
        }
        .apply(&local)
        .is_err());
        Ok(())
    }
}
