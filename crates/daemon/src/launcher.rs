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

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    use std::io;
    use std::process::{Command, ExitCode};

    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--version")
    {
        println!("RookieClip {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let launched = (|| -> io::Result<()> {
        let current = std::env::current_exe()?;
        let directory = current
            .parent()
            .ok_or_else(|| io::Error::other("could not find the application bundle"))?;
        let status = Command::new("/usr/bin/open")
            .args(["-b", "com.apple.Terminal"])
            .arg(directory.join("rookieclip-daemon"))
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "Terminal could not open RookieClip ({status})"
            )));
        }
        Ok(())
    })();
    if let Err(error) = launched {
        eprintln!("RookieClip: {error}");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!("RookieClip's launcher requires Windows or macOS.");
}
