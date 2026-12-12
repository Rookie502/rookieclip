#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    match rookieclip_core::transport::identity_host::serve() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("RookieClip Identity Host: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {}
