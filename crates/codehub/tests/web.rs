//! The shipped `codehub` binary as the `web` role (ADR 0127): where it serves its probes and
//! `/metrics`, and what it refuses to start without. It opens no database, so these tests need
//! none of the check services.

use std::io::{BufRead as _, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use serde_json::json;

const BINARY: &str = env!("CARGO_BIN_EXE_codehub");

/// How long the role has to print its addresses, and the readiness probe to pass.
const BOUND: Duration = Duration::from_secs(30);

/// A started `codehub web`, killed when dropped, and the addresses it printed.
#[cfg(test)]
struct Web {
    child: Child,
    listen: String,
    metrics: String,
    _root: Root,
}

#[cfg(test)]
impl Drop for Web {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A directory holding a built app's `index.html`, removed when dropped.
#[cfg(test)]
struct Root(std::path::PathBuf);

#[cfg(test)]
impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The settings `codehub web` takes here, with `issuer` as its issuer and the key file and app
/// directory in `root`.
#[cfg(test)]
fn settings(issuer: &str, root: &std::path::Path) -> Vec<(&'static str, String)> {
    let key = root.join("web.key");
    std::fs::write(&key, "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=").unwrap();
    vec![
        ("CODEHUB_WEB_LISTEN", "127.0.0.1:0".to_owned()),
        ("CODEHUB_METRICS_LISTEN", "127.0.0.1:0".to_owned()),
        ("CODEHUB_WEB_PUBLIC_URL", "http://localhost:8070".to_owned()),
        ("CODEHUB_WEB_API_URL", "http://127.0.0.1:9".to_owned()),
        ("CODEHUB_WEB_ROOT", root.display().to_string()),
        ("CODEHUB_WEB_ISSUER", issuer.to_owned()),
        ("CODEHUB_WEB_CLIENT_ID", "codehub-web".to_owned()),
        ("CODEHUB_WEB_AUDIENCE", "codehub".to_owned()),
        ("CODEHUB_WEB_SEALER", "file".to_owned()),
        ("CODEHUB_WEB_KEY_FILE", key.display().to_string()),
    ]
}

/// A new directory with an `index.html`.
#[cfg(test)]
fn root() -> Root {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("codehub-web-role-{}-{next}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("index.html"), "<!doctype html><title>app</title>").unwrap();
    Root(root)
}

/// `codehub web` with `settings`, without `left_out`.
#[cfg(test)]
fn command(settings: &[(&'static str, String)], left_out: Option<&str>) -> Command {
    let mut command = Command::new(BINARY);
    command.arg("web");
    for (name, value) in settings {
        if Some(*name) != left_out {
            command.env(name, value);
        }
    }
    command
}

/// Starts `codehub web` against `issuer` and waits for the lines naming both its addresses.
#[cfg(test)]
fn start(issuer: &str) -> Web {
    let root = root();
    let mut child = command(&settings(issuer, &root.0), None)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (lines, received) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if lines.send(line).is_err() {
                return;
            }
        }
    });
    let (mut listen, mut metrics) = (None, None);
    while listen.is_none() || metrics.is_none() {
        let line = received.recv_timeout(BOUND).unwrap();
        if let Some(address) = line.strip_prefix("codehub listening on ") {
            listen = Some(address.to_owned());
        }
        if let Some(address) = line.strip_prefix("codehub serving /metrics on ") {
            metrics = Some(address.to_owned());
        }
    }
    Web {
        child,
        listen: listen.unwrap(),
        metrics: metrics.unwrap(),
        _root: root,
    }
}

/// An issuer that answers its discovery document and an empty key set.
#[cfg(test)]
async fn issuer() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let document = json!({
        "issuer": url,
        "authorization_endpoint": format!("{url}/authorize"),
        "token_endpoint": format!("{url}/token"),
        "jwks_uri": format!("{url}/jwks"),
    });
    let router = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(move || async move { axum::Json(document) }),
        )
        .route("/jwks", get(|| async { axum::Json(json!({ "keys": [] })) }));
    tokio::spawn(async move { axum::serve(listener, router).await });
    url
}

#[tokio::test]
async fn web_serves_its_probes_and_metrics_on_the_metrics_address_alone() {
    let web = start(&issuer().await);
    let http = reqwest::Client::new();
    let get = |address: &str, path: &str| http.get(format!("http://{address}{path}")).send();
    let deadline = std::time::Instant::now() + BOUND;
    while get(&web.metrics, "/readyz").await.unwrap().status() != 200 {
        assert!(std::time::Instant::now() < deadline, "never ready");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(get(&web.metrics, "/healthz").await.unwrap().status(), 200);
    let metrics = get(&web.metrics, "/metrics").await.unwrap();
    assert_eq!(metrics.status(), 200);
    assert!(
        metrics
            .headers()
            .get("content-type")
            .is_some_and(|value| value.to_str().unwrap().starts_with("text/plain"))
    );
    // The listening address answers each with the app's page, which is no probe and no metrics.
    for path in ["/healthz", "/readyz", "/metrics"] {
        let answer = get(&web.listen, path).await.unwrap();
        assert_eq!(answer.status(), 200, "{path}");
        assert_eq!(
            answer.headers()["content-type"],
            "text/html; charset=utf-8",
            "{path}"
        );
    }
}

#[tokio::test]
async fn web_is_not_ready_until_it_has_read_the_issuers_discovery_document() {
    // An issuer that answers nothing: the port is closed once bound.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let web = start(&url);
    let http = reqwest::Client::new();
    let get = |path: &str| http.get(format!("http://{}{path}", web.metrics)).send();
    // The control: the process serves, alive.
    assert_eq!(get("/healthz").await.unwrap().status(), 200);
    assert_eq!(get("/readyz").await.unwrap().status(), 503);
}

#[tokio::test]
async fn web_does_not_start_without_its_metrics_address_or_its_sealer() {
    let root = root();
    let settings = settings("http://127.0.0.1:9", &root.0);
    for (left_out, named) in [
        ("CODEHUB_METRICS_LISTEN", "--metrics-listen"),
        ("CODEHUB_WEB_SEALER", "CODEHUB_WEB_SEALER"),
        ("CODEHUB_WEB_KEY_FILE", "CODEHUB_WEB_KEY_FILE"),
        ("CODEHUB_WEB_AUDIENCE", "CODEHUB_WEB_AUDIENCE"),
    ] {
        let output = command(&settings, Some(left_out)).output().unwrap();
        assert!(!output.status.success(), "{left_out}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(named), "{left_out}: {stderr}");
    }
    // The control: with every setting given, it starts.
    start(&issuer().await);
}

/// What `command` wrote to stderr as it refused to start, within the bound; a panic where it
/// still runs at the bound.
#[cfg(test)]
fn refused(mut command: Command) -> String {
    let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
    let deadline = std::time::Instant::now() + BOUND;
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the role started");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A PEM PKCS#8 P-256 key in `root`, the path it is at.
#[cfg(test)]
fn client_key(root: &std::path::Path) -> String {
    use base64::Engine as _;
    let pkcs8 = aws_lc_rs::signature::EcdsaKeyPair::generate_pkcs8(
        &aws_lc_rs::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        &aws_lc_rs::rand::SystemRandom::new(),
    )
    .unwrap();
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        base64::engine::general_purpose::STANDARD.encode(pkcs8.as_ref())
    );
    let path = root.join("client.pem");
    std::fs::write(&path, pem).unwrap();
    path.display().to_string()
}

#[tokio::test]
async fn web_refuses_a_client_signer_beside_none_and_private_key_jwt_without_its_signer_or_key() {
    let root = root();
    let key = client_key(&root.0);
    let issuer = issuer().await;
    let base = settings(&issuer, &root.0);
    let with = |extra: &[(&'static str, &str)]| {
        let mut settings = base.clone();
        settings.extend(
            extra
                .iter()
                .map(|(name, value)| (*name, (*value).to_owned())),
        );
        settings
    };
    for (extra, named) in [
        (
            &[("CODEHUB_WEB_CLIENT_AUTH", "private-key-jwt")][..],
            "CODEHUB_WEB_CLIENT_SIGNER",
        ),
        (
            &[
                ("CODEHUB_WEB_CLIENT_AUTH", "private-key-jwt"),
                ("CODEHUB_WEB_CLIENT_SIGNER", "file"),
            ][..],
            "CODEHUB_WEB_CLIENT_KEY_FILE",
        ),
        (
            &[("CODEHUB_WEB_CLIENT_SIGNER", "file")][..],
            "with none the role is a public client",
        ),
        (
            &[("CODEHUB_WEB_CLIENT_KEY_FILE", key.as_str())][..],
            "with none the role is a public client",
        ),
        (
            &[
                ("CODEHUB_WEB_CLIENT_AUTH", "private-key-jwt"),
                ("CODEHUB_WEB_CLIENT_SIGNER", "transit"),
                ("CODEHUB_WEB_CLIENT_KEY_FILE", key.as_str()),
            ][..],
            "not transit",
        ),
        (
            &[("CODEHUB_WEB_CLIENT_TRANSIT_KEY", "codehub-web-client")][..],
            "CODEHUB_WEB_CLIENT_TRANSIT_KEY goes with CODEHUB_WEB_CLIENT_SIGNER=transit",
        ),
        (
            &[
                ("CODEHUB_WEB_CLIENT_AUTH", "private-key-jwt"),
                ("CODEHUB_WEB_CLIENT_SIGNER", "file"),
                ("CODEHUB_WEB_CLIENT_KEY_FILE", key.as_str()),
                ("CODEHUB_WEB_CLIENT_TRANSIT_KEY", "codehub-web-client"),
            ][..],
            "CODEHUB_WEB_CLIENT_TRANSIT_KEY goes with CODEHUB_WEB_CLIENT_SIGNER=transit",
        ),
        (
            &[
                ("CODEHUB_WEB_CLIENT_AUTH", "private-key-jwt"),
                ("CODEHUB_WEB_CLIENT_SIGNER", "file"),
                ("CODEHUB_WEB_CLIENT_KEY_FILE", key.as_str()),
                ("CODEHUB_WEB_CLIENT_KEY_ID", ""),
            ][..],
            "CODEHUB_WEB_CLIENT_KEY_ID: empty",
        ),
        (
            &[
                ("CODEHUB_WEB_CLIENT_AUTH", "private-key-jwt"),
                ("CODEHUB_WEB_CLIENT_SIGNER", "transit"),
                ("CODEHUB_WEB_CLIENT_TRANSIT_KEY", ""),
            ][..],
            "CODEHUB_WEB_CLIENT_TRANSIT_KEY: empty",
        ),
    ] {
        let stderr = refused(command(&with(extra), None));
        assert!(stderr.contains(named), "{extra:?}: {stderr}");
    }
    // The session's Transit key is not the client's either.
    let stderr = refused(command(
        &with(&[
            ("CODEHUB_WEB_SEALER", "transit"),
            ("CODEHUB_TRANSIT_ADDR", "https://openbao.example"),
            ("CODEHUB_TRANSIT_ROLE", "codehub-web"),
            ("CODEHUB_WEB_CLIENT_AUTH", "private-key-jwt"),
            ("CODEHUB_WEB_CLIENT_SIGNER", "transit"),
            ("CODEHUB_WEB_CLIENT_TRANSIT_KEY", "codehub-web"),
        ]),
        Some("CODEHUB_WEB_KEY_FILE"),
    ));
    assert!(
        stderr.contains("CODEHUB_WEB_CLIENT_TRANSIT_KEY and CODEHUB_WEB_TRANSIT_KEY"),
        "{stderr}"
    );
    // The control: a signer and its key beside private-key-jwt start.
    let mut child = command(
        &with(&[
            ("CODEHUB_WEB_CLIENT_AUTH", "private-key-jwt"),
            ("CODEHUB_WEB_CLIENT_SIGNER", "file"),
            ("CODEHUB_WEB_CLIENT_KEY_FILE", key.as_str()),
        ]),
        None,
    )
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let first = lines.next().unwrap().unwrap();
    let _ = child.kill();
    let _ = child.wait();
    assert!(first.starts_with("codehub listening on "), "{first}");
}
