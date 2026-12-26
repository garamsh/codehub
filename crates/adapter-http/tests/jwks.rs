//! The JWKS route: the signer's public keys, unauthenticated and outside `/v1` (ADR 0068).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use jwt_signer::{FileSigner, JwkSet, Signer, SigningError};
use serde_json::Value;
use tower::ServiceExt as _;

/// A signer that has no key to publish.
#[cfg(test)]
struct Unreadable;

#[cfg(test)]
#[async_trait::async_trait]
impl Signer for Unreadable {
    async fn sign(&self, _: &str, _: &Value) -> Result<String, SigningError> {
        self.public_keys().await.map(|_| String::new())
    }

    async fn public_keys(&self) -> Result<JwkSet, SigningError> {
        Err(SigningError::new(
            "OpenBao transit/keys/codehub-authzen answered 503",
        ))
    }
}

/// A signer of a fresh P-256 key.
#[cfg(test)]
fn file_signer() -> Arc<dyn Signer> {
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};

    let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
    let pem = pem_of(pair.to_pkcs8v1().unwrap().as_ref());
    Arc::new(FileSigner::new(pem.as_bytes(), None).unwrap())
}

/// `der` as a PEM `PRIVATE KEY` block.
#[cfg(test)]
fn pem_of(der: &[u8]) -> String {
    use base64::Engine as _;

    let body = base64::engine::general_purpose::STANDARD.encode(der);
    format!("-----BEGIN PRIVATE KEY-----\n{body}\n-----END PRIVATE KEY-----\n")
}

/// The status, `Cache-Control` and JSON body of a GET of `uri` from the JWKS router of `signer`.
#[cfg(test)]
async fn get(signer: Arc<dyn Signer>, uri: &str) -> (StatusCode, String, Value) {
    let router = adapter_http::jwks_router(signer);
    let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let cache = response
        .headers()
        .get(header::CACHE_CONTROL)
        .map(|value| value.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, cache, body)
}

#[tokio::test]
async fn serves_the_keys_without_a_token_with_how_long_they_may_be_cached() {
    let signer = file_signer();
    let expected = serde_json::to_value(signer.public_keys().await.unwrap()).unwrap();

    let (status, cache, body) = get(signer, "/.well-known/jwks.json").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache, "public, max-age=300");
    assert_eq!(body, expected);
    let key = &body["keys"][0];
    assert_eq!(
        (key["kty"].as_str(), key["use"].as_str()),
        (Some("EC"), Some("sig"))
    );
    assert!(key["kid"].as_str().is_some_and(|kid| !kid.is_empty()));
    assert!(
        key.get("d").is_none(),
        "a private member is published: {key}"
    );
}

#[tokio::test]
async fn answers_503_without_the_reason_where_no_key_can_be_read() {
    let (status, cache, body) = get(Arc::new(Unreadable), "/.well-known/jwks.json").await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(cache, "");
    assert!(!body.to_string().contains("OpenBao"), "{body}");
    // The control: the same route over a signer that has its key answers it.
    assert_eq!(
        get(file_signer(), "/.well-known/jwks.json").await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn serves_only_its_exact_path() {
    assert_eq!(
        get(file_signer(), "/.well-known/other").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(file_signer(), "/v1/.well-known/jwks.json").await.0,
        StatusCode::NOT_FOUND
    );
}

/// The status and JSON body of a GET of `uri` from the registry's JWKS router of `signer`.
#[cfg(test)]
async fn get_registry(signer: Arc<dyn Signer>, uri: &str) -> (StatusCode, Value) {
    let router = adapter_http::registry_jwks_router(signer);
    let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn serves_the_registry_keys_at_their_own_path_and_not_at_the_public_one() {
    let signer = file_signer();
    let expected = serde_json::to_value(signer.public_keys().await.unwrap()).unwrap();

    let (status, body) = get_registry(Arc::clone(&signer), "/registry/jwks.json").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, expected);
    // The keys garam reads are another set: the registry's are not added to them.
    assert_eq!(
        get_registry(signer, "/.well-known/jwks.json").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get_registry(Arc::new(Unreadable), "/registry/jwks.json")
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}
