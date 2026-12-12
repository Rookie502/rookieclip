//! Stable Windows launcher and the tray/hotkey bridge for its desktop child.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::handoff::{self, Foreground, UpdateShell};
use crate::windows_hint::Hint;
use crate::windows_layout::{self as layout, LAUNCHER};
use crate::windows_shell::{
    Event, Shell, TrayCommand, TrayEvent, HOST_ATTACH, HOST_EVENT, HOST_HOTKEY,
};

const HOST: &str = "RookieClipHost.exe";
const HOST_WINDOW: &str = "ROOKIECLIP_RESIDENT_HWND";
const HOST_DIRECTORY: &str = "ROOKIECLIP_RESIDENT_DIR";
const ACTIVATE: &str = "resident-open";
const APPLY: &str = "resident-apply";
const EXIT: &str = "resident-exit";
const LAYOUT_FALLBACK: &str = "ROOKIECLIP_LAYOUT_FALLBACK";
const MIGRATOR: &str = "migrate-";
const PAUSE: Duration = Duration::from_millis(25);
pub const HOTKEY: usize = 1;
pub const TRAY_OPEN: usize = 2;
pub const SETTINGS: usize = 3;
pub const STARTUP: usize = 4;
pub const PRIVATE: usize = 5;
pub const QUIT: usize = 6;
pub const HISTORY: usize = 7;
pub const QUICK: usize = 8;
pub const DARK: u32 = 1;
pub const PRIVATE_MODE: u32 = 2;
pub const LOGIN: u32 = 4;
pub const LOGIN_READY: u32 = 8;
pub const PRIVATE_READY: u32 = 16;

#[derive(Clone, Copy)]
pub struct RemoteShell {
    handle: HWND,
    published: Option<u32>,
}

impl RemoteShell {
    pub fn from_env() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        let current = exe.parent()?;
        let directory = PathBuf::from(std::env::var_os(HOST_DIRECTORY)?);
        if current.file_name()? != OsStr::new("current")
            || directory != handoff::staging_dir(current.parent()?)
        {
            return None;
        }
        let window = std::env::var(HOST_WINDOW).ok()?.parse::<usize>().ok()?;
        let handle = HWND(window as *mut _);
        unsafe { IsWindow(Some(handle)).as_bool() }.then_some(Self {
            handle,
            published: None,
        })
    }

    pub fn handle(self) -> HWND {
        self.handle
    }

    pub fn register(self, sender: HWND, modifiers: u32, key: u32) -> bool {
        let mut response = 0;
        let sent = unsafe {
            SendMessageTimeoutW(
                self.handle,
                HOST_HOTKEY,
                WPARAM(((key << 8) | modifiers) as usize),
                LPARAM(sender.0 as isize),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                150,
                Some(&mut response),
            )
        };
        sent.0 != 0 && response == 1
    }

    pub fn publish(&mut self, sender: HWND, state: u32) {
        if self.published == Some(state) {
            return;
        }
        if unsafe {
            PostMessageW(
                Some(self.handle),
                HOST_ATTACH,
                WPARAM(state as usize),
                LPARAM(sender.0 as isize),
            )
        }
        .is_ok()
        {
            self.published = Some(state);
        }
    }
}

pub fn attached() -> bool {
    RemoteShell::from_env().is_some()
}

pub fn active() -> bool {
    std::env::var_os(HOST_DIRECTORY).is_some()
}

pub fn manages_update_root(root: &Path) -> bool {
    layout::is_managed(root)
}

pub fn start_if_installed(mode: &str, networked: bool) -> io::Result<bool> {
    let Some(locator) = layout::installed() else {
        return Ok(false);
    };
    let root = locator.get_root_dir();
    if layout::is_managed(&root) {
        let fixed = fixed_launcher(&root)?;
        if std::env::current_exe()? == fixed {
            run(root, mode.into(), networked)?;
        } else {
            spawn_resident(&fixed, &root, mode, networked)?;
        }
        return Ok(true);
    }

    if std::env::var_os(LAYOUT_FALLBACK).is_none() {
        let directory = handoff::staging_dir(&root);
        fs::create_dir_all(&directory)?;
        let lock = instance_lock(&directory)?;
        if !layout::try_lock(&lock)? {
            publish(&directory.join(ACTIVATE), mode.as_bytes())?;
            return Ok(true);
        }
        if start_migrator(&locator, mode, networked).is_ok() {
            return Ok(true);
        }
    }
    launch_legacy(&locator, mode, networked)?;
    Ok(true)
}

pub fn needs_layout_migration() -> bool {
    std::env::var_os(LAYOUT_FALLBACK).is_none()
        && layout::installed().is_some_and(|locator| !layout::is_managed(&locator.get_root_dir()))
}

/// An old login shortcut may still run the retired resident. Converge on
/// the migrated desktop before the retired copy starts any update checks.
pub fn redirect_legacy_desktop(mode: &str, networked: bool) -> io::Result<bool> {
    let Some(legacy) = layout::current_installation() else {
        return Ok(false);
    };
    if legacy.get_is_portable() || layout::managed_desktop(&legacy.get_root_dir()).is_none() {
        return Ok(false);
    }
    start_migrator(&legacy, mode, networked)?;
    Ok(true)
}

/// Called after an upgraded desktop has passed its startup probe. The worker
/// waits for the old desktop and resident to exit before moving the entry point.
pub fn migrate_when_idle(networked: bool) -> io::Result<bool> {
    let Some(locator) = layout::installed() else {
        return Ok(false);
    };
    if layout::is_managed(&locator.get_root_dir()) {
        return Ok(false);
    }
    start_migrator(&locator, "--panel", networked)?;
    Ok(true)
}

fn start_migrator(
    locator: &velopack::locator::VelopackLocator,
    mode: &str,
    networked: bool,
) -> io::Result<()> {
    let root = locator.get_root_dir();
    let directory = handoff::staging_dir(&root);
    fs::create_dir_all(&directory)?;
    let pid = std::process::id();
    let file = directory.join(format!("{MIGRATOR}{pid}.exe"));
    fs::copy(locator.get_main_exe_path(), &file)?;
    let mut command = handoff::background(file.as_os_str());
    command
        .args(["--migrate-layout"])
        .arg(root)
        .arg(pid.to_string())
        .arg(mode);
    if networked {
        command.arg("--sync");
    }
    command.spawn()?;
    Ok(())
}

pub fn migrate_layout(
    root: PathBuf,
    parent: u32,
    mode: OsString,
    networked: bool,
) -> io::Result<()> {
    let directory = handoff::staging_dir(&root);
    if !layout::profile_supports_updates()
        || std::env::current_exe()? != directory.join(format!("{MIGRATOR}{parent}.exe"))
    {
        return Err(io::Error::other("invalid migration worker location"));
    }
    std::env::set_current_dir(&directory)?;
    let legacy = layout::locator(&root)?;
    if legacy.get_is_portable() {
        return Err(io::Error::other("a portable directory cannot be migrated"));
    }
    let migration_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join("migration.lock"))?;
    if !layout::try_lock(&migration_lock)? {
        return Ok(());
    }
    let mode = mode.to_str().unwrap_or("--popup");
    let result = (|| {
        handoff::wait_for_migration_parent(parent)?;
        let lock = instance_lock(&directory)?;
        if !layout::try_lock(&lock)? {
            publish(&directory.join(EXIT), b"exit")?;
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            loop {
                if layout::try_lock(&lock)? {
                    break;
                }
                if std::time::Instant::now() >= deadline {
                    return Err(io::Error::other("the previous resident is still running"));
                }
                thread::sleep(PAUSE);
            }
        }
        let existing = layout::managed_desktop(&root).is_some();
        let desktop = layout::migrate(&legacy)?;
        let launched = spawn_resident(&fixed_launcher(&desktop)?, &desktop, mode, networked);
        if launched.is_err() && !existing {
            layout::clear_migration_marker(&desktop)?;
        }
        launched
    })();
    if let Err(error) = result {
        let _ = fs::write(directory.join("migration-error.txt"), error.to_string());
        launch_legacy(&legacy, mode, networked)?;
    }
    Ok(())
}

fn fixed_launcher(root: &Path) -> io::Result<PathBuf> {
    root.parent()
        .map(|outer| outer.join(LAUNCHER))
        .ok_or_else(|| io::Error::other("missing fixed launcher directory"))
}

fn spawn_resident(host: &Path, root: &Path, mode: &str, networked: bool) -> io::Result<()> {
    let mut command = resident_command(host, root, mode, networked);
    command.env_remove(LAYOUT_FALLBACK).spawn()?;
    Ok(())
}

fn resident_command(host: &Path, root: &Path, mode: &str, networked: bool) -> Command {
    let mut command = handoff::background(host.as_os_str());
    command
        .arg("--resident")
        .arg(root)
        .arg(mode)
        .env_remove(HOST_DIRECTORY)
        .env_remove(HOST_WINDOW)
        .env_remove("ROOKIECLIP_UPDATE_HANDOFF");
    if networked {
        command.arg("--sync");
    }
    command
}

fn launch_legacy(
    locator: &velopack::locator::VelopackLocator,
    mode: &str,
    networked: bool,
) -> io::Result<()> {
    let root = locator.get_root_dir();
    let directory = handoff::staging_dir(&root);
    fs::create_dir_all(&directory)?;
    let host = directory.join(HOST);
    if !host.is_file() {
        let staging = host.with_extension(format!("{}.tmp", std::process::id()));
        fs::copy(locator.get_main_exe_path(), &staging)?;
        if let Err(error) = fs::rename(&staging, &host) {
            let _ = fs::remove_file(staging);
            if !host.is_file() {
                return Err(error);
            }
        }
    }
    resident_command(&host, &root, mode, networked)
        .env(LAYOUT_FALLBACK, "1")
        .spawn()?;
    Ok(())
}

pub fn startup_command(mode: &str) -> Option<String> {
    let root = layout::installed()?.get_root_dir();
    if layout::is_managed(&root) {
        let fixed = fixed_launcher(&root).ok()?;
        return Some(format!(r#""{}" {mode}"#, fixed.display()));
    }
    let host = handoff::staging_dir(&root).join(HOST);
    host.is_file().then(|| {
        format!(
            r#""{}" --resident "{}" {mode}"#,
            host.display(),
            root.display()
        )
    })
}

pub(crate) fn submit_update(directory: &Path) -> io::Result<()> {
    let host = std::env::var_os(HOST_DIRECTORY)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("resident host unavailable"))?;
    if directory.parent() != Some(host.as_path()) || !attached() {
        return Err(io::Error::other(
            "update does not belong to the resident host",
        ));
    }
    let name = directory
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| io::Error::other("invalid update directory"))?;
    publish(&host.join(APPLY), name.as_bytes())
}

pub fn request_exit() {
    if let Some(folder) = std::env::var_os(HOST_DIRECTORY) {
        let _ = publish(&PathBuf::from(folder).join(EXIT), b"exit");
    }
}

pub fn stop_before_uninstall() {
    if let Some(locator) = layout::installed() {
        let directory = handoff::staging_dir(&locator.get_root_dir());
        if let Ok(lock) = instance_lock(&directory) {
            match lock.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    let _ = publish(&directory.join(EXIT), b"exit");
                    if !(0..100).any(|_| {
                        thread::sleep(PAUSE);
                        lock.try_lock().is_ok()
                    }) {
                        return;
                    }
                }
                Err(TryLockError::Error(_)) => return,
            }
            remove_startup_entry(&directory.join(HOST));
            if layout::is_managed(&locator.get_root_dir()) {
                if let Ok(fixed) = fixed_launcher(&locator.get_root_dir()) {
                    remove_startup_entry(&fixed);
                }
            } else {
                let _ = fs::remove_file(directory.join(HOST));
            }
        }
    }
}

fn remove_startup_entry(host: &Path) {
    use windows::core::w;
    use windows::Win32::System::Registry::{
        RegDeleteKeyValueW, RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ,
    };
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let name = w!("RookieClip");
    let mut command = vec![0u16; 32768];
    let mut bytes = (command.len() * size_of::<u16>()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_SZ,
            None,
            Some(command.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if status.is_ok() {
        command.truncate(bytes as usize / size_of::<u16>());
        let command = String::from_utf16_lossy(&command);
        let quoted = format!(r#""{}""#, host.display());
        if command
            .strip_prefix(&quoted)
            .is_some_and(|args| args.starts_with(' '))
        {
            let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, name) };
        }
    }
}

pub(crate) fn instance_lock(directory: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join("resident.lock"))
}

fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&temporary, bytes)?;
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(temporary);
        return Err(error);
    }
    Ok(())
}

fn consume(path: &Path) -> Option<String> {
    let pending = path.with_extension("working");
    fs::rename(path, &pending).ok()?;
    let text = fs::read_to_string(&pending).ok();
    let _ = fs::remove_file(pending);
    text
}

pub fn run(root: PathBuf, mode: OsString, networked: bool) -> io::Result<()> {
    let directory = handoff::staging_dir(&root);
    let exe = std::env::current_exe()?;
    if layout::is_managed(&root) {
        let fixed = fixed_launcher(&root)?;
        let legacy_launcher = fixed.with_file_name("current").join(LAUNCHER);
        if exe != fixed && exe != legacy_launcher {
            return Err(io::Error::other("invalid managed resident location"));
        }
    } else {
        if exe != directory.join(HOST) {
            return Err(io::Error::other("invalid resident host location"));
        }
        if let Some(desktop) = layout::managed_desktop(&root) {
            return spawn_resident(
                &fixed_launcher(&desktop)?,
                &desktop,
                mode.to_str().unwrap_or("--popup"),
                networked,
            );
        }
    }
    let mode = match mode.to_str() {
        Some("--ui") => "--ui",
        Some("--panel") => "--panel",
        _ => "--popup",
    };
    fs::create_dir_all(&directory)?;
    std::env::set_current_dir(&directory)?;
    let lock = instance_lock(&directory)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            publish(&directory.join(ACTIVATE), mode.as_bytes())?;
            return Ok(());
        }
        Err(TryLockError::Error(error)) => return Err(error),
    }
    let _ = fs::remove_file(directory.join(EXIT));
    let _ = fs::remove_file(directory.join(APPLY));
    let mut resident = Resident {
        shell: Shell::resident().map_err(io::Error::other)?,
        directory,
        root,
        child: None,
        networked,
        queued: None,
        hint: None,
        updating: false,
        exiting: false,
        exit_delivered: false,
        state: 0,
    };
    resident.launch(mode)?;
    resident.run()
}

struct Resident {
    shell: Shell,
    directory: PathBuf,
    root: PathBuf,
    child: Option<Child>,
    networked: bool,
    queued: Option<Foreground>,
    hint: Option<Hint>,
    updating: bool,
    exiting: bool,
    exit_delivered: bool,
    state: u32,
}

impl Resident {
    fn launch(&mut self, mode: &str) -> io::Result<()> {
        let mut command =
            handoff::background(self.root.join("current/rookieclip-daemon.exe").as_os_str());
        command.arg(mode);
        if self.networked {
            command.arg("--sync");
        }
        self.configure_child(&mut command);
        let child = command.spawn()?;
        self.spawned(child.id());
        self.child = Some(child);
        Ok(())
    }

    fn run(&mut self) -> io::Result<()> {
        loop {
            if !self.exiting {
                if let Some(name) = consume(&self.directory.join(APPLY)) {
                    if let Some(pid) = self.child.as_ref().map(Child::id) {
                        if !name.is_empty()
                            && name
                                .bytes()
                                .all(|byte| byte.is_ascii_digit() || byte == b'-')
                        {
                            let attempt = self.directory.join(name);
                            let root = self.root.clone();
                            self.updating = true;
                            match handoff::supervise_resident(&attempt, &root, pid, self) {
                                Ok(child) => self.child = Some(child),
                                Err(error) => {
                                    let _ = fs::write(
                                        attempt.join("resident-error.txt"),
                                        error.to_string(),
                                    );
                                }
                            }
                            self.updating = false;
                            self.hint = None;
                        }
                    }
                }
            }
            self.reap_child()?;
            self.poll();
            if self.exiting && self.child.is_none() {
                return Ok(());
            }
            if !self.updating && !self.root.join("current").try_exists()? {
                return Ok(());
            }
            thread::sleep(PAUSE);
        }
    }

    fn reap_child(&mut self) -> io::Result<()> {
        if let Some(child) = self.child.as_mut() {
            if child.try_wait()?.is_some() {
                self.child = None;
                self.shell.expect_peer(None);
            }
        }
        Ok(())
    }

    fn action(&mut self, action: usize) {
        if self.updating {
            if action == QUIT {
                self.exiting = true;
            } else if matches!(action, HOTKEY | TRAY_OPEN | QUICK) {
                self.queued = Foreground::capture();
                if self.hint.is_none() {
                    self.hint = Hint::show(self.state & DARK != 0);
                }
            }
            return;
        }
        if action == QUIT {
            self.exiting = true;
        }
        if let Some((window, _)) = self.shell.peer() {
            let mut pid = 0;
            unsafe {
                GetWindowThreadProcessId(window, Some(&mut pid));
                if pid != 0 && matches!(action, HOTKEY | TRAY_OPEN | QUICK | HISTORY | SETTINGS) {
                    let _ = AllowSetForegroundWindow(pid);
                }
                let delivered = PostMessageW(
                    Some(window),
                    HOST_EVENT,
                    WPARAM(action),
                    LPARAM(self.shell.handle().0 as isize),
                )
                .is_ok();
                if action == QUIT && delivered {
                    self.exit_delivered = true;
                }
            }
        } else if self.child.is_none() && !self.exiting {
            let mode = if matches!(action, HISTORY | SETTINGS) {
                "--ui"
            } else {
                "--popup"
            };
            let _ = self.launch(mode);
        } else if matches!(action, HOTKEY | TRAY_OPEN | QUICK) {
            self.queued = Foreground::capture();
        }
    }
}

impl UpdateShell for Resident {
    fn poll(&mut self) {
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if self.shell.is_thread_hotkey(&message) {
                    self.action(HOTKEY);
                    continue;
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        if let Some((_, state)) = self.shell.peer() {
            self.state = state;
            self.shell.set_private_mode(state & PRIVATE_MODE != 0);
        }
        while let Ok(event) = self.shell.events.try_recv() {
            match event {
                Event::Hotkey => self.action(HOTKEY),
                Event::Tray(value) => match self.shell.tray_event(value) {
                    Some(TrayEvent::Open) => self.action(TRAY_OPEN),
                    Some(TrayEvent::Menu) if self.updating => {
                        if self.hint.is_none() {
                            self.hint = Hint::show(self.state & DARK != 0);
                        }
                    }
                    Some(TrayEvent::Menu) => {
                        if let Some(command) = self.shell.tray_menu(
                            self.state & LOGIN != 0,
                            !self.updating && self.state & LOGIN_READY != 0,
                            !self.updating && self.state & PRIVATE_READY != 0,
                        ) {
                            self.action(match command {
                                TrayCommand::Settings => SETTINGS,
                                TrayCommand::Startup => STARTUP,
                                TrayCommand::Private => PRIVATE,
                                TrayCommand::Exit => QUIT,
                            });
                        }
                    }
                    None => {}
                },
                Event::AppearanceChanged => self.shell.refresh_tray_appearance(),
                Event::Recreate => self.shell.recreate_tray(),
                Event::Exit => self.action(QUIT),
                _ => {}
            }
        }
        if consume(&self.directory.join(EXIT)).is_some() {
            self.action(QUIT);
        }
        if self.exiting && !self.exit_delivered && self.shell.peer().is_some() && !self.updating {
            self.action(QUIT);
        }
        if let Some(mode) = consume(&self.directory.join(ACTIVATE)) {
            if mode == "--panel" {
                if !self.updating && !self.exiting {
                    let _ = self.reap_child();
                    if self.child.is_none() {
                        let _ = self.launch("--panel");
                    }
                }
            } else {
                self.action(if mode == "--ui" { HISTORY } else { QUICK });
            }
        }
        if !self.updating
            && !self.exiting
            && self.shell.peer().is_some()
            && self
                .queued
                .take()
                .is_some_and(|request| request == Foreground::current())
        {
            self.action(QUICK);
        }
    }

    fn release(&mut self) -> Option<Foreground> {
        self.hint = None;
        self.queued.take()
    }

    fn configure_child(&self, command: &mut Command) {
        command
            .current_dir(&self.directory)
            .env(HOST_DIRECTORY, &self.directory)
            .env(HOST_WINDOW, (self.shell.handle().0 as usize).to_string());
    }

    fn spawned(&mut self, pid: u32) {
        self.shell.expect_peer(Some(pid));
        self.exit_delivered = false;
    }
}
