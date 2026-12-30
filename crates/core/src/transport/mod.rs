//! Paired point-to-point clipboard transport. Discovery supplies routes, while
//! mutual TLS proves the application identities on those routes.

#[cfg(windows)]
mod dpapi;
mod files;
#[cfg(target_os = "macos")]
pub mod identity_host;
#[cfg(target_os = "macos")]
mod keychain;
mod settings;
mod tls;

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use rustls::ServerConfig;
use spake2::{Ed25519Group, Identity as PakeIdentity, Password, Spake2};

use crate::file_drop::FileDrop;
use crate::image_clip::{ClipboardImage, MAX_IMAGE_BYTES};
use crate::model::ClipboardContent;
use crate::{Error, Result};

pub use files::FileCache;
#[cfg(target_os = "macos")]
pub use keychain::{authorize_identity, check_hosted_identity, load_identity};
pub use settings::{pull_settings, push_settings, SettingsReply, SettingsRequest};
pub use tls::Identity;
use tls::Protocol;

pub type Fingerprint = [u8; 32];
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const IMAGE_IO_TIMEOUT: Duration = Duration::from_secs(30);
const PAIR_TIMEOUT: Duration = Duration::from_secs(120);
const ACCEPTED: [u8; 1] = [1];

#[cfg(windows)]
pub fn load_identity(history: &crate::storage::History) -> Result<Identity> {
    use crate::storage::StoredIdentity;

    if history.transport_identity()?.is_none() {
        let (certificate, key) = Identity::generate()?;
        let protected_key = dpapi::protect(&key)?;
        history.save_transport_identity(&StoredIdentity {
            certificate,
            protected_key,
        })?;
    }
    let stored = history
        .transport_identity()?
        .ok_or_else(|| protocol_error("local TLS identity was not saved"))?;
    Identity::from_der(stored.certificate, dpapi::unprotect(&stored.protected_key)?)
}

/// Generates a one-use six-digit password for a pairing listener.
pub fn pairing_code() -> Result<String> {
    let rng = SystemRandom::new();
    loop {
        let mut bytes = [0; 4];
        rng.fill(&mut bytes)
            .map_err(|_| protocol_error("system randomness unavailable"))?;
        let value = u32::from_le_bytes(bytes);
        if value < u32::MAX - u32::MAX % 1_000_000 {
            return Ok(format!("{:06}", value % 1_000_000));
        }
    }
}

/// Accepts one pairing session from the selected Tailscale address.
pub fn pair_host(
    listener: TcpListener,
    expected: Ipv4Addr,
    identity: &Identity,
    code: &str,
    confirm: impl FnOnce(&str) -> Result<bool>,
) -> Result<Fingerprint> {
    pair_host_until(listener, expected, identity, code, || false, confirm)
}

/// Hosts a pairing invitation that a desktop caller may withdraw.
pub fn pair_host_until(
    listener: TcpListener,
    expected: Ipv4Addr,
    identity: &Identity,
    code: &str,
    cancelled: impl Fn() -> bool,
    confirm: impl FnOnce(&str) -> Result<bool>,
) -> Result<Fingerprint> {
    let config = tls::server_config(identity, None)?;
    let socket = accept_pairing(&listener, expected, cancelled)?;
    let session = tls::server(socket, config)?;
    pair(session, true, code, confirm)
}

pub fn pair_join(
    endpoint: SocketAddr,
    identity: &Identity,
    code: &str,
    confirm: impl FnOnce(&str) -> Result<bool>,
) -> Result<Fingerprint> {
    if !valid_code(code) {
        return Err(protocol_error("enter a six-digit pairing code"));
    }
    let socket = TcpStream::connect_timeout(&endpoint, IO_TIMEOUT)?;
    let session = tls::client(socket, identity, None, Protocol::Pair)?;
    pair(session, false, code, confirm)
}

fn accept_pairing(
    listener: &TcpListener,
    expected: Ipv4Addr,
    cancelled: impl Fn() -> bool,
) -> Result<TcpStream> {
    let deadline = Instant::now() + PAIR_TIMEOUT;
    listener.set_nonblocking(true)?;
    while Instant::now() < deadline {
        if cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "pairing cancelled").into());
        }
        match listener.accept() {
            Ok((socket, remote)) if remote.ip() == IpAddr::V4(expected) => {
                socket.set_nonblocking(false)?;
                return Ok(socket);
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => return Err(err.into()),
        }
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "pairing invitation expired").into())
}

fn valid_code(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|byte| byte.is_ascii_digit())
}

fn pair(
    mut session: tls::Session,
    host: bool,
    code: &str,
    confirm: impl FnOnce(&str) -> Result<bool>,
) -> Result<Fingerprint> {
    if !valid_code(code) {
        return Err(protocol_error("invalid pairing code"));
    }
    let binding = session.channel_binding()?;
    let password = Password::new(code.as_bytes());
    let a = PakeIdentity::new(b"RookieClip M2 host");
    let b = PakeIdentity::new(b"RookieClip M2 joining peer");
    let (state, share) = if host {
        Spake2::<Ed25519Group>::start_a(&password, &a, &b)
    } else {
        Spake2::<Ed25519Group>::start_b(&password, &a, &b)
    };
    session.write_all(&share)?;
    session.flush()?;
    let mut theirs = vec![0; share.len()];
    session.read_exact(&mut theirs)?;
    let secret = state
        .finish(&theirs)
        .map_err(|_| protocol_error("invalid pairing exchange"))?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, &secret);

    // Role-separated confirmations bind the password exchange to this TLS
    // session. A relay between two TLS sessions cannot reuse either proof.
    let mut proof = [0_u8; 33];
    proof[..32].copy_from_slice(&binding);
    proof[32] = if host { b'A' } else { b'B' };
    session.write_all(hmac::sign(&key, &proof).as_ref())?;
    session.flush()?;
    let mut tag = [0; 32];
    session.read_exact(&mut tag)?;
    proof[32] = if host { b'B' } else { b'A' };
    hmac::verify(&key, &proof, &tag)
        .map_err(|_| protocol_error("pairing codes or TLS sessions did not match"))?;

    proof[32] = b'S';
    let check = hmac::sign(&key, &proof);
    let number = u32::from_be_bytes(check.as_ref()[..4].try_into().unwrap()) % 1_000_000;
    session.set_deadline(PAIR_TIMEOUT);
    let confirmed = confirm(&format!("{number:06}"))?;
    session.write_all(&[u8::from(confirmed)])?;
    session.flush()?;
    let mut response = [0];
    session.read_exact(&mut response)?;
    if !confirmed || response != ACCEPTED {
        return Err(protocol_error("pairing was not confirmed on both devices"));
    }
    session.peer()
}

/// A payload allowed on the paired clipboard connection.
pub enum ClipboardPayload {
    Text(String),
    Image(ClipboardImage),
    Files(FileDrop),
}

impl ClipboardPayload {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Text(_) => "text",
            Self::Image(_) => "image",
            Self::Files(_) => "files",
        }
    }

    pub fn into_content(self) -> ClipboardContent {
        match self {
            Self::Text(text) => ClipboardContent::plain(text),
            Self::Image(image) => ClipboardContent::picture(image),
            Self::Files(files) => ClipboardContent::file_drop(files),
        }
    }
}

/// An authenticated listener for clipboard data. No pairing mode is
/// available on this listener.
pub struct ClipboardReceiver {
    config: Arc<ServerConfig>,
    files: Option<FileCache>,
    settings: Option<Box<settings::Handler>>,
}

#[derive(Clone, Copy)]
pub struct TransferLimits {
    pub image_bytes: usize,
    pub file_bytes: u64,
}

impl Default for TransferLimits {
    fn default() -> Self {
        Self {
            image_bytes: MAX_IMAGE_BYTES,
            file_bytes: files::MAX_TRANSFER_BYTES,
        }
    }
}

impl From<&crate::config::Preferences> for TransferLimits {
    fn from(preferences: &crate::config::Preferences) -> Self {
        use crate::config::MIB;
        Self {
            image_bytes: if preferences.sync_images {
                (u64::from(preferences.image_mib) * MIB) as usize
            } else {
                0
            },
            file_bytes: if preferences.sync_files {
                u64::from(preferences.file_sync_mib) * MIB
            } else {
                0
            },
        }
    }
}

impl ClipboardReceiver {
    pub fn new(identity: &Identity, pinned: Vec<Fingerprint>) -> Result<Self> {
        Ok(Self {
            config: tls::server_config(identity, Some(pinned))?,
            files: None,
            settings: None,
        })
    }

    pub fn with_file_cache(mut self, cache: FileCache) -> Self {
        self.files = Some(cache);
        self
    }

    pub fn with_settings(
        mut self,
        handler: impl Fn(Fingerprint, SettingsRequest) -> Result<SettingsReply> + Send + Sync + 'static,
    ) -> Self {
        self.settings = Some(Box::new(handler));
        self
    }

    pub fn receive(
        &self,
        socket: TcpStream,
        accept: impl FnOnce(Fingerprint, ClipboardPayload) -> Result<()>,
    ) -> Result<()> {
        self.receive_with_limits(socket, TransferLimits::default(), accept)
    }

    pub fn receive_with_limits(
        &self,
        socket: TcpStream,
        limits: TransferLimits,
        accept: impl FnOnce(Fingerprint, ClipboardPayload) -> Result<()>,
    ) -> Result<()> {
        self.receive_available(socket, Some(limits), accept)
    }

    /// A disabled clipboard still permits authenticated, explicit settings requests.
    pub fn receive_available(
        &self,
        socket: TcpStream,
        clipboard: Option<TransferLimits>,
        accept: impl FnOnce(Fingerprint, ClipboardPayload) -> Result<()>,
    ) -> Result<()> {
        let mut session = tls::server(socket, Arc::clone(&self.config))?;
        let protocol = session.protocol()?;
        let peer = session.peer()?;
        if protocol == Protocol::Settings {
            let handler = self
                .settings
                .as_deref()
                .ok_or_else(|| protocol_error("settings sync is unavailable on this listener"))?;
            return settings::receive(&mut session, peer, handler);
        }
        let limits = clipboard.ok_or_else(|| protocol_error("clipboard capture is paused"))?;
        if protocol == Protocol::Files {
            if limits.file_bytes == 0 {
                return Err(protocol_error("接收端已关闭文件同步"));
            }
            let cache = self
                .files
                .as_ref()
                .ok_or_else(|| protocol_error("file transfers are unavailable on this listener"))?;
            check_origin(&mut session, peer)?;
            let files = cache.receive(&mut session, limits.file_bytes, peer)?;
            accept(peer, ClipboardPayload::Files(files.drop.clone()))?;
            files.retain();
            return acknowledge(&mut session);
        }
        let limit = match protocol {
            Protocol::Text => MAX_TEXT_BYTES,
            Protocol::Image => {
                session.set_deadline(IMAGE_IO_TIMEOUT);
                if limits.image_bytes == 0 {
                    return Err(protocol_error("接收端已关闭图片同步"));
                }
                limits.image_bytes.min(MAX_IMAGE_BYTES)
            }
            Protocol::Pair => {
                return Err(protocol_error(
                    "pairing is unavailable on the clipboard listener",
                ))
            }
            Protocol::Files => unreachable!("file frames are handled before the inline payloads"),
            Protocol::Settings => unreachable!("settings requests are handled separately"),
        };
        let mut size = [0; 4];
        session.read_exact(&mut size)?;
        let size = u32::from_be_bytes(size) as usize;
        if !(peer.len()..=peer.len() + limit).contains(&size) {
            return Err(protocol_error("invalid clipboard frame length"));
        }
        check_origin(&mut session, peer)?;
        let mut bytes = vec![0; size - peer.len()];
        session.read_exact(&mut bytes)?;
        let payload = match protocol {
            Protocol::Text => {
                let text = String::from_utf8(bytes).map_err(io::Error::other)?;
                validate_text(&text)?;
                ClipboardPayload::Text(text)
            }
            Protocol::Image => ClipboardPayload::Image(ClipboardImage::from_png(bytes)?),
            Protocol::Pair => unreachable!("pairing protocol was rejected"),
            Protocol::Files => unreachable!("file frames are handled before the inline payloads"),
            Protocol::Settings => unreachable!("settings requests are handled separately"),
        };
        accept(peer, payload)?;
        acknowledge(&mut session)
    }
}

pub fn send_clipboard(
    endpoint: SocketAddr,
    identity: &Identity,
    pinned: Fingerprint,
    payload: &ClipboardPayload,
) -> Result<()> {
    send_clipboard_with_limits(
        endpoint,
        identity,
        pinned,
        payload,
        TransferLimits::default(),
    )
}

pub fn send_clipboard_with_limits(
    endpoint: SocketAddr,
    identity: &Identity,
    pinned: Fingerprint,
    payload: &ClipboardPayload,
    limits: TransferLimits,
) -> Result<()> {
    let file_plan = match payload {
        ClipboardPayload::Files(_) if limits.file_bytes == 0 => {
            return Err(protocol_error("本机已关闭文件同步"))
        }
        ClipboardPayload::Files(files) => {
            Some(files::OutgoingFiles::prepare(files, limits.file_bytes)?)
        }
        _ => None,
    };
    let (protocol, bytes) = match payload {
        ClipboardPayload::Text(text) => {
            validate_text(text)?;
            (Protocol::Text, text.as_bytes())
        }
        ClipboardPayload::Image(image) => {
            if image.png().len() > limits.image_bytes {
                return Err(protocol_error("图片超过本机同步上限或图片同步已关闭"));
            }
            (Protocol::Image, image.png())
        }
        ClipboardPayload::Files(_) => (Protocol::Files, &[][..]),
    };
    let socket = TcpStream::connect_timeout(&endpoint, IO_TIMEOUT)?;
    let mut session = tls::client(socket, identity, Some(pinned), protocol)?;
    if protocol == Protocol::Image {
        session.set_deadline(IMAGE_IO_TIMEOUT);
    }
    let origin = identity.fingerprint();
    if let Some(plan) = file_plan {
        session.write_all(&origin)?;
        plan.send(&mut session)?;
    } else {
        let length = (origin.len() + bytes.len()) as u32;
        session.write_all(&length.to_be_bytes())?;
        session.write_all(&origin)?;
        session.write_all(bytes)?;
        session.flush()?;
    }
    let mut accepted = [0];
    session.read_exact(&mut accepted)?;
    if accepted != ACCEPTED {
        return Err(protocol_error("peer rejected the clipboard frame"));
    }
    Ok(())
}

fn check_origin(session: &mut tls::Session, peer: Fingerprint) -> Result<()> {
    let mut origin = [0; 32];
    session.read_exact(&mut origin)?;
    if origin != peer {
        return Err(protocol_error(
            "clipboard origin does not match the authenticated peer",
        ));
    }
    Ok(())
}

fn acknowledge(session: &mut tls::Session) -> Result<()> {
    session.write_all(&ACCEPTED)?;
    session.flush()?;
    Ok(())
}

fn validate_text(text: &str) -> Result<()> {
    if text.len() > MAX_TEXT_BYTES || text.contains('\0') {
        return Err(protocol_error(
            "clipboard text exceeds the limit or contains a NUL",
        ));
    }
    Ok(())
}

fn protocol_error(message: &'static str) -> Error {
    io::Error::new(io::ErrorKind::InvalidData, message).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{PortablePreferences, Preferences, TrayClickAction};

    fn identity() -> Result<Identity> {
        let (cert, key) = Identity::generate()?;
        Identity::from_der(cert, key)
    }

    #[test]
    fn paired_settings_requests_round_trip_while_clipboard_is_paused() -> Result<()> {
        let source = identity()?;
        let target = identity()?;
        let outsider = identity()?;
        let source_pin = source.fingerprint();
        let target_pin = target.fingerprint();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let endpoint = listener.local_addr()?;
        let initial = PortablePreferences::from(&Preferences::default());
        let replacement = PortablePreferences::from(&Preferences {
            accent_rgb: 0x255eb0,
            tray_click_action: TrayClickAction::CopyLatest,
            ..Preferences::default()
        });
        let stored = std::sync::Mutex::new(initial);
        let worker = thread::spawn(move || -> Result<()> {
            let receiver = ClipboardReceiver::new(&target, vec![source_pin])?.with_settings(
                move |_, request| {
                    let mut stored = stored.lock().unwrap();
                    Ok(match request {
                        SettingsRequest::Pull => SettingsReply::Preferences(*stored),
                        SettingsRequest::Push(prefs) => {
                            *stored = prefs;
                            SettingsReply::Applied
                        }
                    })
                },
            );
            for index in 0..5 {
                let result = receiver.receive_available(listener.accept()?.0, None, |_, _| {
                    panic!("the clipboard must stay paused during settings sync")
                });
                assert_eq!(result.is_ok(), index != 1);
            }
            Ok(())
        });

        assert_eq!(pull_settings(endpoint, &source, target_pin)?, initial);
        assert!(push_settings(endpoint, &outsider, target_pin, replacement).is_err());
        assert_eq!(pull_settings(endpoint, &source, target_pin)?, initial);
        push_settings(endpoint, &source, target_pin, replacement)?;
        assert_eq!(pull_settings(endpoint, &source, target_pin)?, replacement);
        worker.join().unwrap()?;
        Ok(())
    }

    #[test]
    fn pairing_authenticates_the_channel_and_requires_confirmation() -> Result<()> {
        for (join_code, approved) in [("123456", true), ("123457", true), ("123456", false)] {
            let host = identity()?;
            let join = identity()?;
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            let endpoint = listener.local_addr()?;
            let (check, observed) = std::sync::mpsc::sync_channel(1);
            let host_pin = host.fingerprint();
            let worker = thread::spawn(move || {
                pair_host(listener, Ipv4Addr::LOCALHOST, &host, "123456", |sas| {
                    check.try_send(sas.to_owned()).unwrap();
                    Ok(true)
                })
            });
            let result = pair_join(endpoint, &join, join_code, |sas| {
                assert_eq!(observed.recv_timeout(IO_TIMEOUT).unwrap(), sas);
                Ok(approved)
            });
            let result_host = worker.join().unwrap();
            if join_code == "123456" && approved {
                assert_eq!(result?, host_pin);
                assert_eq!(result_host?, join.fingerprint());
            } else {
                assert!(result.is_err());
                assert!(result_host.is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn text_requires_mutual_pins() -> Result<()> {
        let a = identity()?;
        let b = identity()?;
        let outsider = identity()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let a_pin = a.fingerprint();
        let b_pin = b.fingerprint();
        let text = "双向剪贴板🙂\r\n第二行";
        let payload = ClipboardPayload::Text(text.into());
        let worker = thread::spawn(move || -> Result<()> {
            let listener_config = ClipboardReceiver::new(&b, vec![a_pin])?;
            for _ in 0..2 {
                assert!(listener_config
                    .receive(listener.accept()?.0, |_, _| {
                        panic!("an unpinned connection reached the application")
                    })
                    .is_err());
            }
            listener_config.receive(listener.accept()?.0, |origin, received| {
                assert_eq!(origin, a_pin);
                assert_eq!(received.into_content().text, text);
                Ok(())
            })
        });
        assert!(send_clipboard(address, &outsider, b_pin, &payload).is_err());
        assert!(send_clipboard(address, &a, [0; 32], &payload).is_err());
        send_clipboard(address, &a, b_pin, &payload)?;
        worker.join().unwrap()
    }

    #[test]
    fn image_uses_existing_pins_and_rejects_invalid_png() -> Result<()> {
        let a = identity()?;
        let b = identity()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let endpoint = listener.local_addr()?;
        let a_pin = a.fingerprint();
        let b_pin = b.fingerprint();
        let image = crate::image_clip::sample_image()?;
        let expected_hash = image.hash();
        let worker = thread::spawn(move || -> Result<()> {
            let receiver = ClipboardReceiver::new(&b, vec![a_pin])?;
            assert!(receiver
                .receive(listener.accept()?.0, |_, _| {
                    panic!("invalid PNG reached the clipboard handler")
                })
                .is_err());
            receiver.receive(listener.accept()?.0, |origin, payload| {
                assert_eq!(origin, a_pin);
                let ClipboardPayload::Image(received) = payload else {
                    panic!("expected image frame")
                };
                assert_eq!(received.hash(), expected_hash);
                assert_eq!(received.dimensions().width, 1);
                Ok(())
            })
        });
        {
            let socket = TcpStream::connect_timeout(&endpoint, IO_TIMEOUT)?;
            let mut invalid = tls::client(socket, &a, Some(b_pin), Protocol::Image)?;
            invalid.write_all(&35_u32.to_be_bytes())?;
            invalid.write_all(&a_pin)?;
            invalid.write_all(b"bad")?;
            invalid.flush()?;
        }
        send_clipboard(endpoint, &a, b_pin, &ClipboardPayload::Image(image))?;
        worker.join().unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn repeated_remote_png_preserves_history_and_paste_path() -> Result<()> {
        use crate::storage::{ClipOrigin, History, HistoryAction};
        use std::fs;
        let root = std::env::temp_dir().join(format!("rc-preview-{}", std::process::id()));
        fs::create_dir(&root)?;
        let database = root.join("history.sqlite3");
        let path = root.join("收到的图片.png");
        fs::write(&path, include_bytes!("../../../../tools/ui/thumbnail.png"))?;
        let sender = identity()?;
        let receiver = identity()?;
        let sender_pin = sender.fingerprint();
        let receiver_pin = receiver.fingerprint();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let endpoint = listener.local_addr()?;
        let cache = FileCache::for_database(&database)?;
        let target = database.clone();
        let worker = thread::spawn(move || -> Result<()> {
            let endpoint =
                ClipboardReceiver::new(&receiver, vec![sender_pin])?.with_file_cache(cache);
            let history = History::open(&target)?;
            for _ in 0..3 {
                endpoint.receive(listener.accept()?.0, |_, payload| {
                    history.insert_content_from(
                        &payload.into_content(),
                        ClipOrigin::Device {
                            node_id: "preview-peer".into(),
                            name: "ThinkBook14".into(),
                        },
                    )
                })?;
            }
            Ok(())
        });
        let payload = ClipboardPayload::Files(FileDrop::new(vec![path.clone()]).unwrap());
        let send = || send_clipboard(endpoint, &sender, receiver_pin, &payload);
        send()?;
        let first = History::summaries(&database, "", 10)?.remove(0);
        let history = History::open(&database)?;
        history.apply_history_action(HistoryAction::ToggleFavorite(first.id))?;
        history.apply_history_action(HistoryAction::TogglePin(first.id))?;
        send()?;
        let rows = History::summaries(&database, "", 10)?;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].pinned && rows[0].favorite && rows[0].id == first.id);
        let original = History::entry(&database, first.id)?
            .unwrap()
            .content
            .files
            .unwrap();
        assert_eq!(fs::read(&original.paths()[0])?, fs::read(&path)?);
        fs::write(&path, crate::image_clip::sample_image()?.png())?;
        send()?;
        worker.join().unwrap()?;
        assert_eq!(History::summaries(&database, "", 10)?.len(), 2);
        assert_ne!(fs::read(&original.paths()[0])?, fs::read(path)?);
        drop(history);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn authenticated_file_drop_rejects_bad_chunks_and_publishes_complete_files() -> Result<()> {
        use std::fs;
        use std::time::SystemTime;

        struct Temporary(std::path::PathBuf);
        impl Drop for Temporary {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let a = identity()?;
        let b = identity()?;
        let a_pin = a.fingerprint();
        let b_pin = b.fingerprint();
        let suffix = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temporary_root = std::env::temp_dir();
        // macOS can expose the temporary directory through /var, a system symlink.
        #[cfg(target_os = "macos")]
        let temporary_root = temporary_root.canonicalize()?;
        let scope = Temporary(temporary_root.join(format!("rookieclip-file-test-{suffix}")));
        let cache = FileCache::for_database(&scope.0.join("history.sqlite3"))?;
        let files = scope.0.join("多个文件");
        fs::create_dir_all(files.join("empty"))?;
        let content = vec![0xa9; 1024 * 1024 + 17];
        fs::write(files.join("原始内容.bin"), &content)?;
        fs::write(scope.0.join("zero.bin"), [])?;
        let source = FileDrop::new(vec![files, scope.0.join("zero.bin")]).unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let endpoint = listener.local_addr()?;
        let worker_cache = cache.clone();
        let deliveries = if cfg!(windows) { 2 } else { 1 };
        let worker = thread::spawn(move || -> Result<FileDrop> {
            let receiver = ClipboardReceiver::new(&b, vec![a_pin])?.with_file_cache(worker_cache);
            let restricted = TransferLimits {
                file_bytes: 1024,
                ..TransferLimits::default()
            };
            assert!(receiver
                .receive_with_limits(listener.accept()?.0, restricted, |_, _| {
                    panic!("oversized file drop reached the clipboard")
                })
                .is_err());
            assert!(receiver
                .receive(listener.accept()?.0, |_, _| {
                    panic!("corrupt file drop reached the clipboard")
                })
                .is_err());
            let mut received = None;
            for _ in 0..deliveries {
                receiver.receive(listener.accept()?.0, |origin, payload| {
                    assert_eq!(origin, a_pin);
                    let ClipboardPayload::Files(drop) = payload else {
                        panic!("expected file drop")
                    };
                    assert!(drop.paths()[0].join("原始内容.bin").is_file());
                    if let Some(previous) = &received {
                        assert_eq!(previous, &drop);
                    }
                    received = Some(drop);
                    Ok(())
                })?;
            }
            Ok(received.unwrap())
        });

        let source = ClipboardPayload::Files(source);
        let restricted = TransferLimits {
            file_bytes: 1024,
            ..TransferLimits::default()
        };
        assert!(send_clipboard_with_limits(endpoint, &a, b_pin, &source, restricted).is_err());
        assert!(send_clipboard(endpoint, &a, b_pin, &source).is_err());
        {
            let socket = TcpStream::connect_timeout(&endpoint, IO_TIMEOUT)?;
            let mut bad = tls::client(socket, &a, Some(b_pin), Protocol::Files)?;
            let manifest = br#"[{"relative":["corrupt.bin"],"size":3,"modified_ms":null}]"#;
            bad.write_all(&a_pin)?;
            bad.write_all(&(manifest.len() as u32).to_be_bytes())?;
            bad.write_all(manifest)?;
            bad.flush()?;
            let mut agreed = [0];
            bad.read_exact(&mut agreed)?;
            assert_eq!(agreed, ACCEPTED);
            bad.write_all(&[0; 32])?;
            bad.write_all(b"bad")?;
            bad.flush()?;
        }
        for _ in 0..deliveries {
            send_clipboard(endpoint, &a, b_pin, &source)?;
        }
        let drop = worker.join().unwrap()?;
        assert!(cache.contains(&drop));
        assert!(drop.paths()[0].join("empty").is_dir());
        assert_eq!(fs::read(drop.paths()[0].join("原始内容.bin"))?, content);
        assert_eq!(fs::metadata(&drop.paths()[1])?.len(), 0);
        assert_eq!(
            fs::read_dir(scope.0.join("history.sqlite3.files"))?.count(),
            1
        );
        Ok(())
    }
}
