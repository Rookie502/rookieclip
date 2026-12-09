//! RookieClip core.
//!
//! This crate deliberately has **no GUI dependencies**. It owns the clipboard
//! capture path, the transport layer and the storage layer, so that it can be
//! embedded either in the Tauri host (a later milestone) or in a standalone
//! daemon process without a rewrite.
//!
//! The design constraints below are enforced in review; see
//! `docs/architecture.md` §4.3 for the reasoning.
//!
//! 1. The UI thread never blocks.
//! 2. Only the clipboard reader may open and read the Win32 clipboard.
//! 3. Every channel is bounded and used with `try_send`.
//! 4. Every external call has a timeout.
//! 5. Pausing is an atomic flag, never a thread lifecycle operation.

#[cfg(any(windows, target_os = "macos"))]
pub mod clipboard;
pub mod config;
pub mod discovery;
pub mod error;
pub mod file_drop;
pub mod image_clip;
pub mod model;
pub mod storage;
pub mod transport;

pub use error::{Error, Result};
