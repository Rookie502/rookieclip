//! Layout shared between legacy Velopack installations and the fixed launcher.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use velopack::locator::{
    auto_locate_app_manifest, find_local_full_packages, LocationContext, VelopackLocator,
};

use crate::handoff;

pub(crate) const LAUNCHER: &str = "RookieClip.exe";
const DESKTOP: &str = "desktop";
const MANAGED: &str = ".rookieclip-managed";
const PORTABLE: &str = ".portable";
const UPDATER: &str = "Update.exe";

pub(crate) fn app_id() -> &'static str {
    if cfg!(debug_assertions) && option_env!("ROOKIECLIP_UPDATE_FIXTURE").is_some() {
        "RookieClip.UpdateFixture"
    } else {
        "RookieClip.Program"
    }
}

pub(crate) fn profile_supports_updates() -> bool {
    let isolated = std::env::var_os("ROOKIECLIP_DB_PATH").is_some_and(|path| !path.is_empty());
    isolated == (app_id() == "RookieClip.UpdateFixture")
}

pub(crate) fn locator(root: &Path) -> io::Result<VelopackLocator> {
    let locator =
        auto_locate_app_manifest(LocationContext::FromSpecifiedRootDir(root.to_owned(), None))
            .map_err(io::Error::other)?;
    if locator.get_manifest_id() != app_id() {
        return Err(io::Error::other("unexpected RookieClip package identity"));
    }
    Ok(locator)
}

pub(crate) fn is_managed(root: &Path) -> bool {
    root.file_name() == Some(OsStr::new(DESKTOP)) && root.join(MANAGED).is_file()
}

pub(crate) fn clear_migration_marker(root: &Path) -> io::Result<()> {
    fs::remove_file(root.join(MANAGED))
}

pub(crate) fn managed_desktop(outer: &Path) -> Option<PathBuf> {
    let root = outer.join(DESKTOP);
    (is_managed(&root) && locator(&root).is_ok()).then_some(root)
}

pub(crate) fn current_installation() -> Option<VelopackLocator> {
    if !profile_supports_updates() {
        return None;
    }
    let located = auto_locate_app_manifest(LocationContext::FromCurrentExe).ok()?;
    (located.get_manifest_id() == app_id()).then_some(located)
}

pub(crate) fn installed() -> Option<VelopackLocator> {
    let located = current_installation()?;
    let root = located.get_root_dir();
    if let Some(nested) = managed_desktop(&root) {
        locator(&nested).ok()
    } else {
        (!located.get_is_portable() || is_managed(&root)).then_some(located)
    }
}

/// Copy the known installation before switching its entry point. Until the
/// marker is committed, the old installer, daemon and shortcuts can still run.
pub(crate) fn migrate(legacy: &VelopackLocator) -> io::Result<PathBuf> {
    let outer = legacy.get_root_dir();
    if let Some(desktop) = managed_desktop(&outer) {
        return Ok(desktop);
    }
    let desktop = outer.join(DESKTOP);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let stage = outer.join(format!(".rookieclip-stage-{}-{stamp}", std::process::id()));
    if !desktop.exists() {
        fs::create_dir(&stage)?;
        let result = (|| {
            handoff::copy_program(&legacy.get_current_bin_dir(), &stage.join("current"))?;
            fs::copy(legacy.get_update_path(), stage.join(UPDATER))?;
            fs::create_dir(stage.join("packages"))?;
            fs::write(stage.join(PORTABLE), [])?;
            copy_cached_package(legacy, &stage)?;
            check_copy(legacy, &stage)?;
            fs::rename(&stage, &desktop)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&stage);
        }
        result?;
    }
    check_copy(legacy, &desktop)?;
    handoff::migrate_rejection(&outer, &desktop)?;

    let fixed = outer.join(LAUNCHER);
    let temporary = outer.join(format!(".rookieclip-entry-{stamp}.exe"));
    fs::copy(legacy.get_main_exe_path(), &temporary)?;
    let replaced = retry_locked(|| fs::rename(&temporary, &fixed));
    if replaced.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    replaced?;
    // Velopack uses its internal portable mode to avoid writing shortcuts
    // for the nested package. The outer installation remains registered.
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(desktop.join(MANAGED))?;
    Ok(desktop)
}

fn check_copy(legacy: &VelopackLocator, copy: &Path) -> io::Result<()> {
    let nested = locator(copy)?;
    if !nested.get_is_portable()
        || nested.get_manifest_version() != legacy.get_manifest_version()
        || !nested
            .get_current_bin_dir()
            .join("rookieclip-daemon.exe")
            .is_file()
    {
        return Err(io::Error::other("incomplete RookieClip desktop directory"));
    }
    Ok(())
}

fn copy_cached_package(legacy: &VelopackLocator, stage: &Path) -> io::Result<()> {
    if let Some((package, _)) = find_local_full_packages(&legacy.get_packages_dir())
        .into_iter()
        .find(|(_, manifest)| {
            manifest.id == legacy.get_manifest_id()
                && manifest.version == legacy.get_manifest_version()
        })
    {
        fs::copy(
            &package,
            stage.join("packages").join(package.file_name().unwrap()),
        )?;
    }
    let channel_id = legacy.get_packages_dir().join(".betaId");
    if channel_id.is_file() {
        fs::copy(channel_id, stage.join("packages/.betaId"))?;
    }
    Ok(())
}

pub(crate) fn retry_locked<T>(operation: impl Fn() -> io::Result<T>) -> io::Result<T> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    loop {
        let result = operation();
        if result.as_ref().is_ok()
            || !result
                .as_ref()
                .is_err_and(|error| matches!(error.raw_os_error(), Some(5 | 32)))
            || std::time::Instant::now() >= deadline
        {
            return result;
        }
        std::thread::sleep(std::time::Duration::from_millis(60));
    }
}

pub(crate) fn try_lock(file: &fs::File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_can_resume_before_the_completion_marker() -> io::Result<()> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let outer = std::env::temp_dir().join(format!("rookieclip-layout-{nonce}"));
        let current = outer.join("current");
        fs::create_dir_all(&current)?;
        let outcome = (|| {
            fs::write(current.join("sq.version"), format!(
                "<package><metadata><id>{}</id><version>0.1.0</version><mainExe>RookieClip.exe</mainExe></metadata></package>",
                app_id()
            ))?;
            fs::write(current.join(LAUNCHER), b"stable launcher")?;
            fs::write(current.join("rookieclip-daemon.exe"), b"desktop")?;
            fs::write(outer.join(UPDATER), b"updater")?;
            fs::write(outer.join(LAUNCHER), b"execution stub")?;
            let old = locator(&outer)?;
            let desktop = migrate(&old)?;
            assert_eq!(fs::read(outer.join(LAUNCHER))?, b"stable launcher");
            assert_eq!(managed_desktop(&outer), Some(desktop.clone()));
            fs::remove_file(desktop.join(MANAGED))?;
            assert!(managed_desktop(&outer).is_none());
            assert_eq!(migrate(&old)?, desktop);
            assert!(current.join("sq.version").is_file());
            assert_eq!(
                fs::read(desktop.join("current/rookieclip-daemon.exe"))?,
                b"desktop"
            );
            Ok(())
        })();
        fs::remove_dir_all(outer)?;
        outcome
    }
}
