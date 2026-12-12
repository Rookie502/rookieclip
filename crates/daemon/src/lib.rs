#![cfg(windows)]

#[path = "desktop/brand.rs"]
mod brand;
pub mod handoff;
pub mod resident;
#[path = "desktop/tray_menu.rs"]
mod tray_menu;
mod windows_hint;
mod windows_layout;
pub mod windows_shell;
