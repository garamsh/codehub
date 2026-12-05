//! The caller's own identity, as the server verified it (ADR 0085).

use axum::Json;
use serde::Serialize;

use crate::extract::Authenticated;

/// The principal a bearer token identifies.
#[derive(Serialize)]
pub struct PrincipalAnswer {
    issuer: String,
    subject: String,
}

/// `GET /v1/principal`.
pub async fn own(Authenticated(caller): Authenticated) -> Json<PrincipalAnswer> {
    let principal = caller.principal();
    Json(PrincipalAnswer {
        issuer: principal.issuer().to_owned(),
        subject: principal.subject().to_owned(),
    })
}
