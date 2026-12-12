#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::io;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, ExitCode, Stdio};
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Threading::CREATE_NO_WINDOW;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    if first.as_deref() == Some(std::ffi::OsStr::new("--migrate-layout")) {
        let (Some(root), Some(parent), Some(mode)) = (args.next(), args.next(), args.next()) else {
            return ExitCode::FAILURE;
        };
        let Some(parent) = parent.to_str().and_then(|value| value.parse().ok()) else {
            return ExitCode::FAILURE;
        };
        return match rookieclip_daemon::resident::migrate_layout(
            root.into(),
            parent,
            mode,
            args.any(|arg| arg == "--sync"),
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("--resident")) {
        let (Some(root), Some(mode)) = (args.next(), args.next()) else {
            return ExitCode::FAILURE;
        };
        return match rookieclip_daemon::resident::run(
            root.into(),
            mode,
            args.any(|arg| arg == "--sync"),
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("--supervise-update")) {
        return if rookieclip_daemon::handoff::supervise().is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    // Velopack calls this executable during install and update hooks.
    velopack::VelopackApp::build()
        .set_auto_apply_on_startup(false)
        .on_before_uninstall_fast_callback(|_| rookieclip_daemon::resident::stop_before_uninstall())
        .run();

    let launched = (|| -> io::Result<()> {
        let current = std::env::current_exe()?;
        let directory = current
            .parent()
            .ok_or_else(|| io::Error::other("找不到程序目录"))?;
        let mode = match first.as_ref().and_then(|arg| arg.to_str()) {
            Some("--panel") => "--panel",
            Some("--ui") => "--ui",
            _ => "--popup",
        };
        let networked = first.into_iter().chain(args).any(|arg| arg == "--sync");
        if rookieclip_daemon::resident::start_if_installed(mode, networked)? {
            return Ok(());
        }
        let mut child = Command::new(directory.join("rookieclip-daemon.exe"));
        child.arg(mode);
        if networked {
            child.arg("--sync");
        }
        child
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    })();
    if let Err(error) = launched {
        let text: Vec<u16> = format!("无法打开 RookieClip。请完整解压便携包后重试。\r\n{error}")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        unsafe {
            MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                w!("RookieClip"),
                MB_ICONERROR | MB_OK,
            )
        };
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Use rookieclip-daemon to launch RookieClip on this platform.");
}
