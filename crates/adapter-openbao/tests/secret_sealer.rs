//! The Transit sealer against a stand-in OpenBao on the loopback address.

use std::sync::Arc;

use adapter_openbao::TransitSecretSealer;
use app::domain::checks::secret::{Sealed, SecretName, SecretValue};
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::checks::secret_sealer::{SealerError, SecretSealer};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jwt_signer::{Transit, TransitSettings};
use serde_json::{Value, json};
use tokio::net::TcpListener;

#[cfg(test)]
const TOKEN: &str = "openbao-token";

#[cfg(test)]
fn authorised(headers: &HeaderMap) -> bool {
    headers
        .get("X-Vault-Token")
        .and_then(|value| value.to_str().ok())
        == Some(TOKEN)
}

#[cfg(test)]
async fn login() -> Json<Value> {
    Json(json!({ "auth": { "client_token": TOKEN, "lease_duration": 3600 } }))
}

/// The stand-in's encryption: every byte inverted behind a version prefix.
#[cfg(test)]
async fn encrypt(headers: HeaderMap, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    if !authorised(&headers) {
        return (StatusCode::FORBIDDEN, Json(json!({})));
    }
    let plaintext = STANDARD
        .decode(body["plaintext"].as_str().unwrap())
        .unwrap();
    let inverted: Vec<u8> = plaintext.iter().map(|byte| !byte).collect();
    let ciphertext = format!("vault:v1:{}", STANDARD.encode(inverted));
    (
        StatusCode::OK,
        Json(json!({ "data": { "ciphertext": ciphertext } })),
    )
}

#[cfg(test)]
async fn decrypt(headers: HeaderMap, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    if !authorised(&headers) {
        return (StatusCode::FORBIDDEN, Json(json!({})));
    }
    let Some(text) = body["ciphertext"]
        .as_str()
        .unwrap()
        .strip_prefix("vault:v1:")
    else {
        return (StatusCode::BAD_REQUEST, Json(json!({})));
    };
    let inverted: Vec<u8> = STANDARD
        .decode(text)
        .unwrap()
        .iter()
        .map(|byte| !byte)
        .collect();
    let plaintext = STANDARD.encode(inverted);
    (
        StatusCode::OK,
        Json(json!({ "data": { "plaintext": plaintext } })),
    )
}

/// A sealer of the key `codehub-secrets` over a stand-in that serves it, or that refuses every
/// encryption and decryption where `down`.
#[cfg(test)]
async fn sealer(down: bool) -> TransitSecretSealer {
    let mut router = Router::new().route("/v1/auth/kubernetes/login", post(login));
    if !down {
        router = router
            .route("/v1/transit/encrypt/codehub-secrets", post(encrypt))
            .route("/v1/transit/decrypt/codehub-secrets", post(decrypt));
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let token_file = std::env::temp_dir().join(format!(
        "adapter-openbao-{}-{}",
        std::process::id(),
        address.port()
    ));
    std::fs::write(&token_file, "service-account-token\n").unwrap();
    let transit = Transit::new(
        reqwest::Client::new(),
        TransitSettings {
            address: format!("http://{address}"),
            mount: "transit".to_owned(),
            auth_path: "kubernetes".to_owned(),
            role: "codehub-transit".to_owned(),
            token_file,
        },
    );
    TransitSecretSealer::new(Arc::clone(&transit), "codehub-secrets")
}

#[cfg(test)]
fn name(text: &str) -> SecretName {
    text.parse().unwrap()
}

#[cfg(test)]
fn value(text: &str) -> SecretValue {
    SecretValue::new(text.to_owned()).unwrap()
}

#[tokio::test]
async fn a_sealed_value_opens_for_its_row_alone_and_holds_no_clear_text() {
    let sealer = sealer(false).await;
    let repository = RepositoryId::new(7);
    let sealed = sealer
        .seal(repository, &name("NPM_TOKEN"), &value("npm-value"))
        .await
        .unwrap();
    assert!(
        !sealed
            .bytes()
            .windows(9)
            .any(|window| window == b"npm-value")
    );

    for (repository, secret) in [(RepositoryId::new(8), "NPM_TOKEN"), (repository, "OTHER")] {
        assert_eq!(
            sealer.open(repository, &name(secret), &sealed).await,
            Err(SealerError::Unopened)
        );
    }
    assert_eq!(
        sealer
            .open(
                repository,
                &name("NPM_TOKEN"),
                &Sealed::new(b"\x01other".to_vec())
            )
            .await,
        Err(SealerError::Unopened)
    );
    // The control: the row it was sealed for opens it.
    assert_eq!(
        sealer.open(repository, &name("NPM_TOKEN"), &sealed).await,
        Ok(value("npm-value"))
    );
}

#[tokio::test]
async fn a_transit_that_refuses_leaves_the_key_unavailable_naming_no_value() {
    let up = sealer(false).await;
    let repository = RepositoryId::new(7);
    let sealed = up
        .seal(repository, &name("NPM_TOKEN"), &value("npm-value"))
        .await
        .unwrap();
    let down = sealer(true).await;

    let sealing = down
        .seal(repository, &name("NPM_TOKEN"), &value("npm-value"))
        .await;
    let opening = down.open(repository, &name("NPM_TOKEN"), &sealed).await;
    for refused in [sealing.map(|_| ()), opening.map(|_| ())] {
        match refused {
            Err(SealerError::Unavailable(description)) => {
                assert!(!description.contains("npm-value"), "{description}");
            }
            other => panic!("{other:?}"),
        }
    }
}
