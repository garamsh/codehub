//! The caller's own principal, as the server resolved it (ADR 0085, ADR 0091).

use axum::Json;
use serde::Serialize;

use crate::extract::Authenticated;

/// The principal a bearer token identifies: its id, and the identity the token was verified as.
#[derive(Serialize)]
pub struct PrincipalAnswer {
    id: String,
    issuer: String,
    subject: String,
}

/// `GET /v1/principal`.
pub async fn own(Authenticated(caller): Authenticated) -> Json<PrincipalAnswer> {
    let principal = caller.principal();
    Json(PrincipalAnswer {
        id: principal.id().to_string(),
        issuer: principal.identity().issuer().to_owned(),
        subject: principal.identity().subject().to_owned(),
    })
}
