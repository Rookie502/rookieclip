use std::io;

/// Errors surfaced by the core crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The Tailscale CLI could not be found on this system.
    #[error("the Tailscale CLI was not found on this system")]
    TailscaleMissing,

    /// The current process is unable to access the local Tailscale service.
    #[error("permission denied connecting to the local Tailscale service")]
    TailscaleAccessDenied,

    /// The Tailscale CLI ran, but reported a failure.
    #[error("`tailscale status` failed: {0}")]
    TailscaleFailed(String),

    /// `tailscale status --json` produced output we could not parse.
    #[error("could not parse `tailscale status --json`: {0}")]
    TailscaleParse(#[from] serde_json::Error),

    /// A file or directory referenced by clipboard history has disappeared.
    #[error("文件或文件夹已移动、删除，或接收缓存已清理")]
    HistoryFileUnavailable,

    #[cfg(target_os = "macos")]
    #[error("RookieClip Identity Host needs permission to read the login keychain")]
    MacIdentityAuthorizationRequired,

    #[cfg(target_os = "macos")]
    #[error("RookieClip Identity Host is unavailable or could not be verified")]
    MacIdentityHostUnavailable,

    #[cfg(target_os = "macos")]
    #[error("the saved RookieClip identity could not be used ({0})")]
    MacIdentityKeyUnavailable(i32),

    /// A clipboard or window API reported a Windows error.
    #[cfg(windows)]
    #[error(transparent)]
    Windows(#[from] windows::core::Error),

    /// A SQLite operation could not be completed.
    #[error("SQLite history: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// An operating-system level failure.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Convenience alias used across the core crate.
pub type Result<T> = std::result::Result<T, Error>;
