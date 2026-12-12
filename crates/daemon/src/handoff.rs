//! Windows handoff protocol shared by the launcher and the desktop process.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use velopack::locator::{auto_locate_app_manifest, LocationContext, VelopackLocator};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::windows_hint::Hint;

const HANDOFF: &str = ".rookieclip-update-handoffs";
const SUPERVISOR: &str = "supervisor.exe";
const HANDOFF_ENV: &str = "ROOKIECLIP_UPDATE_HANDOFF";
const FAILED_VERSION: &str = "failed-version";
const READY: &str = "ready";
const RELEASED: &str = "released";
const ACCEPTED: &str = "accepted";
const POLL_INTERVAL: Duration = Duration::from_millis(15);
const APPLY_TIMEOUT: Duration = Duration::from_secs(75);
const START_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Deserialize, Serialize)]
struct Plan {
    root: PathBuf,
    package: String,
    version: String,
    old_pid: u32,
    networked: bool,
    hotkey: Option<(u32, u32)>,
    #[serde(default)]
    dark: bool,
    #[serde(default)]
    clipboard_sequence: Option<u32>,
    #[serde(default)]
    exit_after_update: bool,
}

pub struct Prepared {
    directory: PathBuf,
    plan: Plan,
}

impl Prepared {
    pub fn new(locator: &VelopackLocator, package: &str, version: &str) -> io::Result<Self> {
        let root = locator.get_root_dir();
        let work = staging_dir(&root);
        fs::create_dir_all(&work)?;
        remove_completed_attempts(&work);
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let directory = work.join(format!("{}-{}", std::process::id(), id.as_nanos()));
        fs::create_dir(&directory)?;
        let plan = Plan {
            root,
            package: package.into(),
            version: version.into(),
            old_pid: std::process::id(),
            networked: false,
            hotkey: None,
            dark: false,
            clipboard_sequence: None,
            exit_after_update: false,
        };
        let prepared = Self { directory, plan };
        copy_program(
            &locator.get_current_bin_dir(),
            &prepared.directory.join("previous"),
        )?;
        fs::copy(
            locator.get_update_path(),
            prepared.directory.join("previous-updater.exe"),
        )?;
        if !crate::resident::attached() {
            fs::copy(
                locator.get_main_exe_path(),
                prepared.directory.join(SUPERVISOR),
            )?;
        }
        Ok(prepared)
    }

    pub fn apply_on_exit(mut self) -> io::Result<()> {
        // The installed resident may already be exiting or predate this protocol.
        // Use the matching copy of the launcher from the prepared backup.
        self.plan.exit_after_update = true;
        let supervisor = self.directory.join(SUPERVISOR);
        if !supervisor.exists() {
            fs::copy(self.directory.join("previous/RookieClip.exe"), &supervisor)?;
        }
        fs::write(
            self.directory.join("plan.json"),
            serde_json::to_vec(&self.plan)?,
        )?;
        background(supervisor.as_os_str())
            .env_remove("ROOKIECLIP_RESIDENT_DIR")
            .env_remove("ROOKIECLIP_RESIDENT_HWND")
            .env_remove(HANDOFF_ENV)
            .arg("--supervise-update")
            .spawn()?;
        self.directory.clear();
        Ok(())
    }

    pub fn start(
        mut self,
        networked: bool,
        hotkey: Option<(u32, u32)>,
        dark: bool,
    ) -> io::Result<()> {
        self.plan.networked = networked;
        self.plan.hotkey = hotkey;
        self.plan.dark = dark;
        self.plan.clipboard_sequence = Some(rookieclip_core::clipboard::sequence());
        fs::write(
            self.directory.join("plan.json"),
            serde_json::to_vec(&self.plan)?,
        )?;
        if crate::resident::attached() {
            crate::resident::submit_update(&self.directory)?;
        } else {
            background(self.directory.join(SUPERVISOR).as_os_str())
                .arg("--supervise-update")
                .spawn()?;
        }
        // The supervisor owns the backup from this point onward.
        self.directory.clear();
        Ok(())
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if !self.directory.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}

pub fn rejected(root: &Path, version: &str) -> bool {
    let directory = staging_dir(root);
    if fs::read_to_string(directory.join(FAILED_VERSION)).is_ok_and(|value| value.trim() == version)
    {
        return !archive_sharing_failure(root, &directory, version);
    }
    false
}

/// Older hosts marked every failed apply as a bad release. Only retire that
/// decision when the last attempt for this installation never reached the swap.
fn archive_sharing_failure(root: &Path, directory: &Path, version: &str) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    let latest = entries
        .flatten()
        .filter_map(|entry| {
            if !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let path = entry.path();
            let file = path.join("plan.json");
            let plan: Plan = serde_json::from_slice(&fs::read(&file).ok()?).ok()?;
            if plan.root != root || plan.version != version {
                return None;
            }
            Some((file.metadata().ok()?.modified().ok()?, path))
        })
        .max();
    let Some((_, attempt)) = latest else {
        return false;
    };
    if [READY, RELEASED, ACCEPTED, "rolled-back", "failed"]
        .iter()
        .any(|name| attempt.join(name).try_exists().unwrap_or(true))
    {
        return false;
    }
    let Ok(log) = fs::read_to_string(attempt.join("apply.log")) else {
        return false;
    };
    let Some((_, backup)) = log.split_once("Backing up current dir") else {
        return false;
    };
    let Some((_, failure)) = backup.split_once("code: 32,") else {
        return false;
    };
    if !failure.contains("Apply error")
        || log.contains("Replacing current dir")
        || log.contains("applied successfully")
    {
        return false;
    }
    let marker = directory.join(FAILED_VERSION);
    if !fs::read_to_string(&marker).is_ok_and(|value| value.trim() == version) {
        return false;
    }
    let archive = attempt.join("failed-version.sharing-violation");
    if archive.try_exists().unwrap_or(true) {
        return false;
    }
    fs::rename(marker, archive).is_ok()
}

pub(crate) fn migrate_rejection(legacy: &Path, desktop: &Path) -> io::Result<()> {
    let directory = staging_dir(legacy);
    let marker = directory.join(FAILED_VERSION);
    let version = match fs::read_to_string(&marker) {
        Ok(value) => value,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let version = version.trim();
    if !version.is_empty() && !archive_sharing_failure(legacy, &directory, version) {
        let target = staging_dir(desktop);
        fs::create_dir_all(&target)?;
        fs::write(target.join(FAILED_VERSION), version)?;
    }
    Ok(())
}

pub struct Probe(PathBuf);

impl Probe {
    pub fn from_env() -> Option<Self> {
        let directory = PathBuf::from(std::env::var_os(HANDOFF_ENV)?);
        let exe = std::env::current_exe().ok()?;
        let current = exe.parent()?;
        let root = current.parent()?;
        if current.file_name()? != OsStr::new("current") || directory.parent()? != staging_dir(root)
        {
            return None;
        }
        directory
            .join("plan.json")
            .is_file()
            .then_some(Self(directory))
    }

    pub fn exit_after_update(&self) -> bool {
        read_plan(&self.0).is_ok_and(|plan| plan.exit_after_update)
    }

    pub fn ready(&self) -> io::Result<()> {
        fs::write(self.0.join(READY), [])
    }

    /// A released hotkey request expires if the user changed foreground windows.
    pub fn released(&self) -> Option<bool> {
        let request: Option<Foreground> =
            serde_json::from_slice(&fs::read(self.0.join(RELEASED)).ok()?).ok()?;
        Some(request.is_some_and(|previous| previous == Foreground::current()))
    }

    pub fn accepted(&self) -> io::Result<()> {
        fs::write(self.0.join(ACCEPTED), [])
    }
}

pub fn supervise() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let directory = exe
        .parent()
        .ok_or_else(|| io::Error::other("missing update directory"))?;
    if exe.file_name() != Some(OsStr::new(SUPERVISOR)) {
        return Err(io::Error::other("invalid supervisor path"));
    }
    std::env::set_current_dir(directory)?;
    let plan = read_plan(directory)?;
    let mut hotkey = HotkeyWindow::new(plan.hotkey, plan.dark);
    let _lock = if plan.exit_after_update {
        wait_for_old_process(plan.old_pid, &mut hotkey)?;
        let lock = crate::resident::instance_lock(&staging_dir(&plan.root))?;
        let deadline = Instant::now() + START_TIMEOUT;
        while !crate::windows_layout::try_lock(&lock)? {
            if Instant::now() >= deadline {
                return Err(io::Error::other("resident still active, update deferred"));
            }
            thread::sleep(POLL_INTERVAL);
        }
        Some(lock)
    } else {
        None
    };
    if let Err(error) = run_plan(directory, &plan, &mut hotkey) {
        let _ = fs::write(directory.join("supervisor-error.txt"), error.to_string());
        return Err(error);
    }
    Ok(())
}

pub(crate) trait UpdateShell {
    fn poll(&mut self);
    fn release(&mut self) -> Option<Foreground>;
    fn configure_child(&self, _: &mut Command) {}
    fn spawned(&mut self, _: u32) {}
}

fn read_plan(directory: &Path) -> io::Result<Plan> {
    let plan: Plan = serde_json::from_slice(&fs::read(directory.join("plan.json"))?)?;
    if directory.parent() != Some(staging_dir(&plan.root).as_path()) || !safe_package(&plan.package)
    {
        return Err(io::Error::other("invalid update handoff plan"));
    }
    Ok(plan)
}

pub(crate) fn supervise_resident(
    directory: &Path,
    root: &Path,
    old_pid: u32,
    shell: &mut impl UpdateShell,
) -> io::Result<Child> {
    let plan = read_plan(directory)?;
    if plan.root != root || plan.old_pid != old_pid {
        return Err(io::Error::other(
            "update does not belong to the active desktop",
        ));
    }
    if plan.exit_after_update {
        return Err(io::Error::other("exit update requires its own supervisor"));
    }
    run_plan(directory, &plan, shell)?.ok_or_else(|| io::Error::other("desktop did not restart"))
}

fn run_plan(
    directory: &Path,
    plan: &Plan,
    shell: &mut impl UpdateShell,
) -> io::Result<Option<Child>> {
    let locator = auto_locate_app_manifest(LocationContext::FromSpecifiedRootDir(
        plan.root.clone(),
        None,
    ))
    .map_err(io::Error::other)?;
    let current = locator.get_current_bin_dir();
    let _capture = plan.clipboard_sequence.and_then(|baseline| {
        let path = std::env::var_os("ROOKIECLIP_DB_PATH")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA")
                    .map(|base| PathBuf::from(base).join("RookieClip/history.sqlite3"))
            })?;
        rookieclip_core::clipboard::UpdateCapture::start(path, baseline).ok()
    });
    let retry = staging_dir(&plan.root).join("retry-apply");
    let child = match apply_package(directory, &locator, plan, shell) {
        Ok(()) => match probe_candidate(directory, &locator, plan, shell) {
            Ok(child) => {
                let _ = fs::remove_file(&retry);
                child
            }
            Err(error) => {
                let _ = fs::write(directory.join("failure.txt"), format!("startup: {error}"));
                wait_for_old_process(plan.old_pid, shell)?;
                rollback(directory, &locator, &current, plan, shell, true)?
            }
        },
        Err(error) => {
            let locked = fs::read_to_string(directory.join("apply.log"))
                .is_ok_and(|log| log.contains("code: 32,") || log.contains("os error 32"));
            let reason = if locked {
                "apply (Windows error 32)"
            } else {
                "apply"
            };
            let _ = fs::write(directory.join("failure.txt"), format!("{reason}: {error}"));
            wait_for_old_process(plan.old_pid, shell)?;
            let _ = fs::write(&retry, &plan.version);
            let original = crate::windows_layout::locator(&plan.root).is_ok_and(|installed| {
                installed.get_manifest_version() == locator.get_manifest_version()
            }) && current.join("rookieclip-daemon.exe").is_file();
            if original {
                // The installer never replaced current. Renaming it again would
                // hit the same sharing violation and leave the tray orphaned.
                let child = restart_previous(&current, plan, shell)?;
                let _ = fs::write(directory.join("resumed"), []);
                child
            } else {
                rollback(directory, &locator, &current, plan, shell, false)?
            }
        }
    };
    let _ = fs::remove_dir_all(directory.join("previous"));
    let _ = fs::remove_file(directory.join("previous-updater.exe"));
    Ok(child)
}

fn apply_package(
    directory: &Path,
    locator: &VelopackLocator,
    plan: &Plan,
    shell: &mut impl UpdateShell,
) -> io::Result<()> {
    let root = locator.get_root_dir();
    let packages = locator.get_packages_dir();
    let mut installer = background(locator.get_update_path().as_os_str())
        .args(["apply", "--silent", "--norestart", "--waitPid"])
        .arg(plan.old_pid.to_string())
        .arg("--root")
        .arg(&root)
        .arg("--packageDir")
        .arg(&packages)
        .arg("--package")
        .arg(packages.join(&plan.package))
        .arg("--log")
        .arg(directory.join("apply.log"))
        .spawn()?;
    let status = wait_for(&mut installer, APPLY_TIMEOUT, shell)?;
    if !status.success() {
        return Err(io::Error::other(format!("Velopack exited with {status}")));
    }
    let installed = auto_locate_app_manifest(LocationContext::FromSpecifiedRootDir(root, None))
        .map_err(io::Error::other)?;
    if installed.get_manifest_version_full_string() != plan.version {
        return Err(io::Error::other(
            "Velopack did not switch to the expected version",
        ));
    }
    Ok(())
}

fn probe_candidate(
    directory: &Path,
    locator: &VelopackLocator,
    plan: &Plan,
    shell: &mut impl UpdateShell,
) -> io::Result<Option<Child>> {
    let mut command = daemon(locator.get_current_bin_dir().as_path(), plan.networked);
    command.env(HANDOFF_ENV, directory);
    shell.configure_child(&mut command);
    let mut candidate = command.spawn()?;
    shell.spawned(candidate.id());
    let deadline = Instant::now() + START_TIMEOUT;
    let mut released = false;
    loop {
        shell.poll();
        if let Some(status) = candidate.try_wait()? {
            if plan.exit_after_update
                && released
                && status.success()
                && directory.join(ACCEPTED).is_file()
            {
                return Ok(None);
            }
            return Err(io::Error::other(format!(
                "the upgraded daemon exited with {status}"
            )));
        }
        if !plan.exit_after_update && released && directory.join(ACCEPTED).is_file() {
            return Ok(Some(candidate));
        }
        if !released && directory.join(READY).is_file() {
            let request = shell.release();
            if let Err(error) = fs::write(directory.join(RELEASED), serde_json::to_vec(&request)?) {
                stop(&mut candidate)?;
                return Err(error);
            }
            released = true;
        }
        if Instant::now() >= deadline {
            stop(&mut candidate)?;
            return Err(io::Error::other("the upgraded daemon did not become ready"));
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn rollback(
    directory: &Path,
    locator: &VelopackLocator,
    current: &Path,
    plan: &Plan,
    shell: &mut impl UpdateShell,
    startup_failed: bool,
) -> io::Result<Option<Child>> {
    let failed = directory.join("failed");
    let moved = current.exists();
    if moved {
        crate::windows_layout::retry_locked(|| fs::rename(current, &failed))?;
    }
    if let Err(error) =
        crate::windows_layout::retry_locked(|| fs::rename(directory.join("previous"), current))
    {
        if moved {
            let _ = fs::rename(&failed, current);
        }
        return Err(error);
    }
    // The previous binaries are usable even if a third-party lock delays replacing the updater.
    let _ = fs::copy(
        directory.join("previous-updater.exe"),
        locator.get_update_path(),
    );
    if startup_failed {
        let rejected = staging_dir(&locator.get_root_dir()).join(FAILED_VERSION);
        fs::write(rejected, &plan.version)?;
    }
    let child = restart_previous(current, plan, shell)?;
    let _ = fs::remove_dir_all(failed);
    let _ = fs::write(directory.join("rolled-back"), []);
    Ok(child)
}

fn restart_previous(
    current: &Path,
    plan: &Plan,
    shell: &mut impl UpdateShell,
) -> io::Result<Option<Child>> {
    let _ = shell.release();
    if plan.exit_after_update {
        return Ok(None);
    }
    let mut command = daemon(current, plan.networked);
    shell.configure_child(&mut command);
    let child = command.spawn()?;
    shell.spawned(child.id());
    Ok(Some(child))
}

pub fn retry_delay(root: &Path) -> Option<Duration> {
    let elapsed = staging_dir(root)
        .join("retry-apply")
        .metadata()
        .ok()?
        .modified()
        .ok()?
        .elapsed()
        .unwrap_or_default();
    Some(Duration::from_secs(300).saturating_sub(elapsed)).filter(|wait| !wait.is_zero())
}

fn wait_for(
    child: &mut Child,
    timeout: Duration,
    shell: &mut impl UpdateShell,
) -> io::Result<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        shell.poll();
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            stop(child)?;
            return Err(io::Error::other("the updater did not finish"));
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn wait_for_old_process(pid: u32, shell: &mut impl UpdateShell) -> io::Result<()> {
    let process = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(process) => process,
        Err(error) if error.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(()),
        Err(error) => return Err(io::Error::other(error)),
    };
    let deadline = Instant::now() + START_TIMEOUT;
    let result = loop {
        shell.poll();
        match unsafe { WaitForSingleObject(process, POLL_INTERVAL.as_millis() as u32) } {
            WAIT_OBJECT_0 => break Ok(()),
            WAIT_TIMEOUT if Instant::now() < deadline => {}
            WAIT_TIMEOUT => break Err(io::Error::other("the previous daemon is still running")),
            _ => break Err(io::Error::last_os_error()),
        }
    };
    let _ = unsafe { CloseHandle(process) };
    result
}

pub(crate) fn wait_for_migration_parent(pid: u32) -> io::Result<()> {
    let process = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(process) => process,
        Err(error) if error.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(()),
        Err(error) => return Err(io::Error::other(error)),
    };
    let result = match unsafe { WaitForSingleObject(process, 20_000) } {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT => Err(io::Error::other("the previous desktop is still running")),
        _ => Err(io::Error::last_os_error()),
    };
    let _ = unsafe { CloseHandle(process) };
    result
}

fn stop(child: &mut Child) -> io::Result<()> {
    if child.try_wait()?.is_none() {
        child.kill()?;
    }
    child.wait()?;
    Ok(())
}

pub(crate) fn daemon(current: &Path, networked: bool) -> Command {
    let mut command = background(current.join("rookieclip-daemon.exe").as_os_str());
    if let Some(root) = current.parent() {
        command.current_dir(root);
    }
    command.arg("--panel").env_remove(HANDOFF_ENV);
    if networked {
        command.arg("--sync");
    }
    command
}

pub(crate) fn background(exe: &OsStr) -> Command {
    let mut command = Command::new(exe);
    // A resident or updater holding the desktop as its working directory can
    // block Velopack from renaming it, even if its executable lives elsewhere.
    if let Some(directory) = Path::new(exe).parent().filter(|path| path.is_absolute()) {
        command.current_dir(directory);
    }
    command
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

pub(crate) fn staging_dir(root: &Path) -> PathBuf {
    // Velopack stops every running executable under the install root.
    let name = root.file_name().unwrap_or_default();
    let base = if name == OsStr::new(HANDOFF) {
        ".rookieclip-updates"
    } else {
        HANDOFF
    };
    root.with_file_name(base).join(name)
}

fn remove_completed_attempts(work: &Path) {
    let Ok(entries) = fs::read_dir(work) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        let expired = [ACCEPTED, "rolled-back", "resumed"].iter().any(|name| {
            path.join(name)
                .metadata()
                .and_then(|file| file.modified())
                .is_ok_and(|time| {
                    time.elapsed()
                        .is_ok_and(|age| age >= Duration::from_secs(86_400))
                })
        });
        if expired {
            let _ = fs::remove_dir_all(path);
        }
    }
}

fn safe_package(name: &str) -> bool {
    name.ends_with(".nupkg")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

pub(crate) fn copy_program(source: &Path, destination: &Path) -> io::Result<()> {
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        let path = destination.join(entry.file_name());
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(io::Error::other(
                "unexpected Windows reparse point in program directory",
            ));
        }
        if metadata.is_dir() {
            copy_program(&entry.path(), &path)?;
        } else {
            fs::copy(entry.path(), path)?;
        }
    }
    Ok(())
}

struct HotkeyWindow {
    key: Option<(u32, u32)>,
    registered: bool,
    foreground: Foreground,
    hint: Option<Hint>,
    dark: bool,
}

#[derive(Clone, Copy, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Foreground {
    handle: usize,
    thread: u32,
    process: u32,
}

impl Foreground {
    pub(crate) fn capture() -> Option<Self> {
        let foreground = Self::current();
        (foreground.thread != 0).then_some(foreground)
    }

    pub(crate) fn current() -> Self {
        let handle = unsafe { GetForegroundWindow() };
        let mut process = 0;
        let thread = unsafe { GetWindowThreadProcessId(handle, Some(&mut process)) };
        Self {
            handle: handle.0 as usize,
            thread,
            process,
        }
    }
}

impl HotkeyWindow {
    fn new(key: Option<(u32, u32)>, dark: bool) -> Self {
        Self {
            key,
            registered: false,
            foreground: Foreground::default(),
            hint: None,
            dark,
        }
    }
}

impl UpdateShell for HotkeyWindow {
    fn poll(&mut self) {
        const ID: i32 = 1;
        let mut message = MSG::default();
        unsafe {
            // Create a queue before registering a thread hotkey.
            let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
            if !self.registered {
                if let Some((mods, key)) = self.key {
                    self.registered =
                        RegisterHotKey(None, ID, HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT, key)
                            .is_ok();
                }
            }
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if message.message == WM_HOTKEY && message.wParam == WPARAM(ID as usize) {
                    self.foreground = Foreground::current();
                    if self.hint.is_none() {
                        self.hint = Hint::show(self.dark);
                    }
                } else {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
    }

    fn release(&mut self) -> Option<Foreground> {
        if self.registered {
            let _ = unsafe { UnregisterHotKey(None, 1) };
            self.registered = false;
        }
        self.key = None;
        self.hint = None;
        (self.foreground.thread != 0).then_some(self.foreground)
    }
}

impl Drop for HotkeyWindow {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    #[test]
    fn only_pre_switch_sharing_violations_can_be_retried() -> io::Result<()> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("rookieclip-rejection-{nonce}"));
        let root = base.join("install");
        let desktop = root.join("desktop");
        let work = staging_dir(&root);
        let attempt = work.join("123-456");
        fs::create_dir_all(&attempt)?;
        let version = "0.1.0-beta.10";
        let plan = Plan {
            root: root.clone(),
            package: "test-full.nupkg".into(),
            version: version.into(),
            old_pid: 123,
            networked: false,
            hotkey: None,
            dark: false,
            clipboard_sequence: None,
            exit_after_update: false,
        };
        fs::write(attempt.join("plan.json"), serde_json::to_vec(&plan)?)?;
        fs::write(work.join(FAILED_VERSION), version)?;
        let log = "Backing up current dir\nOs { code: 32, kind: Uncategorized }\nApply error";
        fs::write(attempt.join("apply.log"), log)?;
        fs::write(attempt.join("rolled-back"), [])?;
        assert!(rejected(&root, version));
        assert!(!rejected(&root, "0.1.0-beta.11"));
        fs::remove_file(attempt.join("rolled-back"))?;
        migrate_rejection(&root, &desktop)?;
        assert!(!rejected(&root, version));
        assert!(!rejected(&desktop, version));
        assert_eq!(
            fs::read_to_string(attempt.join("failed-version.sharing-violation"))?,
            version
        );
        assert_eq!(fs::read_to_string(attempt.join("apply.log"))?, log);
        fs::remove_dir_all(base)
    }
}
