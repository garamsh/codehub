//! Calls to zot over SPIFFE mTLS (ADR 0093, issue #436): the purge presents this process's SVID
//! and takes only zot's, by its exact SPIFFE ID. zot is answered in process over TLS that asks
//! for a client SVID of the trust domain; its catalogue lists nothing, so no layout is read.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use adapter_zot::{Settings, Store, ZotImages};
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::port::driven::registry::registry_token_issuance::{
    GrantedEntry, IssuedToken, RegistryTokenIssuance, TokenIssuanceError,
};
use app::port::driven::registry::repository_images::{Holding, RepositoryImages};
use spiffe_tls::{Svid, SvidFiles};
use test_support::tls::Authority;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

const ZOT: &str = "spiffe://example.org/zot";
const CODEHUB: &str = "spiffe://example.org/codehub";

/// A token zot never reads here.
struct Unread;

#[async_trait::async_trait]
impl RegistryTokenIssuance for Unread {
    async fn issue(
        &self,
        _: &str,
        _: &str,
        _: &[GrantedEntry],
        _: i64,
        _: i64,
    ) -> Result<IssuedToken, TokenIssuanceError> {
        Ok(IssuedToken {
            token: "token".to_owned(),
            expires_in: 300,
        })
    }
}

/// A directory of this test's own for the SVIDs' files.
#[cfg(test)]
fn directory(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("adapter-zot-mtls-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The SVID `authority` signs for `id`, loaded from files in `dir` beside `bundle`.
#[cfg(test)]
fn svid(dir: &Path, authority: &Authority, id: &str, bundle: &Path) -> Arc<Svid> {
    let pem = authority.svid(&[id]);
    let name = id.rsplit('/').next().unwrap();
    let certificate = dir.join(format!("{name}.pem"));
    let key = dir.join(format!("{name}-key.pem"));
    std::fs::write(&certificate, pem.certificate).unwrap();
    std::fs::write(&key, pem.key).unwrap();
    Svid::load(SvidFiles {
        certificate,
        key,
        bundle: bundle.to_owned(),
    })
    .unwrap()
}

/// zot on the loopback address presenting `svid`, taking clients of `example.org`, its catalogue
/// empty; answers its base URL and how many requests it answered.
#[cfg(test)]
async fn zot(svid: &Arc<Svid>) -> (String, Arc<AtomicUsize>) {
    let config = spiffe_tls::server_config(svid, "example.org").unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let answered = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&answered);
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            // A client refused, or refusing zot, abandons the handshake.
            let Ok(stream) = acceptor.accept(socket).await else {
                continue;
            };
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            while stream.read_line(&mut line).await.unwrap_or(0) > 2 {
                line.clear();
            }
            let body = r#"{"repositories":[]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = stream.get_mut().write_all(response.as_bytes()).await;
            let _ = stream.get_mut().shutdown().await;
        }
    });
    (url, answered)
}

/// The images of the zot at `url`, called with `tls`.
#[cfg(test)]
fn images(url: &str, tls: Option<rustls::ClientConfig>) -> Result<ZotImages, String> {
    ZotImages::new(Settings {
        url,
        service: "registry".to_owned(),
        issuance: Arc::new(Unread),
        // Never read: the catalogue lists nothing.
        store: Store {
            endpoint: "http://127.0.0.1:9",
            region: "local",
            bucket: "codehub",
            access_key: "key",
            secret_key: "secret",
        },
        connect: Duration::from_secs(5),
        read: Duration::from_secs(5),
        tls,
    })
    .map_err(|error| error.to_string())
}

#[cfg(test)]
async fn purge(images: &ZotImages) -> bool {
    let organisation: OrganisationName = "acme".parse().unwrap();
    let repository: RepositoryName = "app".parse().unwrap();
    images
        .purge_repository(&organisation, &repository, &|| -> Holding<'_> {
            Box::pin(async { Duration::from_secs(600) })
        })
        .await
        .is_ok()
}

#[tokio::test]
async fn purges_over_mtls_presenting_its_svid_and_taking_only_zots_spiffe_id() {
    let dir = directory("purges");
    let authority = Authority::new("example.org");
    let bundle = dir.join("bundle.pem");
    std::fs::write(&bundle, authority.pem()).unwrap();
    let (url, answered) = zot(&svid(&dir, &authority, ZOT, &bundle)).await;
    let codehub = svid(&dir, &authority, CODEHUB, &bundle);

    let trusting = images(
        &url,
        Some(spiffe_tls::client_config(&codehub, ZOT).unwrap()),
    )
    .unwrap();
    assert!(purge(&trusting).await);
    assert_eq!(answered.load(Ordering::SeqCst), 1);

    // A server presenting another SPIFFE ID than the one given is refused in the handshake.
    let other = images(
        &url,
        Some(spiffe_tls::client_config(&codehub, "spiffe://example.org/other").unwrap()),
    )
    .unwrap();
    assert!(!purge(&other).await);
    // So is a call with no SVID, by zot, and one that takes zot by the default TLS's roots.
    assert!(!purge(&images(&url, None).unwrap()).await);
    assert_eq!(answered.load(Ordering::SeqCst), 1);
    // The control: the same SPIFFE ID is taken again.
    assert!(purge(&trusting).await);
    assert_eq!(answered.load(Ordering::SeqCst), 2);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn refuses_an_http_url_where_zot_is_called_over_mtls() {
    let dir = directory("refuses");
    let authority = Authority::new("example.org");
    let bundle = dir.join("bundle.pem");
    std::fs::write(&bundle, authority.pem()).unwrap();
    let codehub = svid(&dir, &authority, CODEHUB, &bundle);
    let tls = || Some(spiffe_tls::client_config(&codehub, ZOT).unwrap());

    let refused = images("http://zot.example:5000", tls()).err().unwrap();
    assert!(refused.contains("https"), "{refused}");
    // The control: an https URL, and an http one without mTLS.
    assert!(images("https://zot.example:5000", tls()).is_ok());
    assert!(images("http://zot.example:5000", None).is_ok());
    std::fs::remove_dir_all(&dir).ok();
}
