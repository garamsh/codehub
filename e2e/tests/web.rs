//! The web screens in a browser (ADR 0127): the built `codehub` as the API and as the `web` role
//! against Dex, serving the built app of `web/`, and the browser tests of `web/e2e` run by
//! Playwright in Chromium against them. `make e2e-web` builds the app and runs this; `make e2e`
//! leaves it out.

#[cfg(test)]
pub mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::{Server, TestDatabase, binary, env};

/// How long the role has to read the issuer's discovery document.
const READY: Duration = Duration::from_secs(60);

/// codehub's audience at Dex: the id of the client the role signs in as, the only one whose
/// tokens carry it alone (dev/dex/config.yaml).
const AUDIENCE: &str = "codehub";

/// The app's directory in the repository.
#[cfg(test)]
fn web_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../web")
}

#[tokio::test]
async fn web_signs_in_at_dex_reloads_and_signs_out_in_a_browser() {
    let database = TestDatabase::new().await;
    let api = Server::start_with(
        &database,
        vec![("CODEHUB_OIDC_AUDIENCE", AUDIENCE.to_owned())],
    );
    let key = std::env::temp_dir().join(format!("codehub-e2e-web-{}.key", std::process::id()));
    std::fs::write(&key, "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=").unwrap();
    let root = web_dir().join("dist");
    assert!(
        root.join("index.html").is_file(),
        "{} holds no built app; run make e2e-web",
        root.display()
    );
    let settings = [
        ("CODEHUB_WEB_LISTEN", env("CODEHUB_TEST_WEB_LISTEN")),
        ("CODEHUB_METRICS_LISTEN", "127.0.0.1:0".to_owned()),
        ("CODEHUB_WEB_PUBLIC_URL", env("CODEHUB_TEST_WEB_URL")),
        ("CODEHUB_WEB_API_URL", api.base.clone()),
        ("CODEHUB_WEB_ROOT", root.display().to_string()),
        ("CODEHUB_WEB_ISSUER", env("CODEHUB_TEST_OIDC_ISSUER")),
        ("CODEHUB_WEB_CLIENT_ID", env("CODEHUB_TEST_WEB_CLIENT_ID")),
        ("CODEHUB_WEB_AUDIENCE", AUDIENCE.to_owned()),
        // `profile` gives the name the top bar shows.
        (
            "CODEHUB_WEB_SCOPE",
            "openid offline_access profile".to_owned(),
        ),
        ("CODEHUB_WEB_SEALER", "file".to_owned()),
        ("CODEHUB_WEB_KEY_FILE", key.display().to_string()),
    ];
    let pairs: Vec<(&str, &str)> = settings
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let web =
        test_support::Server::try_start_role(&binary("codehub"), Some("web"), &database, &pairs)
            .unwrap_or_else(|line| panic!("the web role did not start: {line}"));
    let metrics = web
        .next_stderr_line()
        .strip_prefix("codehub serving /metrics on ")
        .map(str::to_owned)
        .expect("the web role names its metrics address second");
    let deadline = Instant::now() + READY;
    while reqwest::get(format!("http://{metrics}/readyz"))
        .await
        .unwrap()
        .status()
        != 200
    {
        assert!(Instant::now() < deadline, "the web role never became ready");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let browser = Command::new("npm")
        .args(["run", "e2e"])
        .current_dir(web_dir())
        .status()
        .unwrap();
    let _ = std::fs::remove_file(&key);
    assert!(browser.success(), "the browser tests failed: {browser}");
}
