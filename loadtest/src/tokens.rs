//! The token endpoint of the external scenario's decision point: a stand-in that issues a bearer
//! token for each client credentials request authenticated by a client assertion, and the key
//! `codehub` signs its assertions with, made in memory and written to a file that is removed when
//! the stand-in is dropped. The decision point the scenario runs against (Cerbos) does not read
//! the token, and the harness measures `codehub`, so the stand-in does not verify the assertion;
//! the tests' endpoint (`test-support`'s `TokenEndpoint`) does.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Form, Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::Failure;

/// The `client_assertion_type` of an assertion signed by the client (RFC 7523 §2.2).
const CLIENT_ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

/// The client id template of the decision point's clients, one per organisation.
const CLIENT_ID_TEMPLATE: &str = "codehub-{organisation}";

/// The members of a token request the stand-in reads.
#[derive(Deserialize)]
struct TokenRequest {
    grant_type: String,
    client_assertion_type: Option<String>,
    client_assertion: Option<String>,
}

static ISSUED: AtomicU64 = AtomicU64::new(0);

async fn token(Form(request): Form<TokenRequest>) -> (StatusCode, Json<Value>) {
    if request.grant_type != "client_credentials" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "unsupported_grant_type"})),
        );
    }
    let asserted = request.client_assertion_type.as_deref() == Some(CLIENT_ASSERTION_TYPE)
        && request
            .client_assertion
            .is_some_and(|assertion| !assertion.is_empty());
    if !asserted {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "invalid_client"})),
        );
    }
    let number = ISSUED.fetch_add(1, Ordering::Relaxed) + 1;
    (
        StatusCode::OK,
        Json(json!({
            "access_token": format!("loadtest-{number}"),
            "token_type": "Bearer",
            "expires_in": 3600,
        })),
    )
}

/// A running stand-in and the key file of its clients, until dropped.
pub struct Tokens {
    origin: String,
    key_file: PathBuf,
    task: JoinHandle<()>,
}

impl Tokens {
    /// Starts the stand-in on a free port and writes a fresh P-256 key to a file of this
    /// process's.
    ///
    /// # Errors
    ///
    /// Fails where no port can be bound, no key can be made or the file cannot be written.
    pub async fn start() -> Result<Self, Failure> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING)
            .map_err(|_| Failure::new("no P-256 key could be made"))?;
        let der = pair
            .to_pkcs8v1()
            .map_err(|_| Failure::new("the P-256 key could not be encoded"))?;
        let body = STANDARD.encode(der.as_ref());
        let lines: Vec<&str> = body
            .as_bytes()
            .chunks(64)
            .filter_map(|line| std::str::from_utf8(line).ok())
            .collect();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            lines.join("\n")
        );
        let key_file =
            std::env::temp_dir().join(format!("loadtest-authzen-key-{}.pem", std::process::id()));
        std::fs::write(&key_file, pem)?;
        let app = Router::new().route("/token", post(token));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            origin,
            key_file,
            task,
        })
    }

    /// The settings that have `codehub`'s AuthZEN client obtain its tokens here by
    /// `private_key_jwt`.
    pub fn settings(&self) -> Vec<(&'static str, String)> {
        vec![
            (
                "CODEHUB_AUTHZEN_TOKEN_ENDPOINT",
                format!("{}/token", self.origin),
            ),
            (
                "CODEHUB_AUTHZEN_CLIENT_AUTHENTICATION",
                "private-key-jwt".to_owned(),
            ),
            ("CODEHUB_AUTHZEN_CLIENT_ID", CLIENT_ID_TEMPLATE.to_owned()),
            (
                "CODEHUB_AUTHZEN_KEY_FILE",
                self.key_file.display().to_string(),
            ),
            ("CODEHUB_AUTHZEN_ISSUER", self.origin.clone()),
        ]
    }
}

impl Drop for Tokens {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.key_file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn ask(tokens: &Tokens, form: &[(&str, &str)]) -> u16 {
        reqwest::Client::new()
            .post(format!("{}/token", tokens.origin))
            .form(form)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    #[tokio::test]
    async fn issues_a_token_only_for_a_request_with_a_client_assertion_and_removes_its_key() {
        let tokens = Tokens::start().await.unwrap();
        let key_file = tokens.key_file.clone();
        assert!(
            std::fs::read_to_string(&key_file)
                .unwrap()
                .starts_with("-----BEGIN PRIVATE KEY-----\n")
        );

        let asserted = [
            ("grant_type", "client_credentials"),
            ("client_id", "codehub-acme"),
            ("client_assertion_type", CLIENT_ASSERTION_TYPE),
            ("client_assertion", "ey.assertion"),
        ];
        assert_eq!(ask(&tokens, &asserted).await, 200);
        let without = [
            ("grant_type", "client_credentials"),
            ("client_id", "codehub-acme"),
            ("client_secret", "secret"),
        ];
        assert_eq!(ask(&tokens, &without).await, 401);

        drop(tokens);
        assert!(!key_file.exists());
    }
}
