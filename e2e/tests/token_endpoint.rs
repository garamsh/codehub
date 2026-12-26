//! The development token endpoint the quickstart's federated mode runs, `token-endpoint` (the
//! e2e package's example, built by `make build`): `codehub`'s AuthZEN client, set up with the
//! settings it prints, obtains a token there by `private_key_jwt`, and an assertion signed with
//! another key is refused.

#[cfg(test)]
pub mod common;

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use common::{binary, unique};
use jwt_signer::{FileSigner, Signer};
use oauth_client::{Authentication, TokenClient, TokenError};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

/// How long the endpoint may take to print its settings, to answer and to stop.
#[cfg(test)]
const BOUND: Duration = Duration::from_secs(30);

/// A scratch directory for the key file, removed when dropped.
#[cfg(test)]
struct Scratch(PathBuf);

#[cfg(test)]
impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(unique("token-endpoint"));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

#[cfg(test)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The settings the endpoint prints: every `export NAME='value'` line, until the issuer's.
#[cfg(test)]
async fn settings(child: &mut Child) -> HashMap<String, String> {
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut settings = HashMap::new();
    while !settings.contains_key("CODEHUB_AUTHZEN_ISSUER") {
        let line = tokio::time::timeout(BOUND, lines.next_line())
            .await
            .expect("the endpoint prints its settings in time")
            .unwrap()
            .expect("the endpoint prints the issuer before its output ends");
        let (name, value) = line
            .strip_prefix("export ")
            .and_then(|line| line.split_once('='))
            .unwrap_or_else(|| panic!("not an export line: {line}"));
        let value = value
            .strip_prefix('\'')
            .and_then(|value| value.strip_suffix('\''))
            .unwrap_or_else(|| panic!("not quoted: {line}"));
        settings.insert(name.to_owned(), value.to_owned());
    }
    settings
}

/// A client of the endpoint as `codehub` builds one from `settings`, signing with `signer`.
#[cfg(test)]
fn client(settings: &HashMap<String, String>, signer: Arc<dyn Signer>) -> TokenClient {
    assert_eq!(
        settings["CODEHUB_AUTHZEN_CLIENT_AUTHENTICATION"],
        "private-key-jwt"
    );
    TokenClient::new(
        &settings["CODEHUB_AUTHZEN_TOKEN_ENDPOINT"],
        None,
        Authentication::PrivateKeyJwt {
            client_id_template: settings["CODEHUB_AUTHZEN_CLIENT_ID"].clone(),
            signer,
            issuer: settings["CODEHUB_AUTHZEN_ISSUER"].clone(),
        },
        None,
        BOUND,
    )
    .unwrap()
}

#[tokio::test]
async fn issues_a_token_to_the_printed_settings_and_refuses_another_key() {
    let scratch = Scratch::new();
    let path = scratch.0.join("authzen.pem");
    let mut endpoint = Command::new(binary("examples/token-endpoint"))
        .arg(&path)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let settings = settings(&mut endpoint).await;

    let key_file = Path::new(&settings["CODEHUB_AUTHZEN_KEY_FILE"]);
    assert_eq!(key_file, path.canonicalize().unwrap());
    let mode = std::fs::metadata(key_file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(
        settings["CODEHUB_AUTHZEN_TOKEN_ENDPOINT"].starts_with("http://127.0.0.1:"),
        "{settings:?}"
    );

    // The key in the file is the one the endpoint holds: codehub's client obtains a token with it.
    let key = std::fs::read(key_file).unwrap();
    let held = client(&settings, Arc::new(FileSigner::new(&key, None).unwrap()));
    let token = held.token("acme").await.unwrap();
    assert!(!token.as_str().is_empty());

    let other = client(
        &settings,
        test_support::signer(&test_support::signing_key()),
    );
    // The endpoint answers 401 `invalid_client`, which the client reports as a failure.
    let refused = other.token("acme").await;
    assert!(
        matches!(&refused, Err(TokenError::Failed(description)) if description.contains("401")),
        "{refused:?}"
    );

    // A second endpoint refuses a key file that exists, and leaves it in place.
    let second = Command::new(binary("examples/token-endpoint"))
        .arg(&path)
        .kill_on_drop(true)
        .output();
    let second = tokio::time::timeout(BOUND, second)
        .await
        .expect("an endpoint given an existing key file exits at once")
        .unwrap();
    assert!(!second.status.success());
    assert!(path.is_file());

    // An interrupt stops the endpoint, which removes its key file.
    let interrupted = std::process::Command::new("kill")
        .args(["-INT", &endpoint.id().unwrap().to_string()])
        .status()
        .unwrap();
    assert!(interrupted.success());
    let status = tokio::time::timeout(BOUND, endpoint.wait())
        .await
        .expect("the endpoint stops in time")
        .unwrap();
    assert!(status.success(), "{status}");
    assert!(!path.exists());
}
