#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::io;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, ExitCode, Stdio};
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Threading::CREATE_NO_WINDOW;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--supervise-update")) {
        return if rookieclip_daemon::handoff::supervise().is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    // Velopack calls this executable during install and update hooks.
    velopack::VelopackApp::build()
        .set_auto_apply_on_startup(false)
        .run();

    let launched = (|| -> io::Result<()> {
        let current = std::env::current_exe()?;
        let directory = current
            .parent()
            .ok_or_else(|| io::Error::other("找不到程序目录"))?;
        let mut args = std::env::args_os().skip(1);
        let first = args.next();
        let hidden = first.as_deref() == Some(std::ffi::OsStr::new("--panel"));
        Command::new(directory.join("rookieclip-daemon.exe"))
            .arg(if hidden { "--panel" } else { "--popup" })
            .args(
                first
                    .into_iter()
                    .chain(args)
                    .filter(|arg| arg == "--sync")
                    .take(1),
            )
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
