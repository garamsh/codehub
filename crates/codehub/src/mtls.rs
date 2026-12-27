//! The runner API's SPIFFE mTLS listener (ADR 0093, issue #436): TLS connections whose client
//! presented an X.509-SVID of the trust domain, served with the runner's SPIFFE ID beside each
//! request, and the SVID read again from its files while the process runs.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use adapter_http::Workload;
use app::domain::organisation::spiffe::SpiffeId;
use axum::extract::{ConnectInfo, Request};
use axum::middleware::Next;
use axum::response::Response;
use axum::serve::{IncomingStream, Listener};
use clap::Args;
use spiffe_tls::{Svid, SvidFiles};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::{Background, Error};

/// How long a connection has to finish its TLS handshake before it is dropped.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the SVID's files are read again.
const RELOAD_INTERVAL: Duration = Duration::from_secs(10);

/// How many handshaken connections wait for the server to take them.
const ACCEPTED_BACKLOG: usize = 64;

/// The runner API's mTLS listener, bound, and the SVID it presents.
pub(crate) struct Mtls {
    /// Where it listens.
    pub(crate) listen: SocketAddr,
    /// The listener, bound.
    pub(crate) listener: MtlsListener,
    /// Reads the SVID's files again on a schedule.
    pub(crate) reloading: Background,
}

/// The mTLS listener's settings as given, or none where its listener is not.
///
/// # Errors
///
/// [`Error::Spiffe`] where the SVID's files cannot be used, and [`Error::Bind`] where the address
/// cannot be bound.
pub(crate) async fn bind(options: &RunnerMtlsOptions) -> Result<Option<Mtls>, Error> {
    let Some(listen) = options.runner_mtls_listen else {
        return Ok(None);
    };
    let (Some(trust_domain), Some(certificate), Some(key), Some(bundle)) = (
        options.spiffe_trust_domain.as_deref(),
        options.spiffe.spiffe_certificate.clone(),
        options.spiffe.spiffe_key.clone(),
        options.spiffe.spiffe_bundle.clone(),
    ) else {
        return Err(Error::MissingSetting(
            "CODEHUB_SPIFFE_TRUST_DOMAIN, CODEHUB_SPIFFE_CERTIFICATE, CODEHUB_SPIFFE_KEY and \
             CODEHUB_SPIFFE_BUNDLE",
        ));
    };
    let svid = Svid::load(SvidFiles {
        certificate,
        key,
        bundle,
    })
    .map_err(|error| Error::Spiffe(error.to_string()))?;
    let config = spiffe_tls::server_config(&svid, trust_domain)
        .map_err(|error| Error::Spiffe(error.to_string()))?;
    let tcp = TcpListener::bind(listen)
        .await
        .map_err(|error| Error::Bind(listen, error))?;
    let listener =
        MtlsListener::accepting(tcp, TlsAcceptor::from(Arc::new(config))).map_err(Error::Serve)?;
    Ok(Some(Mtls {
        listen: listener.address,
        listener,
        reloading: reloading(svid),
    }))
}

/// Reads `svid`'s files again every [`RELOAD_INTERVAL`], as a background task. Where they cannot
/// be used, the SVID read before stays in use and the failure is logged.
pub(crate) fn reloading(svid: Arc<Svid>) -> Background {
    Box::pin(async move {
        let mut ticks = tokio::time::interval(RELOAD_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            match svid.reload() {
                Ok(true) => tracing::info!(spiffe_id = %svid.id(), "read the SVID again"),
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, "the SVID's files cannot be used; keeping the SVID in use");
                }
            }
        }
    })
}

/// A TLS connection's peer: the SPIFFE ID its X.509-SVID names.
#[derive(Clone, Debug)]
pub(crate) struct Peer {
    /// The SPIFFE ID of the SVID it presented.
    pub(crate) id: SpiffeId,
}

impl axum::extract::connect_info::Connected<IncomingStream<'_, MtlsListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, MtlsListener>) -> Self {
        stream.remote_addr().clone()
    }
}

/// Puts the runner's SPIFFE ID beside each request, where the runner API's extractor takes it in
/// place of a bearer token.
pub(crate) async fn workload(
    ConnectInfo(peer): ConnectInfo<Peer>,
    mut request: Request,
    next: Next,
) -> Response {
    request.extensions_mut().insert(Workload(peer.id));
    next.run(request).await
}

/// Accepts TCP connections and hands the server those whose TLS handshake ended with a client
/// certificate naming a SPIFFE ID. Handshakes run beside each other, each for at most
/// [`HANDSHAKE_TIMEOUT`], so that a slow client holds up no other.
pub(crate) struct MtlsListener {
    address: SocketAddr,
    accepted: mpsc::Receiver<(TlsStream<TcpStream>, Peer)>,
    accepting: tokio::task::JoinHandle<()>,
}

impl MtlsListener {
    /// Starts accepting on `tcp`, handshaking with `acceptor`.
    fn accepting(tcp: TcpListener, acceptor: TlsAcceptor) -> std::io::Result<Self> {
        let address = tcp.local_addr()?;
        let (handshaken, accepted) = mpsc::channel(ACCEPTED_BACKLOG);
        let accepting = tokio::spawn(async move {
            loop {
                let (stream, from) = match tcp.accept().await {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        tracing::warn!(%error, "accepting a runner's connection failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let acceptor = acceptor.clone();
                let handshaken = handshaken.clone();
                tokio::spawn(async move {
                    if let Some(peer) = handshake(&acceptor, stream, from).await {
                        // The server stopping drops the receiver; the connection goes with it.
                        let _ = handshaken.send(peer).await;
                    }
                });
            }
        });
        Ok(Self {
            address,
            accepted,
            accepting,
        })
    }
}

impl Drop for MtlsListener {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

/// Runs the TLS handshake of `stream` from `from`; the connection and its peer where it ended
/// with a client certificate naming a SPIFFE ID, none otherwise.
async fn handshake(
    acceptor: &TlsAcceptor,
    stream: TcpStream,
    from: SocketAddr,
) -> Option<(TlsStream<TcpStream>, Peer)> {
    let stream = match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            tracing::debug!(%error, %from, "a runner's TLS handshake failed");
            return None;
        }
        Err(_) => {
            tracing::debug!(%from, "a runner's TLS handshake timed out");
            return None;
        }
    };
    // The verifier took only a certificate naming one SPIFFE ID of the trust domain; this reads
    // that ID again from the certificate it took.
    let leaf = stream.get_ref().1.peer_certificates()?.first()?;
    let id = spiffe_tls::spiffe_id(leaf).ok()?.parse::<SpiffeId>().ok()?;
    Some((stream, Peer { id }))
}

impl Listener for MtlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = Peer;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.accepted.recv().await {
            Some(accepted) => accepted,
            // The accepting task ends only when aborted, with the listener.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Err(std::io::Error::other(
            "an mTLS listener has no peer of its own; its address is read where it is bound",
        ))
    }
}

/// The runner API over SPIFFE mTLS (ADR 0093, issue #436): a listener of its own that answers only
/// `/v1/runner/`, to runners presenting an X.509-SVID of one trust domain, and the files the
/// deployment writes this process's own SVID to. Off unless its listener is given.
#[derive(Args, Debug, Default)]
pub struct RunnerMtlsOptions {
    /// The address of the runner API's mTLS listener, which answers only `/v1/runner/`, to a
    /// runner presenting an X.509-SVID of `--spiffe-trust-domain`; none where absent.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_MTLS_LISTEN",
        requires_all = ["spiffe_trust_domain", "spiffe_certificate", "spiffe_key", "spiffe_bundle"]
    )]
    pub runner_mtls_listen: Option<SocketAddr>,
    /// Refuses a runner's bearer token on the HTTP listener, so that a runner calls over the mTLS
    /// listener alone. The job API's routes still take a job token there.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_MTLS_ONLY",
        requires = "runner_mtls_listen"
    )]
    pub runner_mtls_only: bool,
    /// The SPIFFE trust domain whose runners the mTLS listener takes, as `example.org`.
    #[arg(long, env = "CODEHUB_SPIFFE_TRUST_DOMAIN", value_parser = trust_domain)]
    pub spiffe_trust_domain: Option<String>,
    #[command(flatten)]
    /// The SVID the listener presents.
    pub spiffe: SpiffeOptions,
}

/// This process's X.509-SVID (ADR 0093), which it presents to the peers it calls or serves over
/// SPIFFE mTLS: the runner API's mTLS listener, and the purge's calls to zot.
#[derive(Args, Clone, Debug, Default)]
pub struct SpiffeOptions {
    /// The file holding this process's X.509-SVID and any intermediates, PEM, leaf first; read
    /// again when it changes.
    #[arg(long, env = "CODEHUB_SPIFFE_CERTIFICATE")]
    pub spiffe_certificate: Option<PathBuf>,
    /// The file holding the X.509-SVID's private key, PEM; read again when it changes.
    #[arg(long, env = "CODEHUB_SPIFFE_KEY")]
    pub spiffe_key: Option<PathBuf>,
    /// The file holding the trust domain's bundle, its CA certificates, PEM, which the SVIDs of
    /// the peers chain to; read again when it changes.
    #[arg(long, env = "CODEHUB_SPIFFE_BUNDLE")]
    pub spiffe_bundle: Option<PathBuf>,
}

/// Parses a SPIFFE trust domain: lowercase letters, digits, `.`, `-` and `_` (SPIFFE-ID §2.1).
fn trust_domain(text: &str) -> Result<String, String> {
    if spiffe_tls::trust_domain(&format!("spiffe://{text}")) == Some(text) {
        Ok(text.to_owned())
    } else {
        Err("a trust domain holds only lowercase letters, digits, '.', '-' and '_'".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    use axum::Extension;
    use axum::routing::post;
    use test_support::tls::Authority;

    use super::*;

    const SERVER: &str = "spiffe://example.org/codehub/runner-api";

    static NEXT: AtomicU32 = AtomicU32::new(0);

    /// A new directory for one test's files.
    fn directory() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "codehub-mtls-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Writes `text` to `name` in `dir`.
    fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    /// An HTTP client presenting the SVID `authority` signs for `id`, taking the server [`SERVER`]
    /// chained to `bundle`.
    fn client(dir: &Path, authority: &Authority, id: &str, bundle: &Path) -> reqwest::Client {
        let svid = authority.svid(&[id]);
        let name = NEXT.fetch_add(1, Ordering::SeqCst);
        let svid = Svid::load(SvidFiles {
            certificate: write(dir, &format!("client-{name}.pem"), &svid.certificate),
            key: write(dir, &format!("client-{name}-key.pem"), &svid.key),
            bundle: bundle.to_owned(),
        })
        .unwrap();
        reqwest::Client::builder()
            .tls_backend_preconfigured(spiffe_tls::client_config(&svid, SERVER).unwrap())
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn the_listener_serves_a_runner_of_its_trust_domain_with_its_spiffe_id_beside_each_request()
     {
        let dir = directory();
        let authority = Authority::new("example.org");
        let bundle = write(&dir, "bundle.pem", &authority.pem());
        let server = authority.svid(&[SERVER]);
        let options = RunnerMtlsOptions {
            runner_mtls_listen: Some("127.0.0.1:0".parse().unwrap()),
            runner_mtls_only: false,
            spiffe_trust_domain: Some("example.org".to_owned()),
            spiffe: SpiffeOptions {
                spiffe_certificate: Some(write(&dir, "server.pem", &server.certificate)),
                spiffe_key: Some(write(&dir, "server-key.pem", &server.key)),
                spiffe_bundle: Some(bundle.clone()),
            },
        };
        let Mtls {
            listen, listener, ..
        } = bind(&options).await.unwrap().unwrap();
        let router = axum::Router::new()
            .route(
                "/v1/runner/who",
                post(|Extension(Workload(id)): Extension<Workload>| async move { id.to_string() }),
            )
            .layer(axum::middleware::from_fn(workload));
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let served = tokio::spawn(crate::serve_until(
            listener,
            router,
            async move {
                let _ = stopped.await;
            },
            Duration::from_secs(1),
        ));
        let url = format!("https://{listen}/v1/runner/who");

        let linux = "spiffe://example.org/runner/linux";
        let answered = client(&dir, &authority, linux, &bundle)
            .post(&url)
            .send()
            .await
            .unwrap();
        assert_eq!(answered.text().await.unwrap(), linux);

        // A runner of another trust domain, and one whose SVID another authority signed, are
        // refused in the handshake.
        let elsewhere = client(&dir, &authority, "spiffe://other.org/runner/linux", &bundle);
        assert!(elsewhere.post(&url).send().await.is_err());
        let stranger = Authority::new("example.org");
        let signed_elsewhere = client(&dir, &stranger, linux, &bundle);
        assert!(signed_elsewhere.post(&url).send().await.is_err());
        // The control: the server answers the same runner again.
        let again = client(&dir, &authority, linux, &bundle)
            .post(&url)
            .send()
            .await
            .unwrap();
        assert_eq!(again.text().await.unwrap(), linux);

        stop.send(()).unwrap();
        served.await.unwrap().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn the_listener_is_off_unless_its_address_is_given() {
        assert!(bind(&RunnerMtlsOptions::default()).await.unwrap().is_none());
    }
}
