//! Authenticated local access to the fixed macOS TLS signer.

use std::ffi::{c_char, CStr, CString, OsString};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ring::signature::{self, Ed25519KeyPair, KeyPair};
use rustls::pki_types::SubjectPublicKeyInfoDer;
use rustls::sign::{Signer, SigningKey};
use rustls::{SignatureAlgorithm, SignatureScheme};

use crate::storage::{History, StoredIdentity};
use crate::{Error, Result};

use super::{keychain, protocol_error, Identity};

const ATTESTATION: &[u8] = b"RookieClip macOS identity IPC v1\0";
const MAGIC: [u8; 4] = *b"RCI1";
const PROOF_LEN: usize = 64;
const CDHASH_LEN: usize = 20;
const ACCOUNT_LEN: usize = 64;
const TIMEOUT: Duration = Duration::from_secs(3);
const AUTHORIZATION_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_PAYLOAD: usize = 2048;
const ED25519_SPKI: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];
const ERR_AUTH_FAILED: i32 = -25293;
const ERR_ITEM_NOT_FOUND: i32 = -25300;
const ERR_INTERACTION_NOT_ALLOWED: i32 = -25308;
const ERR_USER_CANCELED: i32 = -128;
const ERR_DECODE: i32 = -26275;

unsafe extern "C" {
    fn rc_identity_configured() -> bool;
    fn rc_identity_config(part: i32, value: *mut c_char, size: usize) -> bool;
    fn rc_identity_proof(proof: *mut u8, size: usize) -> bool;
    fn rc_identity_launch_proof(
        bundled: bool,
        hash: *mut u8,
        hash_size: usize,
        proof: *mut u8,
        proof_size: usize,
    ) -> bool;
    fn rc_identity_install() -> bool;
    fn rc_identity_peer(socket: i32, hash: *mut u8, size: usize) -> bool;
    fn rc_identity_keychain_interaction(allowed: bool) -> bool;
}

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Probe = 1,
    Authorize = 2,
    Create = 3,
    Sign = 4,
}

#[derive(Debug)]
struct Endpoint {
    socket: PathBuf,
    installed: Option<PathBuf>,
    publisher: [u8; 32],
    proof: [u8; PROOF_LEN],
}

impl Endpoint {
    fn new() -> Result<Self> {
        let mut proof = [0; PROOF_LEN];
        if !unsafe { rc_identity_proof(proof.as_mut_ptr(), proof.len()) } {
            return Err(Error::MacIdentityHostUnavailable);
        }
        let public_key = setting(1)?;
        let publisher =
            decode_hex(public_key.as_encoded_bytes()).ok_or(Error::MacIdentityHostUnavailable)?;
        Ok(Self {
            socket: PathBuf::from(setting(0)?).join("service"),
            installed: setting(2).ok().map(PathBuf::from),
            publisher,
            proof,
        })
    }

    fn peer_hash(stream: &UnixStream) -> Result<[u8; CDHASH_LEN]> {
        let mut hash = [0; CDHASH_LEN];
        if !unsafe { rc_identity_peer(stream.as_raw_fd(), hash.as_mut_ptr(), hash.len()) } {
            return Err(Error::MacIdentityHostUnavailable);
        }
        Ok(hash)
    }

    fn authenticate(
        &self,
        hash: &[u8; CDHASH_LEN],
        role: u8,
        proof: &[u8; PROOF_LEN],
    ) -> Result<()> {
        let message = [ATTESTATION, &[role], hash].concat();
        signature::UnparsedPublicKey::new(&signature::ED25519, self.publisher)
            .verify(&message, proof)
            .map_err(|_| Error::MacIdentityHostUnavailable)
    }

    fn connect(&self) -> Result<UnixStream> {
        if let Ok(stream) = UnixStream::connect(&self.socket) {
            return Ok(stream);
        }
        let installed = self
            .installed
            .as_deref()
            .ok_or(Error::MacIdentityHostUnavailable)?;
        if fs::symlink_metadata(installed)
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            self.verify_host(true)?;
            if !unsafe { rc_identity_install() } {
                return Err(Error::MacIdentityHostUnavailable);
            }
        }
        self.verify_host(false)?;
        let mut helper = Command::new(installed.join("Contents/MacOS/rookieclip-identity-host"))
            .current_dir(installed)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Error::MacIdentityHostUnavailable)?;
        let until = Instant::now() + TIMEOUT;
        while Instant::now() < until {
            if let Ok(stream) = UnixStream::connect(&self.socket) {
                thread::spawn(move || {
                    let _ = helper.wait();
                });
                return Ok(stream);
            }
            if helper.try_wait()?.is_some_and(|status| !status.success()) {
                return Err(Error::MacIdentityHostUnavailable);
            }
            thread::sleep(Duration::from_millis(40));
        }
        let _ = helper.kill();
        let _ = helper.wait();
        Err(Error::MacIdentityHostUnavailable)
    }

    fn verify_host(&self, bundled: bool) -> Result<()> {
        let mut hash = [0; CDHASH_LEN];
        let mut proof = [0; PROOF_LEN];
        if !unsafe {
            rc_identity_launch_proof(
                bundled,
                hash.as_mut_ptr(),
                hash.len(),
                proof.as_mut_ptr(),
                proof.len(),
            )
        } {
            return Err(Error::MacIdentityHostUnavailable);
        }
        self.authenticate(&hash, b'H', &proof)
    }

    fn request(&self, operation: Operation, payload: &[u8]) -> Result<Vec<u8>> {
        let mut stream = self.connect()?;
        let hash = Self::peer_hash(&stream)?;
        let timeout = if operation == Operation::Authorize {
            AUTHORIZATION_TIMEOUT
        } else {
            TIMEOUT
        };
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        stream.write_all(&MAGIC)?;
        stream.write_all(&self.proof)?;
        let mut proof = [0; PROOF_LEN];
        stream
            .read_exact(&mut proof)
            .map_err(|_| Error::MacIdentityHostUnavailable)?;
        self.authenticate(&hash, b'H', &proof)?;
        stream.write_all(&[operation as u8])?;
        write_frame(&mut stream, payload)?;
        let mut status = [0; 4];
        stream.read_exact(&mut status)?;
        let reply = read_frame(&mut stream)?;
        match i32::from_be_bytes(status) {
            0 => Ok(reply),
            ERR_AUTH_FAILED | ERR_INTERACTION_NOT_ALLOWED | ERR_USER_CANCELED => {
                Err(Error::MacIdentityAuthorizationRequired)
            }
            status => Err(Error::MacIdentityKeyUnavailable(status)),
        }
    }
}

fn setting(part: i32) -> Result<OsString> {
    let mut buffer = [0; 4096];
    if !unsafe { rc_identity_config(part, buffer.as_mut_ptr(), buffer.len()) } {
        return Err(Error::MacIdentityHostUnavailable);
    }
    let bytes = unsafe { CStr::from_ptr(buffer.as_ptr()) }
        .to_bytes()
        .to_vec();
    Ok(OsString::from_vec(bytes))
}

fn decode_hex<const N: usize>(text: &[u8]) -> Option<[u8; N]> {
    if text.len() != N * 2 {
        return None;
    }
    let mut result = [0; N];
    for (slot, pair) in result.iter_mut().zip(text.as_chunks::<2>().0) {
        let digit = |byte| char::from(byte).to_digit(16).map(|digit| digit as u8);
        *slot = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(result)
}

pub(super) fn configured() -> bool {
    unsafe { rc_identity_configured() }
}

pub(super) fn load(history: &History, authorize: bool) -> Result<Identity> {
    let (certificate, key) = hosted_key(history, authorize)?;
    Identity::with_signer(certificate, Arc::new(key))
}

pub(super) fn check(history: &History) -> Result<()> {
    if !configured() || history.transport_identity()?.is_none() {
        return Err(Error::MacIdentityHostUnavailable);
    }
    let (certificate, key) = hosted_key(history, false)?;
    Identity::with_signer(certificate, Arc::new(key.clone()))?;
    // Use the same restricted signing path as TLS with a fresh transcript hash.
    let mut digest = [0; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut digest)
        .map_err(|_| protocol_error("system randomness unavailable"))?;
    let message = [
        &[0x20; 64][..],
        b"TLS 1.3, client CertificateVerify\0",
        &digest,
    ]
    .concat();
    let signed = key.sign(&message).map_err(io::Error::other)?;
    signature::UnparsedPublicKey::new(&signature::ED25519, &key.spki[ED25519_SPKI.len()..])
        .verify(&message, &signed)
        .map_err(|_| protocol_error("identity host produced an invalid TLS signature"))
}

fn hosted_key(history: &History, authorize: bool) -> Result<(Vec<u8>, HostSigner)> {
    let endpoint = Arc::new(Endpoint::new()?);
    let stored = match history.transport_identity()? {
        Some(stored) => stored,
        None => {
            if !history.paired_peers()?.is_empty() {
                return Err(Error::MacIdentityKeyUnavailable(ERR_ITEM_NOT_FOUND));
            }
            let certificate = endpoint.request(Operation::Create, &[])?;
            history.save_transport_identity(&StoredIdentity {
                protected_key: keychain::account_for(&certificate).as_bytes().to_vec(),
                certificate,
            })?;
            history
                .transport_identity()?
                .ok_or_else(|| protocol_error("local TLS identity was not saved"))?
        }
    };
    let account = keychain::account_for(&stored.certificate);
    if stored.protected_key != account.as_bytes() {
        return Err(protocol_error("invalid macOS TLS identity reference"));
    }
    let public = match endpoint.request(Operation::Probe, account.as_bytes()) {
        Err(Error::MacIdentityAuthorizationRequired) if authorize => {
            endpoint.request(Operation::Authorize, account.as_bytes())?;
            endpoint.request(Operation::Probe, account.as_bytes())?
        }
        result => result?,
    };
    if public.len() != 32 {
        return Err(Error::MacIdentityHostUnavailable);
    }
    let key = HostSigner {
        endpoint,
        account,
        spki: [ED25519_SPKI.as_slice(), &public].concat(),
    };
    Ok((stored.certificate, key))
}

#[derive(Clone, Debug)]
struct HostSigner {
    endpoint: Arc<Endpoint>,
    account: CString,
    spki: Vec<u8>,
}

impl SigningKey for HostSigner {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        offered
            .contains(&SignatureScheme::ED25519)
            .then(|| Box::new(self.clone()) as Box<dyn Signer>)
    }

    fn public_key(&self) -> Option<SubjectPublicKeyInfoDer<'_>> {
        Some(SubjectPublicKeyInfoDer::from(self.spki.as_slice()))
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ED25519
    }
}

impl Signer for HostSigner {
    fn sign(&self, message: &[u8]) -> std::result::Result<Vec<u8>, rustls::Error> {
        let request = [self.account.as_bytes(), message].concat();
        let reply = self
            .endpoint
            .request(Operation::Sign, &request)
            .map_err(|error| rustls::Error::General(error.to_string()))?;
        if reply.len() != PROOF_LEN {
            return Err(rustls::Error::General(
                "invalid identity host signature".into(),
            ));
        }
        Ok(reply)
    }

    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::ED25519
    }
}

fn write_frame(stream: &mut UnixStream, data: &[u8]) -> io::Result<()> {
    if data.len() > MAX_PAYLOAD {
        return Err(io::ErrorKind::InvalidData.into());
    }
    stream.write_all(&(data.len() as u16).to_be_bytes())?;
    stream.write_all(data)
}

fn read_frame(stream: &mut UnixStream) -> io::Result<Vec<u8>> {
    let mut size = [0; 2];
    stream.read_exact(&mut size)?;
    let size = usize::from(u16::from_be_bytes(size));
    if size > MAX_PAYLOAD {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = vec![0; size];
    stream.read_exact(&mut data)?;
    Ok(data)
}

fn certificate_verify(message: &[u8]) -> bool {
    let Some(message) = message.strip_prefix(&[0x20; 64]) else {
        return false;
    };
    [
        b"TLS 1.3, server CertificateVerify\0",
        b"TLS 1.3, client CertificateVerify\0",
    ]
    .into_iter()
    .any(|context| {
        message
            .strip_prefix(context.as_slice())
            .is_some_and(|hash| matches!(hash.len(), 32 | 48))
    })
}

fn process(operation: u8, request: &[u8]) -> std::result::Result<Vec<u8>, i32> {
    if operation == Operation::Create as u8 && request.is_empty() {
        let (certificate, key) = Identity::generate().map_err(|_| ERR_DECODE)?;
        keychain::store_key(&keychain::account_for(&certificate), &key)?;
        return Ok(certificate);
    }
    let (account, message) = request.split_at_checked(ACCOUNT_LEN).ok_or(ERR_DECODE)?;
    if !account
        .iter()
        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(ERR_DECODE);
    }
    let account = CString::new(account).map_err(|_| ERR_DECODE)?;
    if operation == Operation::Authorize as u8 && message.is_empty() {
        if !unsafe { rc_identity_keychain_interaction(true) } {
            return Err(ERR_INTERACTION_NOT_ALLOWED);
        }
        let result = keychain::read_key(&account);
        if !unsafe { rc_identity_keychain_interaction(false) } {
            // Fail closed if Security.framework refuses to restore silent access.
            std::process::exit(1);
        }
        return result.map(|_| Vec::new());
    }
    if operation == Operation::Probe as u8 && message.is_empty() {
        return Ok(load_key(&account)?.public_key().as_ref().to_vec());
    }
    if operation == Operation::Sign as u8 && certificate_verify(message) {
        return Ok(load_key(&account)?.sign(message).as_ref().to_vec());
    }
    Err(ERR_DECODE)
}

fn load_key(account: &CStr) -> std::result::Result<Ed25519KeyPair, i32> {
    let der = keychain::read_key(account)?;
    Ed25519KeyPair::from_pkcs8(&der).map_err(|_| ERR_DECODE)
}

fn serve_request(endpoint: &Endpoint, mut stream: UnixStream) -> Result<()> {
    let hash = Endpoint::peer_hash(&stream)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut magic = [0; MAGIC.len()];
    stream.read_exact(&mut magic)?;
    if magic != MAGIC {
        return Err(io::Error::from(io::ErrorKind::InvalidData).into());
    }
    let mut proof = [0; PROOF_LEN];
    stream.read_exact(&mut proof)?;
    endpoint.authenticate(&hash, b'D', &proof)?;
    stream.write_all(&endpoint.proof)?;
    let mut operation = [0; 1];
    stream.read_exact(&mut operation)?;
    let request = read_frame(&mut stream)?;
    let (status, reply) = match process(operation[0], &request) {
        Ok(reply) => (0, reply),
        Err(status) => (status, Vec::new()),
    };
    stream.write_all(&status.to_be_bytes())?;
    write_frame(&mut stream, &reply)?;
    Ok(())
}

fn private_dir(path: &Path) -> io::Result<()> {
    if let Err(error) = DirBuilder::new().mode(0o700).create(path) {
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

pub fn serve() -> Result<()> {
    let endpoint = Endpoint::new()?;
    if !unsafe { rc_identity_keychain_interaction(false) } {
        return Err(Error::MacIdentityHostUnavailable);
    }
    let directory = endpoint
        .socket
        .parent()
        .ok_or(Error::MacIdentityHostUnavailable)?;
    private_dir(directory)?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(directory.join("owner"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::WouldBlock {
            Ok(())
        } else {
            Err(error.into())
        };
    }
    match fs::remove_file(&endpoint.socket) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let server = UnixListener::bind(&endpoint.socket)?;
    for stream in server.incoming() {
        let _ = serve_request(&endpoint, stream?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::certificate_verify;

    #[test]
    fn signer_only_accepts_tls_13_certificate_verify_messages() {
        let client = [
            &[0x20; 64][..],
            b"TLS 1.3, client CertificateVerify\0",
            &[7; 32],
        ]
        .concat();
        let server = [
            &[0x20; 64][..],
            b"TLS 1.3, server CertificateVerify\0",
            &[7; 48],
        ]
        .concat();
        assert!(certificate_verify(&client));
        assert!(certificate_verify(&server));
        assert!(!certificate_verify(&client[..client.len() - 1]));
        let mut malformed = server;
        malformed[64] = b'X';
        assert!(!certificate_verify(&malformed));
    }
}
