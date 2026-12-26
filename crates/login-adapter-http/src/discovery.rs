//! The discovery document and the public keys, both unauthenticated.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::{DEVICE_AUTHORIZATION_PATH, INTROSPECTION_PATH, JWKS_PATH, LoginRoutes, TOKEN_PATH};

/// The provider's metadata (OpenID Connect Discovery 1.0, section 3; RFC 8414). It names what is
/// served now: the authorization endpoint and its response types come with signing a person in,
/// and `openid` with the ID token (issue #470, step 2).
pub(crate) async fn document(State(routes): State<Arc<LoginRoutes>>) -> Response {
    let issuer = &routes.issuer;
    let document = json!({
        "issuer": issuer.as_str(),
        "jwks_uri": issuer.url(JWKS_PATH),
        "token_endpoint": issuer.url(TOKEN_PATH),
        "device_authorization_endpoint": issuer.url(DEVICE_AUTHORIZATION_PATH),
        "introspection_endpoint": issuer.url(INTROSPECTION_PATH),
        "grant_types_supported": [
            "urn:ietf:params:oauth:grant-type:device_code",
            "refresh_token",
        ],
        "scopes_supported": ["offline_access"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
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
        Err(error) => {
            // The reason names where the keys are kept, which is no business of a public caller.
            tracing::warn!(%error, "the signing keys cannot be read");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "the signing keys cannot be read",
            )
                .into_response()
        }
    }
}
