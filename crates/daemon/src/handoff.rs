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

    pub fn start(
        mut self,
        networked: bool,
        hotkey: Option<(u32, u32)>,
        dark: bool,
    ) -> io::Result<()> {
        self.plan.networked = networked;
        self.plan.hotkey = hotkey;
        self.plan.dark = dark;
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
    fs::read_to_string(staging_dir(root).join(FAILED_VERSION)).is_ok_and(|value| value == version)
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
    let plan = read_plan(directory)?;
    let mut hotkey = HotkeyWindow::new(plan.hotkey, plan.dark);
    run_plan(directory, &plan, &mut hotkey)?;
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
    run_plan(directory, &plan, shell)
}

fn run_plan(directory: &Path, plan: &Plan, shell: &mut impl UpdateShell) -> io::Result<Child> {
    let locator = auto_locate_app_manifest(LocationContext::FromSpecifiedRootDir(
        plan.root.clone(),
        None,
    ))
    .map_err(io::Error::other)?;
    let current = locator.get_current_bin_dir();
    let child = match apply_and_probe(directory, &locator, plan, shell) {
        Ok(child) => child,
        Err(error) => {
            let _ = fs::write(directory.join("failure.txt"), error.to_string());
            wait_for_old_process(plan.old_pid, shell)?;
            rollback(directory, &locator, &current, plan, shell)?
        }
    };
    let _ = fs::remove_dir_all(directory.join("previous"));
    let _ = fs::remove_file(directory.join("previous-updater.exe"));
    Ok(child)
}

fn apply_and_probe(
    directory: &Path,
    locator: &VelopackLocator,
    plan: &Plan,
    shell: &mut impl UpdateShell,
) -> io::Result<Child> {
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
            return Err(io::Error::other(format!(
                "the upgraded daemon exited with {status}"
            )));
        }
        if released && directory.join(ACCEPTED).is_file() {
            return Ok(candidate);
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
) -> io::Result<Child> {
    let rejected = staging_dir(&locator.get_root_dir()).join(FAILED_VERSION);
    let _ = fs::write(rejected, &plan.version);
    let failed = directory.join("failed");
    let moved = current.exists();
    if moved {
        fs::rename(current, &failed)?;
    }
    if let Err(error) = fs::rename(directory.join("previous"), current) {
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
    let _ = shell.release();
    let mut command = daemon(current, plan.networked);
    shell.configure_child(&mut command);
    let child = command.spawn()?;
    shell.spawned(child.id());
    let _ = fs::remove_dir_all(failed);
    fs::write(directory.join("rolled-back"), [])?;
    Ok(child)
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

fn stop(child: &mut Child) -> io::Result<()> {
    if child.try_wait()?.is_none() {
        child.kill()?;
    }
    child.wait()?;
    Ok(())
}

pub(crate) fn daemon(current: &Path, networked: bool) -> Command {
    let mut command = background(current.join("rookieclip-daemon.exe").as_os_str());
    command.arg("--panel").env_remove(HANDOFF_ENV);
    if networked {
        command.arg("--sync");
    }
    command
}

pub(crate) fn background(exe: &OsStr) -> Command {
    let mut command = Command::new(exe);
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
        let expired = [ACCEPTED, "rolled-back"].iter().any(|name| {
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

fn copy_program(source: &Path, destination: &Path) -> io::Result<()> {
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
