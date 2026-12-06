//! Headless Windows clipboard capture and history commands.

use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use rookieclip_core::config::Settings;
use rookieclip_core::discovery::tailscale;
use rookieclip_core::storage::History;

#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod sync;

#[cfg(windows)]
enum CaptureEvent {
    Local(rookieclip_core::clipboard::Capture),
    Remote {
        payload: rookieclip_core::transport::ClipboardPayload,
        epoch: u64,
        sequence: u32,
    },
}

#[cfg(windows)]
struct RemoteWrite {
    content: rookieclip_core::model::ClipboardContent,
    epoch: u64,
    sequence: u32,
    due: std::time::Instant,
}

#[cfg(windows)]
enum Writeback {
    History(i64),
    Remote(RemoteWrite),
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(io::stderr)
        .init();

    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("rookieclip: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    let option = command.as_ref().and_then(|arg| arg.to_str());
    match (option, args.next(), args.next()) {
        (None, None, None) if command.is_none() => capture(false)?,
        (Some("--sync"), None, None) => capture(true)?,
        #[cfg(windows)]
        (Some("--ui" | "--panel"), mode, None)
            if mode.is_none() || mode.as_deref() == Some(std::ffi::OsStr::new("--sync")) =>
        {
            desktop::run(history_path()?, mode.is_some(), option == Some("--ui"))?;
        }
        #[cfg(windows)]
        (Some("--devices"), None, None) => sync::devices()?,
        #[cfg(windows)]
        (Some("--pair-host" | "--pair-join"), Some(address), None) => {
            let address = address
                .to_str()
                .ok_or_else(|| io::Error::other("expected a Tailscale IPv4 address"))?;
            sync::pair(&history_path()?, address, option == Some("--pair-host"))?;
        }
        (Some("--history"), None, None) => print_history(None)?,
        (Some("--entries"), None, None) => print_json_lines(History::recent_entries(
            &history_path()?,
            Settings::default().max_history_entries,
        )?)?,
        (Some("--search"), Some(keyword), None) => {
            let keyword = keyword
                .to_str()
                .ok_or_else(|| io::Error::other("search keyword must be Unicode"))?;
            print_history(Some(keyword))?;
        }
        (Some("--diagnose"), None, None) => diagnose(),
        (Some("--help" | "-h"), None, None) => {
            println!("Usage: rookieclip-daemon [--history | --entries | --search <keyword> | --diagnose]");
            println!("Tailscale: --devices, --pair-host <IPv4>, --pair-join <IPv4>, --sync");
            println!("Windows history: --ui [--sync], or --panel [--sync] to start hidden. Set ROOKIECLIP_HOTKEY to change Alt+V.");
            println!(
                "While capturing, enter pause, resume, or writeback <id> in the daemon terminal."
            );
        }
        _ => return Err(io::Error::other("invalid arguments; see --help").into()),
    }
    Ok(())
}

fn history_path() -> io::Result<PathBuf> {
    if let Some(path) = env::var_os("ROOKIECLIP_DB_PATH").filter(|value| !value.is_empty()) {
        return Ok(path.into());
    }
    let app_data = env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::other("LOCALAPPDATA is unavailable; set ROOKIECLIP_DB_PATH"))?;
    Ok(PathBuf::from(app_data)
        .join("RookieClip")
        .join("history.sqlite3"))
}

fn print_history(keyword: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let path = history_path()?;
    let limit = Settings::default().max_history_entries;
    let history = match keyword {
        Some(word) => History::search_text(&path, word, limit)?,
        None => History::recent_text(&path, limit)?,
    };
    print_json_lines(history)
}

fn print_json_lines<T: serde::Serialize>(
    entries: Vec<T>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    for entry in entries {
        serde_json::to_writer(&mut stdout, &entry)?;
        writeln!(stdout)?;
    }
    stdout.flush()?;
    Ok(())
}

#[cfg(windows)]
fn capture(networked: bool) -> rookieclip_core::Result<()> {
    use std::collections::VecDeque;
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use rookieclip_core::clipboard;
    use rookieclip_core::transport::{ClipboardPayload, MAX_TEXT_BYTES};

    let path = history_path()?;
    let settings = Settings::default();
    let mut history = History::open(&path)?;
    let source = history.local_source()?;
    prune_history(&mut history, &settings);
    let control = Arc::new(clipboard::CaptureControl::default());
    let (output, captures) = mpsc::sync_channel(16);
    let outbound = if networked {
        Some(sync::start(
            &history,
            &path,
            Arc::clone(&control),
            output.clone(),
        )?)
    } else {
        None
    };
    let command_control = Arc::clone(&control);
    let (writebacks, requests) = mpsc::sync_channel(8);
    let writeback_control = Arc::clone(&control);
    thread::Builder::new()
        .name("clipboard-writeback".into())
        .spawn(move || write_history_entries(&path, requests, &source, &writeback_control))?;
    let command_writebacks = writebacks.clone();
    thread::Builder::new()
        .name("clipboard-commands".into())
        .spawn(move || commands(&command_control, command_writebacks))?;
    let reader_control = Arc::clone(&control);
    let reader = thread::Builder::new()
        .name("clipboard-reader".into())
        .spawn(move || clipboard::watch(output, &reader_control, &source, CaptureEvent::Local))?;

    // In the headless host, the main thread owns all database writes.
    let mut last_local_copy = None;
    let mut last_cleanup = Instant::now();
    let mut recent_remote: VecDeque<([u8; 32], Instant)> = VecDeque::new();
    while !reader.is_finished() {
        match captures.recv_timeout(Duration::from_secs(1)) {
            Ok(CaptureEvent::Local(capture)) if control.accepts(&capture) => {
                last_local_copy = Some(Instant::now());
                if capture.content.files.is_none() {
                    match history.insert_content(&capture.content) {
                        Ok(()) => tracing::info!(
                            image = capture.content.image.is_some(),
                            html = capture.content.html.is_some(),
                            "saved clipboard entry"
                        ),
                        Err(err) => tracing::warn!(error = %err, "could not save clipboard entry"),
                    }
                }
                if let Some(sender) = &outbound {
                    if capture.content.files.is_some()
                        || capture.content.image.is_some()
                        || (capture.content.html.is_none()
                            && capture.content.text.len() <= MAX_TEXT_BYTES)
                    {
                        recent_remote
                            .retain(|(_, received)| received.elapsed() < Duration::from_secs(5));
                        let hash = capture.content.hash();
                        if recent_remote.iter().any(|(received, _)| *received == hash) {
                            tracing::debug!("suppressed recently received clipboard content");
                        } else {
                            let payload = match (capture.content.files, capture.content.image) {
                                (Some(files), _) => ClipboardPayload::Files(files),
                                (None, Some(image)) => ClipboardPayload::Image(image),
                                (None, None) => ClipboardPayload::Text(capture.content.text),
                            };
                            if sender.try_send(payload).is_err() {
                                tracing::warn!("Tailscale send queue is unavailable");
                            }
                        }
                    }
                }
            }
            Ok(CaptureEvent::Remote {
                payload,
                epoch,
                sequence,
            }) if control.is_current(epoch) => {
                let kind = payload.kind();
                let content = payload.into_content();
                if content.files.is_none() {
                    if let Err(err) = history.insert_content(&content) {
                        tracing::warn!(error = %err, kind, "could not save received clipboard content");
                        continue;
                    }
                }
                if recent_remote.len() == 64 {
                    recent_remote.pop_front();
                }
                recent_remote.push_back((content.hash(), Instant::now()));
                tracing::info!(kind, "received clipboard content");
                let due =
                    last_local_copy.map_or_else(Instant::now, |last| last + Duration::from_secs(3));
                if writebacks
                    .try_send(Writeback::Remote(RemoteWrite {
                        content,
                        epoch,
                        sequence,
                        due,
                    }))
                    .is_err()
                {
                    tracing::warn!(
                        "received clipboard content retained locally; writeback queue is unavailable"
                    );
                }
            }
            Ok(_) => continue,
            Err(mpsc::RecvTimeoutError::Timeout)
                if last_cleanup.elapsed() < Duration::from_secs(60) =>
            {
                continue
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        prune_history(&mut history, &settings);
        last_cleanup = Instant::now();
    }
    reader
        .join()
        .map_err(|_| io::Error::other("clipboard reader panicked"))?
}

#[cfg(windows)]
fn commands(
    control: &rookieclip_core::clipboard::CaptureControl,
    writebacks: std::sync::mpsc::SyncSender<Writeback>,
) {
    use std::sync::mpsc::TrySendError;

    for line in io::stdin().lines() {
        let Ok(line) = line else { break };
        let mut words = line.split_whitespace();
        match (words.next(), words.next(), words.next()) {
            (Some("pause"), None, None) => {
                control.pause();
                tracing::info!("clipboard capture paused");
            }
            (Some("resume"), None, None) => {
                control.resume();
                tracing::info!("clipboard capture resumed");
            }
            (Some("writeback"), Some(id), None) => {
                let Ok(id) = id.parse::<i64>() else {
                    tracing::warn!("expected a history id from --entries");
                    continue;
                };
                match writebacks.try_send(Writeback::History(id)) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        tracing::warn!("clipboard writeback queue is full")
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        tracing::warn!("clipboard writeback worker has stopped")
                    }
                }
            }
            (None, _, _) => {}
            _ => tracing::warn!("expected pause, resume, or writeback <id>"),
        }
    }
}

#[cfg(windows)]
fn write_history_entries(
    path: &std::path::Path,
    requests: std::sync::mpsc::Receiver<Writeback>,
    source: &[u8; 32],
    control: &rookieclip_core::clipboard::CaptureControl,
) {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Instant;

    use rookieclip_core::clipboard;

    let mut sequence = 0u64;
    let mut pending: Option<RemoteWrite> = None;
    loop {
        let request = if let Some(remote) = &pending {
            match requests.recv_timeout(remote.due.saturating_duration_since(Instant::now())) {
                Ok(request) => request,
                Err(RecvTimeoutError::Timeout) => {
                    let remote = pending.take().expect("remote write is pending");
                    sequence = sequence.wrapping_add(1);
                    match clipboard::apply_remote(
                        &remote.content,
                        source,
                        sequence,
                        control,
                        remote.epoch,
                        remote.sequence,
                    ) {
                        Ok(true) => tracing::info!("applied received clipboard content"),
                        Ok(false) => tracing::info!("kept received clipboard content in history"),
                        Err(err) => {
                            tracing::warn!(error = %err, "could not apply received clipboard content")
                        }
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            let Ok(request) = requests.recv() else { break };
            request
        };
        let id = match request {
            Writeback::Remote(remote) => {
                pending = Some(remote);
                continue;
            }
            Writeback::History(id) => id,
        };
        match History::entry(path, id) {
            Ok(Some(entry)) => {
                sequence = sequence.wrapping_add(1);
                match clipboard::writeback(&entry.content, source, sequence) {
                    Ok(()) => tracing::info!(id, "wrote history entry to clipboard"),
                    Err(err) => tracing::warn!(error = %err, "could not write clipboard"),
                }
            }
            Ok(None) => tracing::warn!(id, "history entry was not found"),
            Err(err) => tracing::warn!(error = %err, "could not read history entry"),
        }
    }
}

#[cfg(windows)]
fn prune_history(history: &mut History, settings: &Settings) {
    if let Err(err) = history.prune(settings) {
        tracing::warn!(error = %err, "could not prune clipboard history");
    }
}

#[cfg(not(windows))]
fn capture(_: bool) -> rookieclip_core::Result<()> {
    Err(io::Error::other("clipboard capture requires Windows").into())
}

fn diagnose() {
    let settings = Settings::default();

    tracing::info!(
        "rookieclip diagnostics (port={}, history_entries={}, max_image_bytes={})",
        settings.listen_port,
        settings.max_history_entries,
        settings.max_image_bytes
    );

    match tailscale::read_status() {
        Ok(status) => {
            let peers = status.online_peers();
            tracing::info!("tailscale online peers: {}", peers.len());

            for peer in &peers {
                tracing::info!("peer reachable: {} ({})", peer.host_name, peer.ipv4);
            }
        }
        Err(err) => {
            tracing::warn!("tailscale unavailable, manual routes only: {err}");
        }
    }
}
