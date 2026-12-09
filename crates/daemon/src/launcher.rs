#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::io;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, ExitCode, Stdio};
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Threading::CREATE_NO_WINDOW;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

    // Velopack calls this executable during install and update hooks.
    velopack::VelopackApp::build()
        .set_auto_apply_on_startup(false)
        .run();

    let launched = (|| -> io::Result<()> {
        let current = std::env::current_exe()?;
        let directory = current
            .parent()
            .ok_or_else(|| io::Error::other("找不到程序目录"))?;
        Command::new(directory.join("rookieclip-daemon.exe"))
            .arg("--popup")
            .args(std::env::args_os().skip(1).filter(|arg| arg == "--sync"))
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
