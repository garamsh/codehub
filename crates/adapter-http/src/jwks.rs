//! The public keys codehub signs with, as JWK Sets, and the OpenID discovery document of the job
//! identity token: unauthenticated and outside `/v1` (ADR 0068, ADR 0122).

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use jwt_signer::{JwkSet, Signer, SigningError};

use crate::problem::Problem;

/// Where the job identity token's keys are published, below its issuer.
pub const JOB_JWKS_PATH: &str = "/.well-known/job-jwks.json";

/// The claims a job identity token carries (ADR 0094).
const JOB_CLAIMS: [&str; 13] = [
    "iss",
    "aud",
    "sub",
    "org",
    "repo",
    "repository_id",
    "ref",
    "check",
    "job_id",
    "attempt",
    "trusted",
    "iat",
    "exp",
];

/// The job identity token's signer and the issuer its tokens name, `iss`, the server's URL.
#[derive(Clone)]
pub struct JobKeys {
    /// The issuer, which its discovery document names and its keys are published below.
    pub issuer: String,
    /// The job token key's signer.
    pub signer: Arc<dyn Signer>,
}

/// Answers the signer's keys with how long they may be cached, and 503 where none can be read.
pub(crate) async fn keys(State(signer): State<Arc<dyn Signer>>) -> Response {
    published(signer.public_keys().await, Json)
}

/// The answer for `signer`'s keys, for a role that routes to them itself, under the same cache
/// header and the same 503 as `/.well-known/jwks.json`.
pub async fn published_keys(signer: &dyn Signer) -> Response {
    published(signer.public_keys().await, Json)
}

/// Answers the job token key's versions, as [`keys`] does.
pub(crate) async fn job_keys(State(keys): State<JobKeys>) -> Response {
    published(keys.signer.public_keys().await, Json)
}

/// Answers the job identity token's OpenID discovery document, naming the algorithms of the keys
/// published now.
pub(crate) async fn discovery(State(keys): State<JobKeys>) -> Response {
    let issuer = keys.issuer;
    published(keys.signer.public_keys().await, |set| {
        let algorithms: BTreeSet<String> = set.keys.into_iter().map(|key| key.alg).collect();
        Json(serde_json::json!({
            "issuer": issuer,
            "jwks_uri": format!("{issuer}{JOB_JWKS_PATH}"),
            "response_types_supported": ["id_token"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": algorithms,
            "claims_supported": JOB_CLAIMS,
        }))
    })
}

/// `body` of the keys with how long it may be cached, or 503 where they cannot be read.
fn published<B: IntoResponse>(
    keys: Result<JwkSet, SigningError>,
    body: impl FnOnce(JwkSet) -> B,
) -> Response {
    match keys {
        Ok(keys) => (
            [(
                header::CACHE_CONTROL,
                format!("public, max-age={}", jwt_signer::MAX_AGE.as_secs()),
            )],
            body(keys),
        )
            .into_response(),
        // The reason names where the keys are kept, which is no business of a public caller.
        Err(error) => Problem::unavailable("the signing keys cannot be read")
            .because(&error)
            .into_response(),
    }
}
