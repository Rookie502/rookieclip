use std::io;

/// Errors surfaced by the core crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The Tailscale CLI could not be found on this system.
    #[error("the Tailscale CLI was not found on this system")]
    TailscaleMissing,

    /// The Tailscale CLI ran, but reported a failure.
    #[error("`tailscale status` failed: {0}")]
    TailscaleFailed(String),

    /// `tailscale status --json` produced output we could not parse.
    #[error("could not parse `tailscale status --json`: {0}")]
    TailscaleParse(#[from] serde_json::Error),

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
