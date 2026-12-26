//! SPIFFE X.509-SVIDs over TLS (ADR 0093): the SVID, its key and the trust bundle a deployment
//! writes to files, read again when they change, and the rustls configurations of a server that
//! takes a client certificate of one trust domain and of a client that takes one server's SPIFFE
//! ID. It issues no SVID and speaks no Workload API: the deployment provides the files.
//!
//! The binaries build the configurations, call [`Svid::reload`] on their own schedule and read
//! the peer's SPIFFE ID with [`spiffe_id`]; this crate names no runtime.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{ResolvesClientCert, verify_server_cert_signed_by_trust_anchor};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{
    ClientHello, NoServerSessionStorage, ParsedCertificate, ResolvesServerCert,
    WebPkiClientVerifier,
};
use rustls::sign::CertifiedKey;
use rustls::time_provider::{DefaultTimeProvider, TimeProvider};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, RootCertStore,
    ServerConfig, SignatureScheme,
};
use x509_parser::extensions::GeneralName;

/// What a SPIFFE ID begins with.
const SCHEME: &str = "spiffe://";

/// Where a deployment writes a process's X.509-SVID: its certificate chain, leaf first, its
/// private key, and the trust bundle of its trust domain, each PEM.
#[derive(Clone, Debug)]
pub struct SvidFiles {
    /// The SVID's certificate and any intermediates, leaf first.
    pub certificate: PathBuf,
    /// The SVID's private key, PKCS#8, PKCS#1 or SEC1.
    pub key: PathBuf,
    /// The trust domain's CA certificates, which peers' SVIDs chain to.
    pub bundle: PathBuf,
}

/// Why an SVID, its key or its bundle could not be used.
#[derive(Debug)]
pub enum SvidError {
    /// A file could not be read.
    Read(PathBuf, std::io::Error),
    /// A file holds no certificate, or a certificate that is not PEM.
    Certificates(PathBuf),
    /// The key file holds no private key, or one that is not PEM.
    Key(PathBuf),
    /// The key does not match the certificate, or the certificate chain cannot be used.
    Certified(rustls::Error),
    /// The bundle cannot verify certificates: it holds no usable CA certificate.
    Bundle(String),
    /// The SVID does not name exactly one SPIFFE ID.
    SpiffeId(SpiffeIdError),
}

impl fmt::Display for SvidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(path, error) => write!(f, "reading {}: {error}", path.display()),
            Self::Certificates(path) => {
                write!(f, "{} holds no PEM certificate", path.display())
            }
            Self::Key(path) => write!(f, "{} holds no PEM private key", path.display()),
            Self::Certified(error) => write!(f, "the SVID cannot be used: {error}"),
            Self::Bundle(reason) => write!(f, "the trust bundle cannot be used: {reason}"),
            Self::SpiffeId(error) => write!(f, "the SVID's own certificate: {error}"),
        }
    }
}

impl std::error::Error for SvidError {}

/// Why a certificate does not name one SPIFFE ID.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpiffeIdError {
    /// The certificate is not DER X.509.
    Encoding,
    /// The certificate has no URI SAN, or more than one: an X.509-SVID names exactly one
    /// SPIFFE ID (X509-SVID §2).
    UriCount(usize),
    /// Its one URI SAN is not a SPIFFE ID with a trust domain.
    NotSpiffe,
}

impl fmt::Display for SpiffeIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encoding => f.write_str("the certificate is not DER X.509"),
            Self::UriCount(count) => write!(
                f,
                "an X.509-SVID has exactly one URI SAN, and this certificate has {count}"
            ),
            Self::NotSpiffe => f.write_str("the certificate's URI SAN is not a SPIFFE ID"),
        }
    }
}

impl std::error::Error for SpiffeIdError {}

/// The SPIFFE ID the X.509-SVID `certificate` names: its one URI SAN, which begins with
/// `spiffe://` and a trust domain. A certificate with no URI SAN or more than one names none.
///
/// # Errors
///
/// [`SpiffeIdError`] where the certificate does not name one.
pub fn spiffe_id(certificate: &CertificateDer<'_>) -> Result<String, SpiffeIdError> {
    let (_, parsed) = x509_parser::parse_x509_certificate(certificate.as_ref())
        .map_err(|_| SpiffeIdError::Encoding)?;
    let names = parsed
        .subject_alternative_name()
        .map_err(|_| SpiffeIdError::Encoding)?
        .map(|extension| extension.value.general_names.clone())
        .unwrap_or_default();
    let uris: Vec<&str> = names
        .iter()
        .filter_map(|name| {
            if let GeneralName::URI(uri) = name {
                Some(*uri)
            } else {
                None
            }
        })
        .collect();
    let [uri] = uris.as_slice() else {
        return Err(SpiffeIdError::UriCount(uris.len()));
    };
    if trust_domain(uri).is_none() {
        return Err(SpiffeIdError::NotSpiffe);
    }
    Ok((*uri).to_owned())
}

/// The trust domain of the SPIFFE ID `id`: what follows `spiffe://` up to the path; `None` where
/// `id` does not begin with `spiffe://` or its trust domain is empty or holds a character other
/// than a lowercase letter, a digit, `.`, `-` and `_` (SPIFFE-ID §2.1).
#[must_use]
pub fn trust_domain(id: &str) -> Option<&str> {
    let rest = id.strip_prefix(SCHEME)?;
    let domain = rest.split('/').next().unwrap_or_default();
    let valid = !domain.is_empty()
        && domain.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || ".-_".contains(character)
        });
    valid.then_some(domain)
}

/// What the SVID files held when they were last read and could be used.
struct Loaded {
    /// The three files' bytes, to tell a change.
    read: [Vec<u8>; 3],
    /// The SVID and its key, presented to peers.
    key: Arc<CertifiedKey>,
    /// The bundle, which a peer's certificate chains to.
    roots: Arc<RootCertStore>,
    /// Verifies a client's certificate chain to the bundle.
    clients: Arc<dyn ClientCertVerifier>,
    /// The SPIFFE ID the SVID names.
    id: String,
}

/// A process's own X.509-SVID, its key and its trust bundle, read from [`SvidFiles`] and read
/// again by [`Svid::reload`]. Connections made after a reload present the new SVID and verify
/// with the new bundle; connections already open keep theirs.
pub struct Svid {
    files: SvidFiles,
    provider: Arc<CryptoProvider>,
    current: RwLock<Arc<Loaded>>,
}

impl fmt::Debug for Svid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Svid")
            .field("files", &self.files)
            .field("id", &self.current().id)
            .finish_non_exhaustive()
    }
}

fn read(path: &Path) -> Result<Vec<u8>, SvidError> {
    std::fs::read(path).map_err(|error| SvidError::Read(path.to_owned(), error))
}

fn certificates(path: &Path, bytes: &[u8]) -> Result<Vec<CertificateDer<'static>>, SvidError> {
    let certificates = CertificateDer::pem_slice_iter(bytes)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| SvidError::Certificates(path.to_owned()))?;
    if certificates.is_empty() {
        return Err(SvidError::Certificates(path.to_owned()));
    }
    Ok(certificates)
}

impl Loaded {
    fn parse(
        files: &SvidFiles,
        read: [Vec<u8>; 3],
        provider: &Arc<CryptoProvider>,
    ) -> Result<Self, SvidError> {
        let [certificate, key, bundle] = &read;
        let chain = certificates(&files.certificate, certificate)?;
        let private =
            PrivateKeyDer::from_pem_slice(key).map_err(|_| SvidError::Key(files.key.clone()))?;
        let id = chain
            .first()
            .ok_or_else(|| SvidError::Certificates(files.certificate.clone()))
            .and_then(|leaf| spiffe_id(leaf).map_err(SvidError::SpiffeId))?;
        let key = CertifiedKey::from_der(chain, private, provider).map_err(SvidError::Certified)?;
        let mut roots = RootCertStore::empty();
        for authority in certificates(&files.bundle, bundle)? {
            roots
                .add(authority)
                .map_err(|error| SvidError::Bundle(error.to_string()))?;
        }
        let roots = Arc::new(roots);
        let clients =
            WebPkiClientVerifier::builder_with_provider(Arc::clone(&roots), Arc::clone(provider))
                .build()
                .map_err(|error| SvidError::Bundle(error.to_string()))?;
        Ok(Self {
            read,
            key: Arc::new(key),
            roots,
            clients,
            id,
        })
    }
}

impl Svid {
    /// The SVID `files` hold, with the cryptography of aws-lc-rs.
    ///
    /// # Errors
    ///
    /// [`SvidError`] where a file cannot be read, or what it holds cannot be used.
    pub fn load(files: SvidFiles) -> Result<Arc<Self>, SvidError> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let loaded = Loaded::parse(&files, Self::read_files(&files)?, &provider)?;
        Ok(Arc::new(Self {
            files,
            provider,
            current: RwLock::new(Arc::new(loaded)),
        }))
    }

    /// Reads the files again, and uses what they hold from now on where it changed. Answers
    /// whether it changed. Where what they hold cannot be used, as while a deployment has written
    /// one file and not yet the others, the SVID read before stays in use.
    ///
    /// # Errors
    ///
    /// [`SvidError`] where a file cannot be read, or what it holds now cannot be used.
    pub fn reload(&self) -> Result<bool, SvidError> {
        let read = Self::read_files(&self.files)?;
        if read == self.current().read {
            return Ok(false);
        }
        let loaded = Loaded::parse(&self.files, read, &self.provider)?;
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(loaded);
        Ok(true)
    }

    /// The SPIFFE ID the SVID in use names.
    #[must_use]
    pub fn id(&self) -> String {
        self.current().id.clone()
    }

    fn read_files(files: &SvidFiles) -> Result<[Vec<u8>; 3], SvidError> {
        Ok([
            read(&files.certificate)?,
            read(&files.key)?,
            read(&files.bundle)?,
        ])
    }

    fn current(&self) -> Arc<Loaded> {
        Arc::clone(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Presents the SVID in use, to a client or a server.
#[derive(Debug)]
struct Presenting(Arc<Svid>);

impl ResolvesServerCert for Presenting {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0.current().key))
    }
}

impl ResolvesClientCert for Presenting {
    fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0.current().key))
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// The certificate error of an SVID whose SPIFFE ID is not the one taken.
fn refused() -> rustls::Error {
    rustls::Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
}

fn unusable(error: SpiffeIdError) -> rustls::Error {
    match error {
        SpiffeIdError::Encoding => rustls::Error::InvalidCertificate(CertificateError::BadEncoding),
        SpiffeIdError::UriCount(_) | SpiffeIdError::NotSpiffe => refused(),
    }
}

/// Takes a client certificate that chains to the bundle in use and names one SPIFFE ID of the
/// trust domain, and no other; a client without one is refused.
#[derive(Debug)]
struct TrustDomainClients {
    svid: Arc<Svid>,
    trust_domain: String,
}

impl ClientCertVerifier for TrustDomainClients {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.svid
            .current()
            .clients
            .verify_client_cert(end_entity, intermediates, now)?;
        let id = spiffe_id(end_entity).map_err(unusable)?;
        if trust_domain(&id) == Some(self.trust_domain.as_str()) {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(refused())
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.svid.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.svid.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.svid
            .provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Takes the server certificate that chains to the bundle in use and names the one SPIFFE ID
/// configured; the name the client dialled is not compared, since an SVID names no host.
#[derive(Debug)]
struct OneServer {
    svid: Arc<Svid>,
    id: String,
}

impl ServerCertVerifier for OneServer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let parsed = ParsedCertificate::try_from(end_entity)?;
        verify_server_cert_signed_by_trust_anchor(
            &parsed,
            &self.svid.current().roots,
            intermediates,
            now,
            self.svid.provider.signature_verification_algorithms.all,
        )?;
        if spiffe_id(end_entity).map_err(unusable)? == self.id {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(refused())
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.svid.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.svid.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.svid
            .provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The configuration of a server that presents `svid` and takes only a client presenting an
/// X.509-SVID of `trust_domain` that chains to `svid`'s bundle: a client with no certificate,
/// another trust domain's, an expired one or one naming no single SPIFFE ID is refused in the
/// handshake. It follows [`Svid::reload`].
///
/// # Errors
///
/// [`rustls::Error`] where the cryptography offers no protocol version rustls deems safe.
pub fn server_config(svid: &Arc<Svid>, trust_domain: &str) -> Result<ServerConfig, rustls::Error> {
    server_config_at(svid, trust_domain, Arc::new(DefaultTimeProvider))
}

/// [`server_config`] on the clock `time`.
fn server_config_at(
    svid: &Arc<Svid>,
    trust_domain: &str,
    time: Arc<dyn TimeProvider>,
) -> Result<ServerConfig, rustls::Error> {
    ServerConfig::builder_with_details(Arc::clone(&svid.provider), time)
        .with_safe_default_protocol_versions()
        .map(|builder| {
            let mut config = builder
                .with_client_cert_verifier(Arc::new(TrustDomainClients {
                    svid: Arc::clone(svid),
                    trust_domain: trust_domain.to_owned(),
                }))
                .with_cert_resolver(Arc::new(Presenting(Arc::clone(svid))));
            // A resumed session skips the client's certificate, so it would outlive its expiry
            // and the bundle it chained to: every connection is a full handshake.
            config.session_storage = Arc::new(NoServerSessionStorage {});
            config.send_tls13_tickets = 0;
            config
        })
}

/// The configuration of a client that presents `svid` and takes only a server presenting the
/// X.509-SVID naming `server`, chained to `svid`'s bundle. It follows [`Svid::reload`].
///
/// # Errors
///
/// [`rustls::Error`] where the cryptography offers no protocol version rustls deems safe.
pub fn client_config(svid: &Arc<Svid>, server: &str) -> Result<ClientConfig, rustls::Error> {
    let mut config = ClientConfig::builder_with_provider(Arc::clone(&svid.provider))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(OneServer {
            svid: Arc::clone(svid),
            id: server.to_owned(),
        }))
        .with_client_cert_resolver(Arc::new(Presenting(Arc::clone(svid))));
    // As the server's: a resumed session would skip the server's certificate.
    config.resumption = Resumption::disabled();
    Ok(config)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use test_support::tls::{Authority, Svid as SvidPem};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc;
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    use super::*;

    const SERVER: &str = "spiffe://prod.example/ns/codehub/sa/runner-api";
    const RUNNER: &str = "spiffe://prod.example/ns/ci/sa/runner";

    static NEXT: AtomicU32 = AtomicU32::new(0);

    /// A directory of its own for one SVID's files.
    fn directory() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "spiffe-tls-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    /// Writes `svid` and `authority`'s certificate as its bundle into `directory`.
    fn write(directory: &Path, svid: &SvidPem, authority: &Authority) -> SvidFiles {
        let files = SvidFiles {
            certificate: directory.join("tls.crt"),
            key: directory.join("tls.key"),
            bundle: directory.join("ca.crt"),
        };
        std::fs::write(&files.certificate, &svid.certificate).unwrap();
        std::fs::write(&files.key, &svid.key).unwrap();
        std::fs::write(&files.bundle, authority.pem()).unwrap();
        files
    }

    fn svid(svid: &SvidPem, authority: &Authority) -> Arc<Svid> {
        Svid::load(write(&directory(), svid, authority)).unwrap()
    }

    /// A server on the loopback address taking clients of `prod.example` with `config`, which
    /// reports what each handshake ended in, and writes the client's SPIFFE ID as a line to a
    /// client it took, then echoes each line the client sends.
    async fn serve(
        config: ServerConfig,
    ) -> (String, mpsc::UnboundedReceiver<Result<String, String>>) {
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (sender, receiver) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let acceptor = acceptor.clone();
                let sender = sender.clone();
                tokio::spawn(async move {
                    let mut stream = match acceptor.accept(socket).await {
                        Ok(stream) => stream,
                        Err(error) => {
                            let _ = sender.send(Err(error.to_string()));
                            return;
                        }
                    };
                    let peer = stream
                        .get_ref()
                        .1
                        .peer_certificates()
                        .and_then(|chain| chain.first())
                        .map(|leaf| spiffe_id(leaf).unwrap())
                        .unwrap();
                    let _ = sender.send(Ok(peer.clone()));
                    stream
                        .write_all(format!("{peer}\n").as_bytes())
                        .await
                        .unwrap();
                    let (reading, mut writing) = tokio::io::split(stream);
                    let mut lines = BufReader::new(reading).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        writing
                            .write_all(format!("{line}\n").as_bytes())
                            .await
                            .unwrap();
                    }
                });
            }
        });
        (address, receiver)
    }

    /// A connection to `address` with `config`, and the line the server greets it with; `Err`
    /// where the handshake or the greeting fails.
    async fn connect(
        address: &str,
        config: ClientConfig,
    ) -> Result<(String, tokio_rustls::client::TlsStream<TcpStream>), String> {
        let socket = TcpStream::connect(address).await.unwrap();
        let mut stream = TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from("localhost").unwrap(), socket)
            .await
            .map_err(|error| error.to_string())?;
        let greeting = line(&mut stream).await?;
        Ok((greeting, stream))
    }

    async fn line(
        stream: &mut tokio_rustls::client::TlsStream<TcpStream>,
    ) -> Result<String, String> {
        let mut reader = BufReader::new(stream);
        let mut text = String::new();
        let read = reader
            .read_line(&mut text)
            .await
            .map_err(|error| error.to_string())?;
        if read == 0 {
            return Err("the server closed the connection".to_owned());
        }
        Ok(text.trim_end().to_owned())
    }

    /// A client configuration that takes the server `server` names, with no certificate yet.
    fn trusting(
        server: &Arc<Svid>,
    ) -> rustls::ConfigBuilder<ClientConfig, rustls::client::WantsClientCert> {
        ClientConfig::builder_with_provider(Arc::clone(&server.provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(OneServer {
                svid: Arc::clone(server),
                id: server.id(),
            }))
    }

    /// A client configuration that presents `certificate` as it is, whatever it names, and takes
    /// the server `server` names.
    fn presenting(certificate: &SvidPem, server: &Arc<Svid>) -> ClientConfig {
        trusting(server)
            .with_client_auth_cert(
                vec![CertificateDer::from_pem_slice(certificate.certificate.as_bytes()).unwrap()],
                PrivateKeyDer::from_pem_slice(certificate.key.as_bytes()).unwrap(),
            )
            .unwrap()
    }

    /// The server's report of the handshake it last ended.
    async fn ended(
        reports: &mut mpsc::UnboundedReceiver<Result<String, String>>,
    ) -> Result<String, String> {
        reports.recv().await.unwrap()
    }

    #[test]
    fn a_certificate_names_its_one_uri_san_as_its_spiffe_id() {
        let authority = Authority::new("prod.example");
        let der =
            |pem: &SvidPem| CertificateDer::from_pem_slice(pem.certificate.as_bytes()).unwrap();
        assert_eq!(
            spiffe_id(&der(&authority.svid(&[RUNNER]))),
            Ok(RUNNER.to_owned())
        );
        assert_eq!(
            spiffe_id(&der(&authority.svid(&[]))),
            Err(SpiffeIdError::UriCount(0))
        );
        assert_eq!(
            spiffe_id(&der(&authority.svid(&[RUNNER, SERVER]))),
            Err(SpiffeIdError::UriCount(2))
        );
        assert_eq!(
            spiffe_id(&der(&authority.svid(&["https://prod.example/runner"]))),
            Err(SpiffeIdError::NotSpiffe)
        );
    }

    #[test]
    fn a_trust_domain_is_the_spiffe_ids_authority_in_lowercase() {
        assert_eq!(trust_domain(RUNNER), Some("prod.example"));
        assert_eq!(trust_domain("spiffe://prod.example"), Some("prod.example"));
        assert_eq!(trust_domain("spiffe://Prod.example/runner"), None);
        assert_eq!(trust_domain("spiffe:///runner"), None);
        assert_eq!(trust_domain("https://prod.example/runner"), None);
    }

    #[tokio::test]
    async fn a_runner_of_the_trust_domain_meets_the_server_it_was_told_of() {
        let authority = Authority::new("prod.example");
        let server = svid(&authority.svid(&[SERVER]), &authority);
        let runner = svid(&authority.svid(&[RUNNER]), &authority);
        assert_eq!(server.id(), SERVER);
        let (address, mut reports) = serve(server_config(&server, "prod.example").unwrap()).await;

        let (greeting, _) = connect(&address, client_config(&runner, SERVER).unwrap())
            .await
            .unwrap();

        assert_eq!(greeting, RUNNER);
        assert_eq!(ended(&mut reports).await, Ok(RUNNER.to_owned()));
    }

    #[tokio::test]
    async fn the_server_refuses_a_client_that_is_not_one_svid_of_its_trust_domain() {
        let authority = Authority::new("prod.example");
        let elsewhere = Authority::new("other.example");
        let server = svid(&authority.svid(&[SERVER]), &authority);
        let (address, mut reports) = serve(server_config(&server, "prod.example").unwrap()).await;
        let other = "spiffe://other.example/ns/ci/sa/runner";
        let refused = [
            ("another trust domain's bundle", elsewhere.svid(&[other])),
            ("another trust domain's ID", authority.svid(&[other])),
            ("an expired certificate", authority.expired_svid(RUNNER)),
            ("two URI SANs", authority.svid(&[RUNNER, SERVER])),
            ("no URI SAN", authority.svid(&[])),
        ];
        for (case, client) in &refused {
            let connected = connect(&address, presenting(client, &server)).await;
            assert!(connected.is_err(), "{case}");
            assert!(ended(&mut reports).await.is_err(), "{case}");
        }
        let anonymous = trusting(&server).with_no_client_auth();
        assert!(connect(&address, anonymous).await.is_err());
        assert!(ended(&mut reports).await.is_err());
        // The control: a runner of the trust domain, from the same server, is taken.
        let runner = svid(&authority.svid(&[RUNNER]), &authority);
        assert!(
            connect(&address, client_config(&runner, SERVER).unwrap())
                .await
                .is_ok()
        );
        assert_eq!(ended(&mut reports).await, Ok(RUNNER.to_owned()));
    }

    #[tokio::test]
    async fn the_runner_refuses_a_server_other_than_the_one_it_was_told_of() {
        let authority = Authority::new("prod.example");
        let impostor = svid(
            &authority.svid(&["spiffe://prod.example/ns/ci/sa/impostor"]),
            &authority,
        );
        let runner = svid(&authority.svid(&[RUNNER]), &authority);
        let (address, _reports) = serve(server_config(&impostor, "prod.example").unwrap()).await;

        assert!(
            connect(&address, client_config(&runner, SERVER).unwrap())
                .await
                .is_err()
        );
        // The control: told of the server it reached, the same runner meets it.
        let told = "spiffe://prod.example/ns/ci/sa/impostor";
        assert!(
            connect(&address, client_config(&runner, told).unwrap())
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn a_rotated_svid_is_taken_for_new_connections_and_open_ones_go_on() {
        let first = Authority::new("prod.example");
        let directory = directory();
        let files = write(&directory, &first.svid(&[SERVER]), &first);
        let server = Svid::load(files.clone()).unwrap();
        let runner = svid(&first.svid(&[RUNNER]), &first);
        let (address, mut reports) = serve(server_config(&server, "prod.example").unwrap()).await;
        let (_, mut open) = connect(&address, client_config(&runner, SERVER).unwrap())
            .await
            .unwrap();
        ended(&mut reports).await.unwrap();
        assert!(!server.reload().unwrap());

        // The trust domain's authority changes, as when its CA is rotated: the server takes the
        // new SVID and bundle, and a runner still on the old ones is refused from then on.
        let second = Authority::new("prod.example");
        write(&directory, &second.svid(&[SERVER]), &second);
        assert!(server.reload().unwrap());

        open.write_all(b"still here\n").await.unwrap();
        assert_eq!(line(&mut open).await, Ok("still here".to_owned()));
        assert!(
            connect(&address, client_config(&runner, SERVER).unwrap())
                .await
                .is_err()
        );
        ended(&mut reports).await.unwrap_err();
        let rotated = svid(&second.svid(&[RUNNER]), &second);
        assert!(
            connect(&address, client_config(&rotated, SERVER).unwrap())
                .await
                .is_ok()
        );
        assert_eq!(ended(&mut reports).await, Ok(RUNNER.to_owned()));
    }

    /// A clock that stands where it is set.
    #[derive(Debug)]
    struct Set(std::sync::atomic::AtomicU64);

    impl rustls::time_provider::TimeProvider for Set {
        fn current_time(&self) -> Option<UnixTime> {
            Some(UnixTime::since_unix_epoch(std::time::Duration::from_secs(
                self.0.load(Ordering::Relaxed),
            )))
        }
    }

    /// A connection to `address` with the configuration `config`, shared with earlier ones.
    async fn reconnect(address: &str, config: &Arc<ClientConfig>) -> Result<String, String> {
        let socket = TcpStream::connect(address).await.unwrap();
        let mut stream = TlsConnector::from(Arc::clone(config))
            .connect(ServerName::try_from("localhost").unwrap(), socket)
            .await
            .map_err(|error| error.to_string())?;
        line(&mut stream).await
    }

    #[tokio::test]
    async fn a_client_whose_certificate_expired_is_refused_on_its_next_connection() {
        let authority = Authority::new("prod.example");
        let server = svid(&authority.svid(&[SERVER]), &authority);
        let runner = svid(&authority.svid(&[RUNNER]), &authority);
        let clock = Arc::new(Set(std::sync::atomic::AtomicU64::new(
            UnixTime::now().as_secs(),
        )));
        let config = server_config_at(&server, "prod.example", clock.clone()).unwrap();
        let (address, mut reports) = serve(config).await;
        let client = Arc::new(client_config(&runner, SERVER).unwrap());
        assert_eq!(reconnect(&address, &client).await, Ok(RUNNER.to_owned()));
        ended(&mut reports).await.unwrap();

        // Past the certificate's validity, which ends in 4096.
        clock.0.store(70_000_000_000, Ordering::Relaxed);

        assert!(reconnect(&address, &client).await.is_err());
        ended(&mut reports).await.unwrap_err();
    }

    #[tokio::test]
    async fn a_client_of_the_authority_rotated_away_is_refused_on_its_next_connection() {
        let first = Authority::new("prod.example");
        let directory = directory();
        let server = Svid::load(write(&directory, &first.svid(&[SERVER]), &first)).unwrap();
        let runner = svid(&first.svid(&[RUNNER]), &first);
        let (address, mut reports) = serve(server_config(&server, "prod.example").unwrap()).await;
        let client = Arc::new(client_config(&runner, SERVER).unwrap());
        assert_eq!(reconnect(&address, &client).await, Ok(RUNNER.to_owned()));
        ended(&mut reports).await.unwrap();

        let second = Authority::new("prod.example");
        write(&directory, &second.svid(&[SERVER]), &second);
        assert!(server.reload().unwrap());

        assert!(reconnect(&address, &client).await.is_err());
        ended(&mut reports).await.unwrap_err();
    }

    #[test]
    fn files_that_cannot_be_used_leave_the_svid_read_before_in_use() {
        let authority = Authority::new("prod.example");
        let directory = directory();
        let files = write(&directory, &authority.svid(&[SERVER]), &authority);
        let server = Svid::load(files.clone()).unwrap();
        // A new certificate written before its key: the key no longer matches it.
        let next = authority.svid(&["spiffe://prod.example/ns/codehub/sa/next"]);
        std::fs::write(&files.certificate, &next.certificate).unwrap();

        assert!(matches!(server.reload(), Err(SvidError::Certified(_))));
        assert_eq!(server.id(), SERVER);
        // The control: once the key is written too, the new SVID is in use.
        std::fs::write(&files.key, &next.key).unwrap();
        assert!(server.reload().unwrap());
        assert_eq!(server.id(), "spiffe://prod.example/ns/codehub/sa/next");
    }
}
