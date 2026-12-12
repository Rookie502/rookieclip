//! Clipboard capture, history commands, and the Slint desktop entry point.

use std::env;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use rookieclip_core::config::Settings;
use rookieclip_core::discovery::tailscale;
use rookieclip_core::storage::History;

#[cfg(any(windows, target_os = "macos"))]
mod desktop;
#[cfg(any(windows, target_os = "macos"))]
mod sync;
#[cfg(any(windows, target_os = "macos", test))]
mod update_activity;
#[cfg(windows)]
mod updates;

#[cfg(any(windows, target_os = "macos"))]
enum CaptureEvent {
    Local(
        rookieclip_core::clipboard::Capture,
        Option<update_activity::Operation>,
    ),
    Remote {
        payload: rookieclip_core::transport::ClipboardPayload,
        epoch: u64,
        sequence: u32,
        sync_active: std::sync::Arc<std::sync::atomic::AtomicBool>,
        node_id: String,
        activity: std::sync::Arc<update_activity::Operation>,
    },
}

#[cfg(any(windows, target_os = "macos"))]
use rookieclip_core::config::Preferences;
#[cfg(any(windows, target_os = "macos"))]
use std::sync::{LockResult, Mutex, RwLock, RwLockReadGuard};

#[cfg(any(windows, target_os = "macos"))]
type SharedPreferences = std::sync::Arc<PreferenceState>;

#[cfg(any(windows, target_os = "macos"))]
struct PreferenceState {
    current: RwLock<Preferences>,
    updates: Mutex<()>,
}

#[cfg(any(windows, target_os = "macos"))]
impl PreferenceState {
    fn new(preferences: Preferences) -> Self {
        Self {
            current: RwLock::new(preferences),
            updates: Mutex::new(()),
        }
    }

    fn read(&self) -> LockResult<RwLockReadGuard<'_, Preferences>> {
        self.current.read()
    }

    /// Serialize persisted edits while capture and the UI keep reading the
    /// last committed value during disk operations.
    fn update(
        &self,
        persist: impl FnOnce(Preferences) -> rookieclip_core::Result<Preferences>,
    ) -> rookieclip_core::Result<Preferences> {
        let _update = self.updates.lock().unwrap();
        let current = self.read().unwrap().clone();
        let updated = persist(current)?;
        *self.current.write().unwrap() = updated.clone();
        Ok(updated)
    }
}

#[cfg(any(windows, target_os = "macos"))]
struct RemoteWrite {
    content: rookieclip_core::model::ClipboardContent,
    epoch: u64,
    sequence: u32,
    due: std::time::Instant,
    sync_active: std::sync::Arc<std::sync::atomic::AtomicBool>,
    _activity: std::sync::Arc<update_activity::Operation>,
}

#[cfg(any(windows, target_os = "macos"))]
enum Writeback {
    History(i64),
    Remote(RemoteWrite),
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(io::stderr().is_terminal())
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
        #[cfg(target_os = "macos")]
        (None, None, None) if command.is_none() && launched_as_app() => {
            let path = history_path()?;
            let resumed = desktop::macos_updates::relaunch_in_background();
            let launch = if resumed.is_some() || History::preferences(&path)?.start_hidden {
                desktop::Launch::Hidden
            } else {
                desktop::Launch::Quick
            };
            desktop::run(path, resumed.unwrap_or(false), launch)?;
        }
        (None, None, None) if command.is_none() => capture(false)?,
        (Some("--sync"), None, None) => capture(true)?,
        #[cfg(target_os = "macos")]
        (Some("--authorize-sync-identity"), None, None) => {
            rookieclip_core::transport::authorize_identity(&History::open(&history_path()?)?)?;
        }
        #[cfg(target_os = "macos")]
        (Some("--check-sync-identity"), None, None) => {
            rookieclip_core::transport::check_hosted_identity(&History::open(&history_path()?)?)?;
            println!("RookieClip Identity Host can use the existing TLS identity.");
        }
        #[cfg(any(windows, target_os = "macos"))]
        (Some("--ui" | "--panel" | "--popup"), mode, None)
            if mode.is_none() || mode.as_deref() == Some(std::ffi::OsStr::new("--sync")) =>
        {
            let launch = match option {
                Some("--ui") => desktop::Launch::History,
                Some("--popup") => desktop::Launch::Quick,
                _ => desktop::Launch::Hidden,
            };
            desktop::run(history_path()?, mode.is_some(), launch)?;
        }
        #[cfg(any(windows, target_os = "macos"))]
        (Some("--devices"), None, None) => sync::devices()?,
        #[cfg(any(windows, target_os = "macos"))]
        (Some("--pair-host" | "--pair-join"), Some(address), None) => {
            let address = address
                .to_str()
                .ok_or_else(|| io::Error::other("expected a Tailscale IPv4 address"))?;
            sync::pair(&history_path()?, address, option == Some("--pair-host"))?;
        }
        (Some("--history"), None, None) => print_history(None)?,
        (Some("--entries"), None, None) => {
            let path = history_path()?;
            print_json_lines(History::recent_entries(
                &path,
                History::preferences(&path)?.history_entries,
            )?)?;
        }
        (Some("--search"), Some(keyword), None) => {
            let keyword = keyword
                .to_str()
                .ok_or_else(|| io::Error::other("search keyword must be Unicode"))?;
            print_history(Some(keyword))?;
        }
        (Some("--diagnose"), None, None) => diagnose()?,
        (Some("--version" | "-V"), None, None) => {
            println!("rookieclip-daemon {}", env!("CARGO_PKG_VERSION"));
        }
        (Some("--help" | "-h"), None, None) => {
            println!("Usage: rookieclip-daemon [--history | --entries | --search <keyword> | --diagnose | --version]");
            println!("Tailscale: --devices, --pair-host <IPv4>, --pair-join <IPv4>, --sync");
            #[cfg(target_os = "macos")]
            println!("macOS installed app: --authorize-sync-identity | --check-sync-identity");
            #[cfg(any(windows, target_os = "macos"))]
            println!("Desktop: --popup [--sync] opens the quick panel, --ui [--sync] opens history, --panel [--sync] starts in the tray or menu bar.");
            println!(
                "While capturing, enter pause, resume, or writeback <id> in the daemon terminal."
            );
        }
        _ => return Err(io::Error::other("invalid arguments; see --help").into()),
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn launched_as_app() -> bool {
    env::current_exe()
        .ok()
        .and_then(|executable| {
            executable
                .parent()
                .filter(|directory| directory.ends_with("Contents/MacOS"))
                .and_then(std::path::Path::parent)
                .map(|contents| contents.join("Info.plist").is_file())
        })
        .unwrap_or(false)
}

fn history_path() -> io::Result<PathBuf> {
    if let Some(path) = env::var_os("ROOKIECLIP_DB_PATH").filter(|value| !value.is_empty()) {
        return Ok(path.into());
    }
    #[cfg(target_os = "macos")]
    let (base, directory) = ("HOME", "Library/Application Support/RookieClip");
    #[cfg(not(target_os = "macos"))]
    let (base, directory) = ("LOCALAPPDATA", "RookieClip");
    let app_data = env::var_os(base)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            io::Error::other(format!("{base} is unavailable; set ROOKIECLIP_DB_PATH"))
        })?;
    Ok(PathBuf::from(app_data)
        .join(directory)
        .join("history.sqlite3"))
}

fn print_history(keyword: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let path = history_path()?;
    let limit = History::preferences(&path)?.history_entries;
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

#[cfg(any(windows, target_os = "macos"))]
fn capture(networked: bool) -> rookieclip_core::Result<()> {
    let path = history_path()?;
    let preferences = std::sync::Arc::new(PreferenceState::new(History::preferences(&path)?));
    capture_session(path, networked, preferences, None, Default::default(), None)
}

#[cfg(any(windows, target_os = "macos"))]
fn capture_session(
    path: PathBuf,
    networked: bool,
    preferences: SharedPreferences,
    desktop: Option<(std::sync::mpsc::Receiver<sync::Request>, sync::Report)>,
    activity: update_activity::Activity,
    capture_ready: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> rookieclip_core::Result<()> {
    use std::collections::VecDeque;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use rookieclip_core::clipboard;
    use rookieclip_core::config::looks_sensitive;
    use rookieclip_core::storage::ClipOrigin;

    let mut settings = preferences.read().unwrap().storage();
    let mut history = History::open(&path)?;
    let source = history.local_source()?;
    prune_history(&mut history, &settings);
    let control = Arc::new(clipboard::CaptureControl::default());
    let (output, captures) = mpsc::sync_channel(16);
    let mut network = None;
    let start = |history: &History, path: &std::path::Path| {
        sync::start(
            history,
            path,
            Arc::clone(&control),
            output.clone(),
            preferences.clone(),
            activity.clone(),
        )
    };
    let set_state = |state| {
        if let Some((_, report)) = &desktop {
            *report.lock().unwrap() = state;
        }
    };
    #[cfg(windows)]
    let exit_probe = rookieclip_daemon::handoff::Probe::from_env()
        .is_some_and(|probe| probe.exit_after_update());
    #[cfg(target_os = "macos")]
    let exit_probe = false;
    if !exit_probe && (networked || (desktop.is_some() && history.sync_enabled()?)) {
        set_state(sync::State::Starting);
        match start(&history, &path) {
            Ok(session) => {
                set_state(session.state.clone());
                network = Some(session);
            }
            Err(error) if desktop.is_some() => {
                tracing::warn!(%error, "clipboard capture will continue without synchronization");
                set_state(sync::State::failed(&error));
            }
            Err(error) => return Err(error),
        }
    }
    let command_control = Arc::clone(&control);
    let (writebacks, requests) = mpsc::sync_channel(8);
    let writeback_control = Arc::clone(&control);
    let writer_path = path.clone();
    let writer_preferences = preferences.clone();
    thread::Builder::new()
        .name("clipboard-writeback".into())
        .spawn(move || {
            write_history_entries(
                &writer_path,
                requests,
                &source,
                &writeback_control,
                &writer_preferences,
            )
        })?;
    let command_writebacks = writebacks.clone();
    thread::Builder::new()
        .name("clipboard-commands".into())
        .spawn(move || commands(&command_control, command_writebacks))?;
    let reader_control = Arc::clone(&control);
    let reader_output = output.clone();
    let reader_activity = activity.clone();
    let reader = thread::Builder::new()
        .name("clipboard-reader".into())
        .spawn(move || {
            clipboard::watch_with_ready(
                reader_output,
                &reader_control,
                &source,
                |capture| CaptureEvent::Local(capture, reader_activity.begin()),
                || {
                    if let Some(ready) = capture_ready {
                        ready.store(true, Ordering::Release);
                    }
                },
            )
        })?;

    // In the headless host, the main thread owns all database writes.
    let mut last_local_copy = None;
    let mut last_cleanup = Instant::now();
    let mut recent_remote: VecDeque<([u8; 32], Instant)> = VecDeque::new();
    let mut last_local_hash = None;
    while !reader.is_finished() {
        let updated_settings = preferences.read().unwrap().storage();
        if updated_settings != settings {
            if let Some(_operation) = activity.begin() {
                settings = updated_settings;
                prune_history(&mut history, &settings);
            }
        }
        if let Some((requests, _)) = &desktop {
            if let Ok(request) = requests.try_recv() {
                let result = if !request.enable {
                    drop(network.take());
                    set_state(sync::State::Off);
                    Ok(())
                } else if network.is_some() {
                    Ok(())
                } else {
                    set_state(sync::State::Starting);
                    match start(&history, &path) {
                        Ok(session) => {
                            set_state(session.state.clone());
                            network = Some(session);
                            Ok(())
                        }
                        Err(error) => {
                            let message = sync::describe(&error);
                            set_state(sync::State::failed(&error));
                            Err(message)
                        }
                    }
                };
                let result = result.and_then(|()| {
                    if request.remember {
                        history
                            .set_sync_enabled(request.enable)
                            .map_err(|err| err.to_string())?;
                    }
                    Ok(())
                });
                let _ = request.done.send(result);
            }
        }
        match captures.recv_timeout(Duration::from_millis(if desktop.is_some() {
            100
        } else {
            1000
        })) {
            Ok(CaptureEvent::Local(capture, Some(_activity))) if control.accepts(&capture) => {
                let pref = preferences.read().unwrap().clone();
                let content = &capture.content;
                if pref.private_mode
                    || pref.ignored_source(capture.application.as_deref())
                    || (content.files.is_none()
                        && content.image.is_none()
                        && content.text.trim().chars().count() < pref.min_text_chars as usize)
                {
                    last_local_hash = None;
                    continue;
                }
                let (save, send_files) = if let Some(files) = &content.files {
                    let Some(admission) = local_file_admission(&pref, files) else {
                        last_local_hash = None;
                        continue;
                    };
                    #[cfg(target_os = "macos")]
                    if admission.replaceable {
                        control.allow_replace_file_copy(&capture);
                    }
                    (admission.save, admission.send)
                } else {
                    (permits_history(&pref, content), true)
                };
                let hash = content.hash();
                if pref.ignore_duplicates && last_local_hash == Some(hash) {
                    continue;
                }
                last_local_hash = Some(hash);
                last_local_copy = Some(Instant::now());
                let origin = capture
                    .application
                    .map_or(ClipOrigin::Unknown, ClipOrigin::App);
                if save {
                    match history.insert_content_from(content, origin) {
                        Ok(()) => tracing::info!("saved clipboard entry"),
                        Err(err) => tracing::warn!(error = %err, "could not save clipboard entry"),
                    }
                }
                let may_send = (!pref.keep_sensitive_local || !looks_sensitive(&content.text))
                    && (content.image.is_none() || pref.sync_images)
                    && send_files;
                if let Some(session) = network.as_ref().filter(|_| may_send) {
                    if let Some((hash, payload)) = sync_payload(capture.content) {
                        recent_remote
                            .retain(|(_, received)| received.elapsed() < Duration::from_secs(5));
                        if recent_remote.iter().any(|(received, _)| *received == hash) {
                            tracing::debug!("suppressed recently received clipboard content");
                        } else {
                            if !session.send(payload) {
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
                sync_active,
                node_id,
                activity,
            }) if sync_active.load(Ordering::Acquire) && control.is_current(epoch) => {
                let pref = preferences.read().unwrap().clone();
                if pref.private_mode {
                    continue;
                }
                last_local_hash = None;
                let kind = payload.kind();
                let content = payload.into_content();
                if permits_history(&pref, &content) {
                    let origin = ClipOrigin::Device {
                        node_id,
                        name: String::new(),
                    };
                    if let Err(err) = history.insert_content_from(&content, origin) {
                        tracing::warn!(error = %err, kind, "could not save received clipboard content");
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
                        sync_active,
                        _activity: activity,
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
        if let Some(_operation) = activity.begin() {
            prune_history(&mut history, &settings);
        }
        last_cleanup = Instant::now();
    }
    reader
        .join()
        .map_err(|_| io::Error::other("clipboard reader panicked"))?
}

#[cfg(any(windows, target_os = "macos"))]
struct LocalFileAdmission {
    save: bool,
    send: bool,
    #[cfg(target_os = "macos")]
    replaceable: bool,
}

#[cfg(any(windows, target_os = "macos"))]
fn local_file_admission(
    pref: &Preferences,
    files: &rookieclip_core::file_drop::FileDrop,
) -> Option<LocalFileAdmission> {
    use rookieclip_core::config::MIB;

    if !pref.save_files && !pref.sync_files {
        return None;
    }
    let sizes = files.root_file_sizes().ok()?;
    let history_limit = u64::from(pref.file_history_mib) * MIB;
    let sync_limit = u64::from(pref.file_sync_mib) * MIB;
    if (pref.save_files && sizes.largest > history_limit)
        || (pref.sync_files && sizes.largest > sync_limit)
    {
        return None;
    }
    let send = pref.sync_files && sizes.total <= sync_limit;
    (pref.save_files || send).then_some(LocalFileAdmission {
        save: pref.save_files,
        send,
        // Keep folder selections protected. The transfer worker checks
        // their contents separately from the root files.
        #[cfg(target_os = "macos")]
        replaceable: !sizes.has_directories && (!pref.sync_files || send),
    })
}

#[cfg(any(windows, target_os = "macos"))]
fn permits_history(
    pref: &rookieclip_core::config::Preferences,
    content: &rookieclip_core::model::ClipboardContent,
) -> bool {
    use rookieclip_core::config::MIB;
    if let Some(image) = &content.image {
        return pref.save_images && image.png().len() as u64 <= u64::from(pref.image_mib) * MIB;
    }
    if let Some(files) = &content.files {
        return pref.save_files
            && files
                .root_file_sizes()
                .is_ok_and(|sizes| sizes.largest <= u64::from(pref.file_history_mib) * MIB);
    }
    true
}

#[cfg(any(windows, target_os = "macos"))]
fn sync_payload(
    content: rookieclip_core::model::ClipboardContent,
) -> Option<([u8; 32], rookieclip_core::transport::ClipboardPayload)> {
    use rookieclip_core::model::text_hash;
    use rookieclip_core::transport::{ClipboardPayload, MAX_TEXT_BYTES};

    if content.files.is_some() || content.image.is_some() {
        let hash = content.hash();
        let payload = match (content.files, content.image) {
            (Some(files), _) => ClipboardPayload::Files(files),
            (None, Some(image)) => ClipboardPayload::Image(image),
            (None, None) => unreachable!(),
        };
        Some((hash, payload))
    } else if !content.text.is_empty() && content.text.len() <= MAX_TEXT_BYTES {
        Some((
            text_hash(&content.text),
            ClipboardPayload::Text(content.text),
        ))
    } else {
        None
    }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod tests {
    use super::*;
    use rookieclip_core::model::{text_hash, ClipboardContent};
    use rookieclip_core::transport::ClipboardPayload;

    #[test]
    fn rich_text_with_plain_representation_uses_the_plain_sync_hash() {
        let text = "浏览器复制的文本";
        let mut capture = ClipboardContent::plain(text.into());
        capture.html = Some(format!("<b>{text}</b>"));
        let (hash, payload) = sync_payload(capture).expect("rich copy has transportable text");
        assert_eq!(hash, text_hash(text));
        assert!(matches!(payload, ClipboardPayload::Text(value) if value == text));
    }

    #[test]
    fn oversized_file_roots_bypass_capture_and_batch_limit_disables_sending() -> std::io::Result<()>
    {
        use rookieclip_core::config::MIB;
        use rookieclip_core::file_drop::FileDrop;
        use std::fs;

        let root =
            std::env::temp_dir().join(format!("rookieclip-file-limits-{}", std::process::id()));
        fs::create_dir(&root)?;
        let result = (|| -> std::io::Result<()> {
            let file = |name: &str, size: u64| -> std::io::Result<PathBuf> {
                let path = root.join(name);
                fs::File::create(&path)?.set_len(size)?;
                Ok(path)
            };
            let prefs = Preferences {
                file_history_mib: 1,
                file_sync_mib: 1,
                ..Preferences::default()
            };
            let exact = FileDrop::new(vec![file("at-limit.bin", MIB)?]).unwrap();
            let admission = local_file_admission(&prefs, &exact).unwrap();
            assert!(admission.save && admission.send);
            #[cfg(target_os = "macos")]
            assert!(admission.replaceable);
            let oversized = FileDrop::new(vec![file("over-limit.bin", MIB + 1)?]).unwrap();
            assert!(local_file_admission(&prefs, &oversized).is_none());
            let batch =
                FileDrop::new(vec![exact.paths()[0].clone(), file("extra.bin", 1)?]).unwrap();
            let admission = local_file_admission(&prefs, &batch).unwrap();
            assert!(admission.save && !admission.send);
            #[cfg(target_os = "macos")]
            assert!(!admission.replaceable);
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
}

#[cfg(any(windows, target_os = "macos"))]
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

#[cfg(any(windows, target_os = "macos"))]
fn write_history_entries(
    path: &std::path::Path,
    requests: std::sync::mpsc::Receiver<Writeback>,
    source: &[u8; 32],
    control: &rookieclip_core::clipboard::CaptureControl,
    preferences: &SharedPreferences,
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
                    if !remote
                        .sync_active
                        .load(std::sync::atomic::Ordering::Acquire)
                        || preferences.read().unwrap().private_mode
                    {
                        continue;
                    }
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

#[cfg(any(windows, target_os = "macos"))]
fn prune_history(history: &mut History, settings: &Settings) {
    if let Err(err) = history.prune(settings) {
        tracing::warn!(error = %err, "could not prune clipboard history");
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn capture(_: bool) -> rookieclip_core::Result<()> {
    Err(io::Error::other("clipboard capture requires Windows or macOS").into())
}

fn diagnose() -> rookieclip_core::Result<()> {
    let settings = Settings::default();

    tracing::info!(
        "rookieclip diagnostics (port={}, history_entries={}, max_image_bytes={})",
        rookieclip_core::config::sync_port()?,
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
    Ok(())
}
