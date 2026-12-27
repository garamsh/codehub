//! The signed-in person's own page: who they are, registering a passkey and getting new recovery
//! codes.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use login::domain::passkey::credential::PasskeyName;
use login::domain::people::person::Person;
use login::domain::people::recovery_code::RecoveryCode;
use login::port::driving::people::accounts::PeopleError;
use serde_json::{Value, json};

use crate::LoginRoutes;
use crate::form::json;
use crate::pages::{escape, failed, form, page, see_other};
use crate::people::PEOPLE_PATH;
use crate::sign_in::{ACCOUNT_PATH, Next, passkey_refused, refused_json, session, unreadable};
use crate::webauthn;

/// Why a page found nobody signed in.
pub(crate) enum Away {
    /// The browser signs nobody in: it signs in first, then comes back to the path held.
    NotSignedIn(Next),
    /// The store failed.
    Failed(PeopleError),
}

impl IntoResponse for Away {
    fn into_response(self) -> Response {
        match self {
            Self::NotSignedIn(next) => see_other(&next.sign_in()),
            Self::Failed(error) => failed(&error),
        }
    }
}

/// The person the browser is signed in as, or why there is none, to come back to `here`.
pub(crate) async fn person(
    routes: &LoginRoutes,
    headers: &HeaderMap,
    here: &str,
) -> Result<Person, Away> {
    let signed_in = match session(headers) {
        Some(token) => routes.people.signed_in(token, (routes.clock)()).await,
        None => Ok(None),
    };
    match signed_in {
        Ok(Some(signed_in)) => Ok(signed_in.person),
        Ok(None) => Err(Away::NotSignedIn(Next::of(Some(here)))),
        Err(error) => Err(Away::Failed(error)),
    }
}

/// `/`, which is the account page.
pub(crate) async fn home() -> Response {
    see_other(ACCOUNT_PATH)
}

/// The account page.
pub(crate) async fn show(State(routes): State<Arc<LoginRoutes>>, headers: HeaderMap) -> Response {
    let person = match person(&routes, &headers, ACCOUNT_PATH).await {
        Ok(person) => person,
        Err(away) => return away.into_response(),
    };
    let admin = if person.admin {
        format!("<p>You are an admin: <a href=\"{PEOPLE_PATH}\">invite and suspend people</a>.</p>")
    } else {
        String::new()
    };
    let register = "<h2>Passkeys</h2><p><label>Name of the new passkey <input id=\"passkey-name\" maxlength=\"100\"></label></p><p><button type=\"button\" data-passkey=\"register\" data-name-field=\"passkey-name\" data-status=\"passkey-status\">Register a passkey</button></p><p id=\"passkey-status\" role=\"status\"></p>";
    let codes = form(
        "/account/recovery-codes",
        &[],
        "<p>New recovery codes replace every code you have now.</p>",
        "Get new recovery codes",
    );
    let sign_out = form("/sign-out", &[], "", "Sign out");
    page(
        StatusCode::OK,
        "Your account",
        &format!(
            "<p>Signed in as {} (subject <code>{}</code>).</p>{admin}{register}<h2>Recovery codes</h2>{codes}{sign_out}",
            escape(person.name.as_str()),
            escape(&person.subject.to_string())
        ),
    )
}

/// The list of `codes`, shown once.
pub(crate) fn codes_list(codes: &[RecoveryCode]) -> String {
    let items: String = codes
        .iter()
        .map(|code| format!("<li><code>{}</code></li>", escape(code.as_str())))
        .collect();
    format!(
        "<p>Keep these recovery codes somewhere safe. Each signs you in once where you have no passkey, and they are not shown again.</p><ul>{items}</ul>"
    )
}

/// Replaces the signed-in person's recovery codes and shows the new ones.
pub(crate) async fn replace_recovery_codes(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
) -> Response {
    let token = session(&headers).unwrap_or_default();
    match routes
        .people
        .replace_recovery_codes(token, (routes.clock)())
        .await
    {
        Ok(codes) => page(
            StatusCode::OK,
            "Your new recovery codes",
            &format!(
                "{}<p><a href=\"{ACCOUNT_PATH}\">Back to your account</a></p>",
                codes_list(&codes)
            ),
        ),
        Err(PeopleError::NotSignedIn) => see_other(&Next::of(Some(ACCOUNT_PATH)).sign_in()),
        Err(
            error @ (PeopleError::NotAdmin
            | PeopleError::InvalidName(_)
            | PeopleError::UnknownInvitation
            | PeopleError::UnknownPerson
            | PeopleError::UnknownCode
            | PeopleError::TooManyAttempts
            | PeopleError::Entropy
            | PeopleError::Store(_)),
        ) => failed(&error),
    }
}

/// Starts registering a passkey for the signed-in person: the options for the browser.
pub(crate) async fn begin_passkey(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
) -> Response {
    let token = session(&headers).unwrap_or_default();
    match routes
        .passkeys
        .begin_registration(token, (routes.clock)())
        .await
    {
        Ok(options) => json(StatusCode::OK, &webauthn::creation(&options)),
        Err(error) => passkey_refused(&error),
    }
}

/// Finishes the registration the browser's session started with the response and name it sent.
pub(crate) async fn finish_passkey(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return refused_json(StatusCode::BAD_REQUEST, "the response is not JSON");
    };
    let (Ok(response), Ok(name)) = (
        webauthn::registration(&body),
        webauthn::text_member(&body, "name"),
    ) else {
        return unreadable();
    };
    let Ok(name) = name.parse::<PasskeyName>() else {
        return refused_json(
            StatusCode::BAD_REQUEST,
            "a passkey's name is at most 100 characters, with no control character and no space at either end",
        );
    };
    let token = session(&headers).unwrap_or_default();
    match routes
        .passkeys
        .finish_registration(token, &response, &name, (routes.clock)())
        .await
    {
        Ok(_) => json(StatusCode::OK, &json!({ "redirect": ACCOUNT_PATH })),
        Err(error) => passkey_refused(&error),
    }
}
