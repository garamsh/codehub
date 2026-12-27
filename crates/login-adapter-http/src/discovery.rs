//! The discovery document and the public keys, both unauthenticated.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::{
    AUTHORIZATION_PATH, DEVICE_AUTHORIZATION_PATH, INTROSPECTION_PATH, JWKS_PATH, LoginRoutes,
    REVOCATION_PATH, TOKEN_PATH,
};

/// The provider's metadata (OpenID Connect Discovery 1.0, section 3; RFC 8414), or 503 where the
/// keys, whose algorithms it names, cannot be read.
pub(crate) async fn document(State(routes): State<Arc<LoginRoutes>>) -> Response {
    let issuer = &routes.issuer;
    let mut algorithms: Vec<String> = match routes.signer.public_keys().await {
        Ok(keys) => keys.keys.into_iter().map(|key| key.alg).collect(),
        Err(error) => return unreadable(&error.to_string()),
    };
    algorithms.sort_unstable();
    algorithms.dedup();
    let document = json!({
        "issuer": issuer.as_str(),
        "jwks_uri": issuer.url(JWKS_PATH),
        "authorization_endpoint": issuer.url(AUTHORIZATION_PATH),
        "token_endpoint": issuer.url(TOKEN_PATH),
        "device_authorization_endpoint": issuer.url(DEVICE_AUTHORIZATION_PATH),
        "revocation_endpoint": issuer.url(REVOCATION_PATH),
        "introspection_endpoint": issuer.url(INTROSPECTION_PATH),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": algorithms,
        "claims_supported": ["iss", "sub", "aud", "exp", "iat", "nonce", "auth_time", "name"],
        "request_parameter_supported": false,
        "request_uri_parameter_supported": false,
        "grant_types_supported": [
            "authorization_code",
            "urn:ietf:params:oauth:grant-type:device_code",
            "refresh_token",
        ],
        "scopes_supported": ["openid", "profile", "offline_access"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "revocation_endpoint_auth_methods_supported": ["none"],
        "introspection_endpoint_auth_methods_supported": ["client_secret_basic"],
    });
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        document.to_string(),
    )
        .into_response()
}

/// The signer's public keys with how long they may be cached, and 503 where none can be read.
pub(crate) async fn keys(State(routes): State<Arc<LoginRoutes>>) -> Response {
    let keys = routes
        .signer
        .public_keys()
        .await
        .map_err(|error| error.to_string())
        .and_then(|keys| serde_json::to_string(&keys).map_err(|error| error.to_string()));
    match keys {
        Ok(keys) => (
            [
                (header::CONTENT_TYPE, "application/json".to_owned()),
                (
                    header::CACHE_CONTROL,
                    format!("public, max-age={}", jwt_signer::MAX_AGE.as_secs()),
                ),
            ],
            keys,
        )
            .into_response(),
        Err(error) => unreadable(&error),
    }
}

/// The answer where the keys cannot be read. The reason names where they are kept, which is no
/// business of a public caller, so it is logged alone.
fn unreadable(error: &str) -> Response {
    tracing::warn!(%error, "the signing keys cannot be read");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "the signing keys cannot be read",
    )
        .into_response()
}
