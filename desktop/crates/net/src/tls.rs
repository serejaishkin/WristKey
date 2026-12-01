use crate::identity::{fingerprint_of, Identity};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerifier, ServerCertVerified};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, Error as TlsError, SignatureScheme};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wristkey_core::transport::{encode, FrameError, FrameReader, Msg};

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("tls: {0}")]
    Tls(String),
    #[error("frame: {0:?}")]
    Frame(FrameError),
    #[error("peer fingerprint not allowed")]
    NotAllowed,
    #[error("connection closed")]
    Closed,
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

// ---- server side: accept any well-formed self-signed client cert; the fingerprint is
// checked right after the handshake against the pinned set (pairing adds to that set). ----

#[derive(Debug)]
struct AcceptAnyClient(Arc<CryptoProvider>);

impl ClientCertVerifier for AcceptAnyClient {
    fn root_hint_subjects(&self) -> &[DistinguishedName] { &[] }
    fn verify_client_cert(&self, _e: &CertificateDer<'_>, _i: &[CertificateDer<'_>], _n: UnixTime) -> Result<ClientCertVerified, TlsError> {
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> { self.0.signature_verification_algorithms.supported_schemes() }
}

// ---- client side: trust exactly one server certificate fingerprint ----

#[derive(Debug)]
struct PinnedServer { fingerprint: String, provider: Arc<CryptoProvider> }

impl ServerCertVerifier for PinnedServer {
    fn verify_server_cert(&self, end: &CertificateDer<'_>, _i: &[CertificateDer<'_>], _n: &ServerName<'_>, _o: &[u8], _t: UnixTime) -> Result<ServerCertVerified, TlsError> {
        if fingerprint_of(end.as_ref()) == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::General("server fingerprint mismatch".into()))
        }
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> { self.provider.signature_verification_algorithms.supported_schemes() }
}

/// Pairing only: accept any server certificate; the pairing proof (bound to the fingerprint)
/// is what authenticates it.
#[derive(Debug)]
struct AnyServer { provider: Arc<CryptoProvider>, seen: std::sync::Mutex<Option<String>> }

impl ServerCertVerifier for AnyServer {
    fn verify_server_cert(&self, end: &CertificateDer<'_>, _i: &[CertificateDer<'_>], _n: &ServerName<'_>, _o: &[u8], _t: UnixTime) -> Result<ServerCertVerified, TlsError> {
        *self.seen.lock().unwrap() = Some(fingerprint_of(end.as_ref()));
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> { self.provider.signature_verification_algorithms.supported_schemes() }
}

fn key_of(id: &Identity) -> PrivateKeyDer<'static> {
    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(id.key_der.clone()))
}

/// Any bidirectional byte stream (TLS, an RFCOMM bridge, a test duplex).
pub trait AsyncStream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> AsyncStream for T {}
pub type BoxStream = Box<dyn AsyncStream>;

/// A framed, authenticated link.
pub struct Conn<S> {
    stream: S,
    reader: FrameReader,
    peer_fp: String,
}

impl<S: AsyncStream + 'static> Conn<S> {
    /// Wrap an already-authenticated stream (`peer` is a label: fingerprint or Bluetooth address).
    pub fn from_stream(stream: S, peer: &str) -> Self {
        Conn { stream, reader: FrameReader::default(), peer_fp: peer.to_string() }
    }

    /// Erase the stream type so different transports can share one hub.
    pub fn boxed(self) -> Conn<BoxStream> {
        Conn { stream: Box::new(self.stream), reader: self.reader, peer_fp: self.peer_fp }
    }
}

impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> Conn<S> {
    pub fn peer_fingerprint(&self) -> &str { &self.peer_fp }

    pub async fn send(&mut self, msg: &Msg) -> Result<(), NetError> {
        let bytes = encode(msg).map_err(NetError::Frame)?;
        self.stream.write_all(&bytes).await?;
        self.stream.flush().await?;
        Ok(())
    }

    pub async fn recv(&mut self) -> Result<Msg, NetError> {
        loop {
            if let Some(m) = self.reader.next().map_err(NetError::Frame)? { return Ok(m); }
            let mut buf = [0u8; 4096];
            let n = self.stream.read(&mut buf).await?;
            if n == 0 { return Err(NetError::Closed); }
            self.reader.push(&buf[..n]);
        }
    }
}

pub struct WifiServer {
    listener: TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
    allow: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl WifiServer {
    pub async fn bind(addr: &str, id: &Identity, allow: Arc<dyn Fn(&str) -> bool + Send + Sync>) -> Result<Self, NetError> {
        let p = provider();
        let cfg = rustls::ServerConfig::builder_with_provider(p.clone())
            .with_safe_default_protocol_versions().map_err(|e| NetError::Tls(e.to_string()))?
            .with_client_cert_verifier(Arc::new(AcceptAnyClient(p)))
            .with_single_cert(vec![CertificateDer::from(id.cert_der.clone())], key_of(id))
            .map_err(|e| NetError::Tls(e.to_string()))?;
        Ok(Self { listener: TcpListener::bind(addr).await?, acceptor: tokio_rustls::TlsAcceptor::from(Arc::new(cfg)), allow })
    }

    pub fn local_addr(&self) -> SocketAddr { self.listener.local_addr().expect("bound") }

    /// Accept one connection: TLS handshake, then fingerprint check. The flag says whether the
    /// client certificate is already paired (`allow`); unpaired clients may only try to pair.
    pub async fn accept(&self) -> Result<(Conn<tokio_rustls::server::TlsStream<TcpStream>>, bool), NetError> {
        let (tcp, _peer) = self.listener.accept().await?;
        let tls = self.acceptor.accept(tcp).await?;
        let fp = tls.get_ref().1.peer_certificates()
            .and_then(|c| c.first()).map(|c| fingerprint_of(c.as_ref())).ok_or(NetError::NotAllowed)?;
        let trusted = (self.allow)(&fp);
        Ok((Conn { stream: tls, reader: FrameReader::default(), peer_fp: fp }, trusted))
    }
}

/// Watch/test side: connect with our identity, trusting only `server_fingerprint`.
pub async fn connect(addr: &str, id: &Identity, server_fingerprint: &str) -> Result<Conn<tokio_rustls::client::TlsStream<TcpStream>>, NetError> {
    let p = provider();
    let cfg = rustls::ClientConfig::builder_with_provider(p.clone())
        .with_safe_default_protocol_versions().map_err(|e| NetError::Tls(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedServer { fingerprint: server_fingerprint.to_string(), provider: p }))
        .with_client_auth_cert(vec![CertificateDer::from(id.cert_der.clone())], key_of(id))
        .map_err(|e| NetError::Tls(e.to_string()))?;
    let tcp = TcpStream::connect(addr).await?;
    let name = ServerName::try_from("wristkey-pc").map_err(|e| NetError::Tls(e.to_string()))?;
    let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await?;
    Ok(Conn { stream: tls, reader: FrameReader::default(), peer_fp: server_fingerprint.to_string() })
}

/// Watch/test side, pairing only: connect without a pinned fingerprint and return the server's
/// certificate fingerprint next to the connection (to be verified with the pairing proof).
pub async fn connect_unpinned(addr: &str, id: &Identity) -> Result<(Conn<tokio_rustls::client::TlsStream<TcpStream>>, String), NetError> {
    let p = provider();
    let verifier = Arc::new(AnyServer { provider: p.clone(), seen: std::sync::Mutex::new(None) });
    let cfg = rustls::ClientConfig::builder_with_provider(p)
        .with_safe_default_protocol_versions().map_err(|e| NetError::Tls(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_client_auth_cert(vec![CertificateDer::from(id.cert_der.clone())], key_of(id))
        .map_err(|e| NetError::Tls(e.to_string()))?;
    let tcp = TcpStream::connect(addr).await?;
    let name = ServerName::try_from("wristkey-pc").map_err(|e| NetError::Tls(e.to_string()))?;
    let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await?;
    let fp = verifier.seen.lock().unwrap().clone().ok_or(NetError::NotAllowed)?;
    Ok((Conn { stream: tls, reader: FrameReader::default(), peer_fp: fp.clone() }, fp))
}
