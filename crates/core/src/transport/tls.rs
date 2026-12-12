use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{self, CryptoProvider};
#[cfg(any(windows, target_os = "macos", test))]
use rustls::pki_types::PrivateKeyDer;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::ParsedCertificate;
#[cfg(any(windows, target_os = "macos", test))]
use rustls::sign::SigningKey;
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, DistinguishedName,
    Error, ServerConfig, ServerConnection, SignatureScheme, StreamOwned,
};
use sha2::{Digest, Sha256};

use crate::Result;

use super::{protocol_error, Fingerprint, IO_TIMEOUT};

const PEER_NAME: &str = "rookieclip.local";
const PAIR: &[u8] = b"rookieclip/m2/pair";
const TEXT: &[u8] = b"rookieclip/m2/text";
const IMAGE: &[u8] = b"rookieclip/m3/image";
const FILES: &[u8] = b"rookieclip/m4/files";
const SETTINGS: &[u8] = b"rookieclip/settings/1";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Protocol {
    Pair,
    Text,
    Image,
    Files,
    Settings,
}

impl Protocol {
    fn alpn(self) -> &'static [u8] {
        match self {
            Self::Pair => PAIR,
            Self::Text => TEXT,
            Self::Image => IMAGE,
            Self::Files => FILES,
            Self::Settings => SETTINGS,
        }
    }
}

pub struct Identity {
    certified: Arc<CertifiedKey>,
    fingerprint: Fingerprint,
}

impl Identity {
    #[cfg(any(windows, target_os = "macos", test))]
    pub(super) fn generate() -> Result<(Vec<u8>, Vec<u8>)> {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).map_err(io::Error::other)?;
        let certificate = rcgen::CertificateParams::new(vec![PEER_NAME.into()])
            .and_then(|params| params.self_signed(&key))
            .map_err(io::Error::other)?;
        Ok((certificate.der().to_vec(), key.serialize_der()))
    }

    #[cfg(any(windows, target_os = "macos", test))]
    pub(super) fn from_der(certificate: Vec<u8>, key: Vec<u8>) -> Result<Self> {
        let key: PrivateKeyDer<'static> = rustls::pki_types::PrivatePkcs8KeyDer::from(key).into();
        let key = provider()
            .key_provider
            .load_private_key(key)
            .map_err(io::Error::other)?;
        Self::with_signer(certificate, key)
    }

    #[cfg(any(windows, target_os = "macos", test))]
    pub(super) fn with_signer(certificate: Vec<u8>, key: Arc<dyn SigningKey>) -> Result<Self> {
        let certificate = CertificateDer::from(certificate);
        let fingerprint = fingerprint(&certificate).map_err(io::Error::other)?;
        let certified = CertifiedKey::new(vec![certificate], key);
        certified.keys_match().map_err(io::Error::other)?;
        Ok(Self {
            certified: Arc::new(certified),
            fingerprint,
        })
    }

    pub(super) fn fingerprint(&self) -> Fingerprint {
        self.fingerprint
    }
}

fn fingerprint(certificate: &CertificateDer<'_>) -> std::result::Result<Fingerprint, Error> {
    let parsed = ParsedCertificate::try_from(certificate)?;
    Ok(Sha256::digest(parsed.subject_public_key_info().as_ref()).into())
}

#[cfg(test)]
mod signing_tests {
    use super::*;
    use rustls::sign::Signer;
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    #[derive(Debug)]
    struct DelegatedKey(Arc<dyn SigningKey>, Arc<AtomicUsize>);

    #[derive(Debug)]
    struct DelegatedSigner(Box<dyn Signer>, Arc<AtomicUsize>);

    impl SigningKey for DelegatedKey {
        fn choose_scheme(&self, schemes: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
            Some(Box::new(DelegatedSigner(
                self.0.choose_scheme(schemes)?,
                self.1.clone(),
            )))
        }
        fn algorithm(&self) -> rustls::SignatureAlgorithm {
            self.0.algorithm()
        }
        fn public_key(&self) -> Option<rustls::pki_types::SubjectPublicKeyInfoDer<'_>> {
            self.0.public_key()
        }
    }

    impl Signer for DelegatedSigner {
        fn sign(&self, message: &[u8]) -> std::result::Result<Vec<u8>, Error> {
            self.1.fetch_add(1, Ordering::Relaxed);
            self.0.sign(message)
        }
        fn scheme(&self) -> SignatureScheme {
            self.0.scheme()
        }
    }

    #[test]
    fn delegated_key_preserves_pairing_and_signs_both_directions() -> Result<()> {
        let (certificate, private) = Identity::generate()?;
        let legacy = Identity::from_der(certificate.clone(), private.clone())?;
        let private = rustls::pki_types::PrivatePkcs8KeyDer::from(private).into();
        let signer = provider()
            .key_provider
            .load_private_key(private)
            .map_err(io::Error::other)?;
        let calls = Arc::new(AtomicUsize::new(0));
        let hosted =
            Identity::with_signer(certificate, Arc::new(DelegatedKey(signer, calls.clone())))?;
        assert_eq!(hosted.fingerprint(), legacy.fingerprint());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let endpoint = listener.local_addr()?;
        let config = server_config(&hosted, Some(vec![legacy.fingerprint()]))?;
        let worker = thread::spawn(move || -> Result<()> {
            let mut session = server(listener.accept()?.0, config)?;
            let mut packet = [0];
            session.read_exact(&mut packet)?;
            assert_eq!(packet, [42]);
            Ok(())
        });
        let mut session = client(
            TcpStream::connect(endpoint)?,
            &hosted,
            Some(legacy.fingerprint()),
            Protocol::Text,
        )?;
        session.write_all(&[42])?;
        worker.join().unwrap()?;
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        Ok(())
    }
}

/// None is used only by the one-shot PAKE endpoint. The TLS CertificateVerify
/// signature is verified in both modes, and PAKE authenticates the pair session.
#[derive(Debug)]
struct Trust {
    provider: Arc<CryptoProvider>,
    pinned: Option<Vec<Fingerprint>>,
}

impl Trust {
    fn check(&self, certificate: &CertificateDer<'_>) -> std::result::Result<(), Error> {
        let fingerprint = fingerprint(certificate)?;
        match &self.pinned {
            Some(pinned) if !pinned.contains(&fingerprint) => Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            )),
            _ => Ok(()),
        }
    }

    fn verify_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        proof: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        crypto::verify_tls13_signature(
            message,
            cert,
            proof,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

impl ServerCertVerifier for Trust {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, Error> {
        self.check(cert)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        Err(Error::General("RookieClip requires TLS 1.3".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        proof: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        self.verify_signature(message, cert, proof)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

impl ClientCertVerifier for Trust {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> std::result::Result<ClientCertVerified, Error> {
        self.check(cert)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        Err(Error::General("RookieClip requires TLS 1.3".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        proof: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        self.verify_signature(message, cert, proof)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

// M2 selects conventional X25519, as specified in the transport design.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    let mut provider = crypto::ring::default_provider();
    provider.kx_groups = vec![crypto::ring::kx_group::X25519];
    Arc::new(provider)
}

pub(super) fn client(
    socket: TcpStream,
    identity: &Identity,
    pinned: Option<Fingerprint>,
    protocol: Protocol,
) -> Result<Session> {
    let provider = provider();
    let protocol = protocol.alpn();
    let trust = Trust {
        provider: Arc::clone(&provider),
        pinned: pinned.map(|pin| vec![pin]),
    };
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(trust))
        .with_client_cert_resolver(Arc::new(SingleCertAndKey::from(identity.certified.clone())));
    config.alpn_protocols.push(protocol.to_vec());
    config.resumption = rustls::client::Resumption::disabled();
    let connection = ClientConnection::new(
        Arc::new(config),
        ServerName::try_from(PEER_NAME).expect("static valid DNS name"),
    )
    .map_err(io::Error::other)?;
    let mut stream = StreamOwned::new(connection, DeadlineSocket::new(socket));
    stream.conn.complete_io(&mut stream.sock)?;
    check_protocol(stream.conn.alpn_protocol(), protocol)?;
    Ok(Session::Client(stream))
}

pub(super) fn server_config(
    identity: &Identity,
    pinned: Option<Vec<Fingerprint>>,
) -> Result<Arc<ServerConfig>> {
    let provider = provider();
    let protocols: &[&[u8]] = if pinned.is_some() {
        &[TEXT, IMAGE, FILES, SETTINGS]
    } else {
        &[PAIR]
    };
    let trust = Trust {
        provider: Arc::clone(&provider),
        pinned,
    };
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .with_client_cert_verifier(Arc::new(trust))
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(identity.certified.clone())));
    config.alpn_protocols = protocols.iter().map(|protocol| protocol.to_vec()).collect();
    config.send_tls13_tickets = 0;
    Ok(Arc::new(config))
}

pub(super) fn server(socket: TcpStream, config: Arc<ServerConfig>) -> Result<Session> {
    let protocols = config.alpn_protocols.clone();
    let connection = ServerConnection::new(config).map_err(io::Error::other)?;
    let mut stream = StreamOwned::new(connection, DeadlineSocket::new(socket));
    stream.conn.complete_io(&mut stream.sock)?;
    if !protocols
        .iter()
        .any(|protocol| stream.conn.alpn_protocol() == Some(protocol))
    {
        return Err(protocol_error("wrong RookieClip TLS protocol"));
    }
    Ok(Session::Server(stream))
}

fn check_protocol(actual: Option<&[u8]>, expected: &[u8]) -> Result<()> {
    if actual != Some(expected) {
        return Err(protocol_error("wrong RookieClip TLS protocol"));
    }
    Ok(())
}

pub(super) enum Session {
    Client(StreamOwned<ClientConnection, DeadlineSocket>),
    Server(StreamOwned<ServerConnection, DeadlineSocket>),
}

impl Session {
    pub(super) fn protocol(&self) -> Result<Protocol> {
        let alpn = match self {
            Self::Client(stream) => stream.conn.alpn_protocol(),
            Self::Server(stream) => stream.conn.alpn_protocol(),
        };
        match alpn {
            Some(PAIR) => Ok(Protocol::Pair),
            Some(TEXT) => Ok(Protocol::Text),
            Some(IMAGE) => Ok(Protocol::Image),
            Some(FILES) => Ok(Protocol::Files),
            Some(SETTINGS) => Ok(Protocol::Settings),
            _ => Err(protocol_error("wrong RookieClip TLS protocol")),
        }
    }

    pub(super) fn peer(&self) -> Result<Fingerprint> {
        let chain = match self {
            Self::Client(stream) => stream.conn.peer_certificates(),
            Self::Server(stream) => stream.conn.peer_certificates(),
        };
        let cert = chain
            .and_then(|chain| chain.first())
            .ok_or_else(|| protocol_error("missing peer certificate"))?;
        Ok(fingerprint(cert).map_err(io::Error::other)?)
    }

    pub(super) fn channel_binding(&self) -> Result<[u8; 32]> {
        const LABEL: &[u8] = b"EXPORTER-RookieClip-M2-pair";
        Ok(match self {
            Self::Client(stream) => stream.conn.export_keying_material([0; 32], LABEL, None),
            Self::Server(stream) => stream.conn.export_keying_material([0; 32], LABEL, None),
        }
        .map_err(io::Error::other)?)
    }

    pub(super) fn set_deadline(&mut self, timeout: Duration) {
        let socket = match self {
            Self::Client(stream) => &mut stream.sock,
            Self::Server(stream) => &mut stream.sock,
        };
        socket.deadline = Instant::now() + timeout;
    }
}

impl Read for Session {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Client(stream) => stream.read(buffer),
            Self::Server(stream) => stream.read(buffer),
        }
    }
}

impl Write for Session {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        match self {
            Self::Client(stream) => stream.write(buffer),
            Self::Server(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Client(stream) => stream.flush(),
            Self::Server(stream) => stream.flush(),
        }
    }
}

pub(super) struct DeadlineSocket {
    stream: TcpStream,
    deadline: Instant,
}

impl DeadlineSocket {
    fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            deadline: Instant::now() + IO_TIMEOUT,
        }
    }

    fn remaining(&self) -> io::Result<Duration> {
        let wait = self.deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "RookieClip connection timed out",
            ));
        }
        Ok(wait.max(Duration::from_millis(1)))
    }
}

impl Read for DeadlineSocket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(buffer)
    }
}

impl Write for DeadlineSocket {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
