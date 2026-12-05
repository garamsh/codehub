//! The public keys codehub signs with, as a JWK Set: unauthenticated and outside `/v1`
//! (ADR 0068).

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use jwt_signer::Signer;

use crate::problem::Problem;

/// Answers the signer's keys with how long they may be cached, and 503 where none can be read.
pub(crate) async fn keys(State(signer): State<Arc<dyn Signer>>) -> Response {
    match signer.public_keys().await {
        Ok(keys) => (
            [(
                header::CACHE_CONTROL,
                format!("public, max-age={}", jwt_signer::MAX_AGE.as_secs()),
            )],
            Json(keys),
        )
            .into_response(),
        Err(error) => {
            // The reason names where the keys are kept, which is no business of a public caller.
            tracing::warn!(%error, "the signing keys cannot be read");
            Problem::unavailable("the signing keys cannot be read").into_response()
        }
    }
}
