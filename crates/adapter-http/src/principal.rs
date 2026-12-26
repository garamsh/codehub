//! The caller's own principal, as the server resolved it (ADR 0085, ADR 0091), and the party
//! acting for it (ADR 0101).

use app::domain::organisation::actor::Actor;
use axum::Json;
use serde::Serialize;

use crate::extract::Authenticated;

/// The party acting for a principal, a bot for a bot's token: its issuer and subject (ADR 0101).
#[derive(Serialize)]
pub struct ActorBody {
    issuer: String,
    subject: String,
}

impl From<&Actor> for ActorBody {
    fn from(actor: &Actor) -> Self {
        Self {
            issuer: actor.issuer().to_owned(),
            subject: actor.subject().to_owned(),
        }
    }
}

/// The principal a bearer token identifies: its id, the identity the token was verified as, and
/// the party acting for it where the token names one.
#[derive(Serialize)]
pub struct PrincipalAnswer {
    id: String,
    issuer: String,
    subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    actor: Option<ActorBody>,
}

/// `GET /v1/principal`.
pub async fn own(Authenticated(caller): Authenticated) -> Json<PrincipalAnswer> {
    let principal = caller.principal();
    Json(PrincipalAnswer {
        id: principal.id().to_string(),
        issuer: principal.identity().issuer().to_owned(),
        subject: principal.identity().subject().to_owned(),
        actor: caller.actor().map(ActorBody::from),
    })
}
